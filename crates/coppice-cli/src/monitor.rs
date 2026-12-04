//! `coppice monitor` (F13, F14): a live view of a running tree.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{self, IsTerminal, Write};
use std::thread::sleep;
use std::time::Duration;

use coppice_doc::{Document, Element};
use coppice_monitor::{Client, ClientError, DEFAULT_PORT, NodeState, StatusBuffer};

use crate::{Failure, Outcome, refused, status_name, usage, warn};

/// How long one request may wait for its reply.
const TIMEOUT: Duration = Duration::from_secs(1);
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
        Some(port) if !host.is_empty() => Ok((host.to_owned(), port)),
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

/// The nodes of a tree in the runtime form, in the order they are drawn.
/// Each subtree instance is its own `<BehaviorTree>`, drawn under the
/// `<SubTree>` node with the same `_fullpath`.
fn rows(xml: &[u8]) -> Result<Vec<Row>, String> {
    let document = Document::parse(xml).map_err(|e| e.to_string())?;
    let mut trees: HashMap<&str, &Element> = document
        .root_element()
        .child_elements()
        .filter(|e| e.name == "BehaviorTree")
        .map(|e| (e.attribute("_fullpath").unwrap_or(""), e))
        .collect();
    let main = trees.remove("").ok_or("it has no main tree")?;
    let mut rows = Vec::new();
    let mut stack: Vec<(&Element, usize)> = main.child_elements().map(|e| (e, 0)).collect();
    stack.reverse();
    while let Some((e, depth)) = stack.pop() {
        if let Some(uid) = e.attribute("_uid").and_then(|v| v.parse().ok()) {
            let name = e.attribute("name").or_else(|| e.attribute("ID"));
            let mut label = "  ".repeat(depth);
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
        // Taken out of the map, so no tree is drawn twice.
        let subtree = e.attribute("_fullpath").and_then(|path| trees.remove(path));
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
            Err(ClientError::Restarted) => tree = None,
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

    const TREE: &[u8] = br#"<root BTCPP_format="4">
<BehaviorTree ID="Main" _fullpath=""><Sequence name="steps" _uid="1">
<SubTree ID="Inner" _fullpath="inner" _uid="2"/><Wait _uid="5"/></Sequence></BehaviorTree>
<BehaviorTree ID="Inner" _fullpath="inner"><Fallback name="a&#x9b;b" _uid="3">
<SubTree ID="Inner" _fullpath="inner" _uid="4"/></Fallback></BehaviorTree>
<TreeNodesModel><Action ID="Wait"/></TreeNodesModel></root>"#;

    #[test]
    fn a_frame_draws_subtrees_in_place() {
        let rows = rows(TREE).unwrap();
        // Uid 4's path is already drawn: it is not entered again. Uid 5 has
        // no status, and 99 is not a status.
        let buffer = decode_status(&[1, 0, 1, 2, 0, 2, 3, 0, 13, 4, 0, 99]).unwrap();
        assert_eq!(
            frame(&rows, &buffer),
            "RUNNING         steps\n\
             SUCCESS           Inner\n\
             IDLE (FAILURE)      a\\u{9b}b\n\
             IDLE                  Inner\n\
             ?                 Wait\n\
             (1 unknown status bytes read as IDLE)\n"
        );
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
