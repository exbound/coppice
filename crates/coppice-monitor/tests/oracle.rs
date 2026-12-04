//! F13 to F16 against BehaviorTree.CPP 4.9.0's own `Groot2Publisher`
//! (spec §8).
//!
//! `tests/harness/monitor_harness` serves it and ticks only when told to.
//! `just oracle` builds it and points `COPPICE_MONITOR_HARNESS` at it. These
//! tests are ignored by a plain `cargo test`, and fail rather than pass when
//! run without it.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

use coppice_btlog::{Log, Status, Transition};
use coppice_monitor::{Client, ClientError, NodeState, TRANSITION_BUFFER};

struct Harness {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    port: u16,
}

impl Harness {
    fn start() -> Harness {
        let program = std::env::var_os("COPPICE_MONITOR_HARNESS")
            .expect("COPPICE_MONITOR_HARNESS is not set: run `just oracle`");
        let mut child = Command::new(program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut harness = Harness {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
            port: 0,
        };
        let line = harness.line();
        harness.port = line.strip_prefix("port ").unwrap().parse().unwrap();
        harness
    }

    fn line(&mut self) -> String {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        assert!(line.ends_with('\n'), "the harness ended: {line:?}");
        line.trim_end().to_owned()
    }

    fn ask(&mut self, command: &str) -> String {
        writeln!(self.input, "{command}").unwrap();
        self.line()
    }

    fn tell(&mut self, command: &str) {
        assert_eq!(self.ask(command), "ok", "{command}");
    }

    fn xml(&mut self) -> Vec<u8> {
        let mut xml = vec![0; self.ask("xml").parse().unwrap()];
        self.output.read_exact(&mut xml).unwrap();
        assert_eq!(self.line(), "");
        xml
    }

    /// Every node's uid and name, in the publisher's order.
    fn nodes(&mut self) -> Vec<(u16, String)> {
        pairs(&self.ask("nodes"))
            .map(|(uid, name)| (uid, name.to_owned()))
            .collect()
    }

    /// The uid and status byte of every transition since the start.
    fn transitions(&mut self) -> Vec<(u16, u8)> {
        pairs(&self.ask("transitions"))
            .map(|(uid, status)| (uid, status.parse().unwrap()))
            .collect()
    }

    /// A client whose session is up.
    fn client(&self) -> Client {
        let mut client = Client::connect("127.0.0.1", self.port, Duration::from_secs(5)).unwrap();
        client.full_tree().unwrap();
        client
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn pairs(line: &str) -> impl Iterator<Item = (u16, &str)> {
    line.split_whitespace().map(|pair| {
        let (uid, value) = pair.split_once(':').unwrap();
        (uid.parse().unwrap(), value)
    })
}

fn plain(transitions: &[Transition]) -> Vec<(u16, u8)> {
    transitions
        .iter()
        .map(|t| (t.uid, t.status.byte()))
        .collect()
}

#[test]
#[ignore = "needs the BehaviorTree.CPP harness: run `just oracle`"]
fn f13_the_tree_is_the_librarys_own_xml_and_a_restart_is_seen() {
    let mut harness = Harness::start();
    let mut client = harness.client();
    let tree = client.full_tree().unwrap();
    assert_eq!(tree.xml, harness.xml());
    assert!(!tree.restarted);

    harness.tell("restart");
    // The old connection may first lose a request to the publisher that
    // went away.
    let seen = (0..5).find_map(|_| match client.status() {
        Err(ClientError::Timeout(_)) => None,
        other => Some(other),
    });
    assert!(
        matches!(seen, Some(Err(ClientError::Restarted))),
        "{seen:?}"
    );
    assert!(client.full_tree().unwrap().restarted);
    client.status().unwrap();
}

#[test]
#[ignore = "needs the BehaviorTree.CPP harness: run `just oracle`"]
fn f14_statuses_decode_as_the_tree_left_them() {
    use NodeState::{IdleAfter, Is};
    let mut harness = Harness::start();
    let mut client = harness.client();
    let nodes = harness.nodes();
    let mut states = |expected: &[(&str, NodeState)]| {
        let buffer = client.status().unwrap();
        assert_eq!(buffer.unknown, []);
        let uids: Vec<u16> = buffer.nodes.iter().map(|n| n.uid).collect();
        let order: Vec<u16> = nodes.iter().map(|(uid, _)| *uid).collect();
        assert_eq!(uids, order);
        let got: Vec<_> = nodes
            .iter()
            .zip(&buffer.nodes)
            .map(|((_, name), n)| (name.as_str(), n.state))
            .collect();
        assert_eq!(got, expected);
    };
    let idle = Is(Status::Idle);
    states(&[
        ("steps", idle),
        ("sets", idle),
        ("inner", idle),
        ("skips", idle),
        ("waits", idle),
        ("either", idle),
        ("fails", idle),
        ("works", idle),
    ]);
    harness.tell("tick");
    states(&[
        ("steps", Is(Status::Running)),
        ("sets", Is(Status::Success)),
        ("inner", Is(Status::Success)),
        ("skips", Is(Status::Skipped)),
        ("waits", Is(Status::Running)),
        ("either", IdleAfter(Status::Success)),
        ("fails", IdleAfter(Status::Failure)),
        ("works", IdleAfter(Status::Success)),
    ]);
    harness.tell("halt");
    states(&[
        ("steps", IdleAfter(Status::Running)),
        ("sets", IdleAfter(Status::Success)),
        ("inner", IdleAfter(Status::Success)),
        ("skips", IdleAfter(Status::Skipped)),
        ("waits", IdleAfter(Status::Running)),
        ("either", IdleAfter(Status::Success)),
        ("fails", IdleAfter(Status::Failure)),
        ("works", IdleAfter(Status::Success)),
    ]);
}

#[test]
#[ignore = "needs the BehaviorTree.CPP harness: run `just oracle`"]
fn f15_blackboards_are_the_librarys_own_dump() {
    let mut harness = Harness::start();
    let mut client = harness.client();
    harness.tell("tick");
    let dump = |harness: &mut Harness, name: &str| -> serde_json::Value {
        serde_json::from_str(&harness.ask(&format!("blackboard {name}"))).unwrap()
    };
    let main = dump(&mut harness, "Main");
    let inner = dump(&mut harness, "inner");
    // The dump holds an integer, a float, a string and an object.
    assert_eq!(main["count"], 3);
    assert_eq!(main["ratio"], 1.5);
    assert_eq!(main["label"], "a;b");
    assert_eq!(main["point"]["y"], -2.0);
    assert_eq!(
        client.blackboard(&["Main", "absent", "inner"]).unwrap(),
        Some(serde_json::json!({"Main": main, "inner": inner}))
    );
    assert_eq!(client.blackboard(&["absent"]).unwrap(), None);
}

#[test]
#[ignore = "needs the BehaviorTree.CPP harness: run `just oracle`"]
fn f16_a_recording_matches_the_librarys_own_log() {
    const TICK: Duration = Duration::from_millis(50);
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("monitor-oracle.btlog");
    let mut harness = Harness::start();
    let mut client = harness.client();
    // Not recorded: `start` clears what came before it.
    harness.tell("tick");
    harness.tell("halt");
    harness.tell(&format!("log {}", path.display()));
    let t0_us = client.start_recording().unwrap();
    let mut recorded = Vec::new();
    for _ in 0..5 {
        harness.tell("tick");
        sleep(TICK);
        recorded.extend(client.drain().unwrap().transitions);
    }
    // The tail: after the last drain but before `stop`, so still buffered.
    harness.tell("halt");
    client.stop_recording().unwrap();
    let tail = client.drain().unwrap();
    assert!(!tail.transitions.is_empty());
    assert!(!tail.possible_gap);
    recorded.extend(tail.transitions);
    harness.tell("endlog");
    // Stopped: nothing more is buffered.
    harness.tell("tick");
    assert_eq!(client.drain().unwrap().transitions, []);

    let log = Log::from_bytes(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(log.xml, client.full_tree().unwrap().xml);
    assert_eq!(plain(&recorded), plain(&log.transitions));
    assert!(recorded.iter().any(|t| t.status == Status::Skipped));
    for (ours, theirs) in recorded.iter().zip(&log.transitions) {
        let ours = t0_us + i64::try_from(ours.offset_us).unwrap();
        let theirs = log.t0_us + i64::try_from(theirs.offset_us).unwrap();
        assert!(
            (ours - theirs).unsigned_abs() < TICK.as_micros() as u64,
            "{ours} against {theirs}"
        );
    }
}

#[test]
#[ignore = "needs the BehaviorTree.CPP harness: run `just oracle`"]
fn f16_a_full_buffer_is_reported_as_a_possible_gap() {
    let mut harness = Harness::start();
    let mut client = harness.client();
    client.start_recording().unwrap();
    harness.tell("tick 400");
    let drain = client.drain().unwrap();
    let all = harness.transitions();
    assert!(all.len() > TRANSITION_BUFFER, "{}", all.len());
    assert!(drain.possible_gap);
    // The publisher kept the newest.
    assert_eq!(
        plain(&drain.transitions),
        all[all.len() - TRANSITION_BUFFER..]
    );
    harness.tell("tick");
    assert!(!client.drain().unwrap().possible_gap);
}
