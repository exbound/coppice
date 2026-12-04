//! `coppice monitor` against BehaviorTree.CPP 4.9.0's own publisher, served
//! by `tests/harness/monitor_harness` (spec §8). Run by `just oracle`.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

/// A child process, killed when the test ends however it ends.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Running {
    fn start(command: &mut Command) -> (Running, BufReader<ChildStdout>) {
        let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        (Running(child), output)
    }

    fn signal(&self, name: &str) {
        let status = Command::new("kill")
            .args([name, &self.0.id().to_string()])
            .status();
        assert!(status.unwrap().success());
    }
}

struct Harness {
    process: Running,
    output: BufReader<ChildStdout>,
    address: String,
}

impl Harness {
    fn start() -> Harness {
        let program = std::env::var_os("COPPICE_MONITOR_HARNESS")
            .expect("COPPICE_MONITOR_HARNESS is not set: run `just oracle`");
        let (process, mut output) = Running::start(Command::new(program).stdin(Stdio::piped()));
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let port = line.trim_end().strip_prefix("port ").unwrap();
        Harness {
            address: format!("127.0.0.1:{port}"),
            process,
            output,
        }
    }

    fn tell(&mut self, command: &str) {
        writeln!(self.process.0.stdin.as_mut().unwrap(), "{command}").unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        assert_eq!(line, "ok\n", "{command}");
    }
}

fn coppice(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_coppice"));
    command.arg("monitor").args(args);
    command
}

/// The next frame: the lines up to a blank one.
fn next_frame(output: &mut impl BufRead) -> String {
    let mut frame = String::new();
    loop {
        let mut line = String::new();
        assert_ne!(output.read_line(&mut line).unwrap(), 0, "ended: {frame}");
        if line == "\n" {
            return frame;
        }
        frame.push_str(&line);
    }
}

const TICKED: &str = "\
RUNNING         steps
SUCCESS           sets
SUCCESS           Inner
IDLE (SUCCESS)      either
IDLE (FAILURE)        fails
IDLE (SUCCESS)        works
SKIPPED           skips
RUNNING           waits
";

#[test]
#[ignore = "needs the BehaviorTree.CPP harness: run `just oracle`"]
fn once_prints_the_tree_and_every_status() {
    let mut harness = Harness::start();
    harness.tell("tick");
    let out = coppice(&["--once", &harness.address]).output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), TICKED);
    assert!(out.stderr.is_empty());
}

#[test]
#[ignore = "needs the BehaviorTree.CPP harness: run `just oracle`"]
fn the_live_view_follows_the_tree_through_a_restart_and_an_outage() {
    let mut harness = Harness::start();
    let (mut monitor, mut frames) =
        Running::start(coppice(&[&harness.address, "--rate", "50"]).stderr(Stdio::piped()));
    // A frame that never comes fails the test instead of hanging it.
    let pid = monitor.0.id().to_string();
    std::thread::spawn(move || {
        sleep(Duration::from_secs(60));
        let _ = Command::new("kill").arg(pid).status();
    });
    assert!(
        next_frame(&mut frames)
            .lines()
            .all(|l| l.starts_with("IDLE  "))
    );
    harness.tell("tick");
    // A poll may fall within the tick.
    while next_frame(&mut frames) != TICKED {}

    // Nothing is printed while nothing changes, so the next frame is the new
    // publisher's, which starts with every node idle.
    sleep(Duration::from_millis(200));
    harness.tell("restart");
    let frame = next_frame(&mut frames);
    assert!(frame.lines().all(|l| l.starts_with("IDLE  ")), "{frame}");
    harness.tell("halt");
    while !next_frame(&mut frames).starts_with("IDLE (RUNNING)  steps\n") {}

    // Frozen for several tries: one message, and the view is drawn again.
    harness.process.signal("-STOP");
    sleep(Duration::from_millis(4500));
    harness.process.signal("-CONT");
    assert!(next_frame(&mut frames).starts_with("IDLE (RUNNING)  steps\n"));

    monitor.0.kill().unwrap();
    let mut errors = String::new();
    let mut stderr = monitor.0.stderr.take().unwrap();
    stderr.read_to_string(&mut errors).unwrap();
    let outages = errors.matches("no reply within").count();
    assert!((1..=2).contains(&outages), "{errors}");
    assert_eq!(errors.lines().count(), outages, "{errors}");
}
