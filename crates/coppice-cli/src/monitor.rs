//! `coppice monitor` (F13, F14): a live view of a running tree.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::io::{self, IsTerminal, Write};
use std::thread::sleep;
use std::time::Duration;

use coppice_doc::{Document, Element};
use coppice_monitor::{Client, ClientError, DEFAULT_PORT, NodeState, StatusBuffer};

use crate::{Failure, Outcome, refused, status_name, usage, warn};

/// How long one request may wait for its reply.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(1);
/// The first and the longest wait before trying a lost publisher again.
const RETRY: (Duration, Duration) = (Duration::from_millis(250), Duration::from_secs(4));

struct Options {
    host: String,
    port: u16,
    once: bool,
    /// Polls per second.
    rate: u32,
}

/// `<host>[:<port>]`.
pub(crate) fn address(text: &str) -> Result<(String, u16), Failure> {
    let (host, port) = match text.split_once(':') {
        None => (text, Some(DEFAULT_PORT)),
        Some((host, port)) => (host, port.parse().ok().filter(|p| *p != 0)),
    };
    match port {
        Some(port) if !host.is_empty() && !host.starts_with('-') => Ok((host.to_owned(), port)),
        _ => Err(usage(format!("{text} is not <host> or <host>:<port>"))),
    }
}

fn options(args: &[&str]) -> Result<Options, Failure> {
    let (mut target, mut once, mut rate) = (None, false, None);
    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        let repeated = match arg {
            "--once" => std::mem::replace(&mut once, true),
            "--rate" => {
                // The publisher takes 5 s of silence for a dead client
                // (spec §5.4).
                let value = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .filter(|r| (1..=100).contains(r))
                    .ok_or_else(|| usage("--rate needs a whole number from 1 to 100"))?;
                rate.replace(value).is_some()
            }
            _ if arg.starts_with('-') => return Err(usage(format!("unknown option {arg}"))),
            _ => target.replace(address(arg)?).is_some(),
        };
        if repeated {
            return Err(usage(format!("{arg} is one too many")));
        }
    }
    let (host, port) = target.unwrap_or_else(|| ("127.0.0.1".to_owned(), DEFAULT_PORT));
    Ok(Options {
        host,
        port,
        once,
        rate: rate.unwrap_or(10),
    })
}

/// A node of the running tree, as one line of the view.
struct Row {
    uid: u16,
    /// Its name, indented by its depth.
    label: String,
}

/// The deepest indent drawn. A tree as deep as this is unreadable anyway, and
/// subtrees within subtrees have no other limit.
const MAX_INDENT: usize = 64;

/// The nodes of a tree in the runtime form, in the order they are drawn.
/// Each subtree instance is its own `<BehaviorTree>`, the main tree first and
/// the others in the order their `<SubTree>` nodes are reached, so each of
/// those takes the next one with its ID (spec §2). `_fullpath` does not join
/// them: the two differ when a subtree's name is its ID.
fn rows(xml: &[u8]) -> Result<Vec<Row>, String> {
    let document = Document::parse(xml).map_err(|e| e.to_string())?;
    let mut blocks = document
        .root_element()
        .child_elements()
        .filter(|e| e.name == "BehaviorTree");
    let main = blocks.next().ok_or("it has no main tree")?;
    let mut trees: HashMap<&str, VecDeque<&Element>> = HashMap::new();
    for e in blocks {
        let id = e.attribute("ID").unwrap_or("");
        trees.entry(id).or_default().push_back(e);
    }
    let mut rows = Vec::new();
    let mut stack: Vec<(&Element, usize)> = main.child_elements().map(|e| (e, 0)).collect();
    stack.reverse();
    while let Some((e, depth)) = stack.pop() {
        if let Some(uid) = e.attribute("_uid").and_then(|v| v.parse().ok()) {
            let name = e.attribute("name").or_else(|| e.attribute("ID"));
            let mut label = "  ".repeat(depth.min(MAX_INDENT));
            for c in name.unwrap_or(&e.name).chars() {
                // A name may not move the cursor.
                if c.is_control() {
                    label.extend(c.escape_default());
                } else {
                    label.push(c);
                }
            }
            rows.push(Row { uid, label });
        }
        let subtree = e
            .attribute("ID")
            .filter(|_| e.name == "SubTree")
            .and_then(|id| trees.get_mut(id)?.pop_front());
        let below = e
            .child_elements()
            .chain(subtree.into_iter().flat_map(Element::child_elements));
        let first = stack.len();
        stack.extend(below.map(|child| (child, depth + 1)));
        stack[first..].reverse();
    }
    Ok(rows)
}

fn state_text(state: NodeState) -> String {
    match state {
        NodeState::Is(s) => status_name(s).to_owned(),
        NodeState::IdleAfter(s) => format!("IDLE ({})", status_name(s)),
    }
}

/// One frame: a line per node, its status first.
fn frame(rows: &[Row], buffer: &StatusBuffer) -> String {
    let states: HashMap<u16, NodeState> = buffer.nodes.iter().map(|n| (n.uid, n.state)).collect();
    let mut out = String::new();
    for row in rows {
        let state = states
            .get(&row.uid)
            .map_or_else(|| "?".to_owned(), |s| state_text(*s));
        let _ = writeln!(out, "{state:<14}  {}", row.label);
    }
    if !buffer.unknown.is_empty() {
        let _ = writeln!(
            out,
            "({} unknown status bytes read as IDLE)",
            buffer.unknown.len()
        );
    }
    out
}

/// Polls once, fetching the tree first if `tree` is not known.
fn poll(client: &mut Client, tree: &mut Option<Vec<Row>>) -> Result<String, ClientError> {
    let rows = match tree {
        Some(rows) => rows,
        None => {
            let xml = client.full_tree()?.xml;
            tree.insert(rows(&xml).map_err(|e| ClientError::Payload(format!("tree: {e}")))?)
        }
    };
    Ok(frame(rows, &client.status()?))
}

fn show(text: &str) -> Outcome {
    let mut out = io::stdout().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|e| {
            if e.kind() == io::ErrorKind::BrokenPipe {
                Failure::Closed
            } else {
                refused(format!("cannot write the output: {e}"))
            }
        })
}

pub(crate) fn monitor(args: &[&str]) -> Outcome {
    let o = options(args)?;
    let failed = |e: ClientError| refused(format!("{}:{}: {e}", o.host, o.port));
    let mut client = Client::connect(&o.host, o.port, TIMEOUT).map_err(failed)?;
    let mut tree = None;
    if o.once {
        return show(&poll(&mut client, &mut tree).map_err(failed)?);
    }
    let redraw = io::stdout().is_terminal();
    let mut shown = None;
    let mut wait = RETRY.0;
    let mut lost = false;
    loop {
        match poll(&mut client, &mut tree) {
            Ok(text) => {
                // A view the publisher was lost under is drawn again.
                if lost || shown.as_ref() != Some(&text) {
                    if redraw {
                        // Home, then clear to the end of the screen.
                        show(&format!("\x1b[H\x1b[J{text}"))?;
                    } else {
                        show(&format!("{text}\n"))?;
                    }
                    shown = Some(text);
                }
                (lost, wait) = (false, RETRY.0);
                sleep(Duration::from_secs(1) / o.rate);
            }
            Err(ClientError::Restarted) => {
                tree = None;
                sleep(Duration::from_secs(1) / o.rate);
            }
            Err(e) => {
                if !lost {
                    warn(&format!(
                        "coppice: {}:{}: {e}; trying again",
                        o.host, o.port
                    ));
                }
                lost = true;
                sleep(wait);
                wait = (wait * 2).min(RETRY.1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use coppice_monitor::decode_status;

    // As BehaviorTree.CPP writes it: uid 2's subtree is named as its ID, and
    // the subtree "Leaf" runs twice, once within it.
    const TREE: &[u8] = br#"<root BTCPP_format="4">
<BehaviorTree ID="Main" _fullpath=""><Sequence name="steps" _uid="1">
<SubTree ID="Inner" _fullpath="Inner::2" _uid="2"/>
<SubTree ID="Leaf" _fullpath="Leaf::5" _uid="5"/></Sequence></BehaviorTree>
<BehaviorTree ID="Inner" _fullpath="Inner">
<SubTree ID="Leaf" _fullpath="Inner/Leaf::3" _uid="3"/></BehaviorTree>
<BehaviorTree ID="Leaf" _fullpath="Inner/Leaf::3"><Wait name="a&#x9b;b" _uid="4"/></BehaviorTree>
<BehaviorTree ID="Leaf" _fullpath="Leaf::5"><Wait name="last" _uid="6"/></BehaviorTree>
<TreeNodesModel><Action ID="Wait"/></TreeNodesModel></root>"#;

    #[test]
    fn a_frame_draws_subtrees_in_place() {
        let rows = rows(TREE).unwrap();
        // Uid 5 has no status, and 99 is not a status.
        let buffer = decode_status(&[1, 0, 1, 2, 0, 2, 3, 0, 13, 4, 0, 99, 6, 0, 1]).unwrap();
        assert_eq!(
            frame(&rows, &buffer),
            "RUNNING         steps\n\
             SUCCESS           Inner\n\
             IDLE (FAILURE)      Leaf\n\
             IDLE                  a\\u{9b}b\n\
             ?                 Leaf\n\
             RUNNING             last\n\
             (1 unknown status bytes read as IDLE)\n"
        );
    }

    #[test]
    fn a_subtree_without_a_tree_of_its_own_is_one_line() {
        let xml = br#"<root><BehaviorTree ID="A"><SubTree ID="A" _uid="1"/></BehaviorTree></root>"#;
        assert_eq!(rows(xml).unwrap().len(), 1);
    }

    #[test]
    fn a_tree_without_a_main_tree_is_refused() {
        assert!(rows(b"<root/>").is_err());
        assert!(rows(b"<root").is_err());
    }

    #[test]
    fn addresses() {
        let ok = |t| address(t).ok().unwrap();
        assert_eq!(ok("robot"), ("robot".to_owned(), 1667));
        assert_eq!(ok("10.0.0.2:1700"), ("10.0.0.2".to_owned(), 1700));
        for bad in ["", ":1667", "robot:", "robot:0", "robot:70000", "a:b:1"] {
            assert!(address(bad).is_err(), "{bad}");
        }
    }
}
