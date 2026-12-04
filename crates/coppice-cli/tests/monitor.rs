//! `coppice monitor` and `coppice record` against BehaviorTree.CPP 4.9.0's own publisher, served
//! by `tests/harness/monitor_harness` (spec §8). Run by `just oracle`.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

use coppice_btlog::{Log, Status};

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
        // What never comes fails the test instead of hanging it.
        let pid = child.id().to_string();
        std::thread::spawn(move || {
            sleep(Duration::from_secs(60));
            let _ = Command::new("kill").args(["-KILL", &pid]).status();
        });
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
    let (mut once, mut output) = Running::start(&mut coppice(&["--once", &harness.address]));
    let mut frame = String::new();
    output.read_to_string(&mut frame).unwrap();
    assert!(once.0.wait().unwrap().success());
    assert_eq!(frame, TICKED);
}

#[test]
#[ignore = "needs the BehaviorTree.CPP harness: run `just oracle`"]
fn the_live_view_follows_the_tree_through_a_restart_and_an_outage() {
    let mut harness = Harness::start();
    let (mut monitor, mut frames) =
        Running::start(coppice(&[&harness.address, "--rate", "50"]).stderr(Stdio::piped()));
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

/// `coppice record` writing `name`, once it is recording.
struct Recording {
    process: Running,
    messages: BufReader<ChildStderr>,
    path: PathBuf,
}

impl Recording {
    fn start(name: &str, harness: &Harness) -> Recording {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_file(&path);
        let mut command = Command::new(env!("CARGO_BIN_EXE_coppice"));
        command.arg("record").arg(&path).arg(&harness.address);
        command.env("TMPDIR", env!("CARGO_TARGET_TMPDIR"));
        let (mut process, _) = Running::start(command.stderr(Stdio::piped()));
        let mut messages = BufReader::new(process.0.stderr.take().unwrap());
        let mut line = String::new();
        messages.read_line(&mut line).unwrap();
        assert!(line.contains("recording"), "{line}");
        Recording {
            process,
            messages,
            path,
        }
    }

    /// Its exit code and its messages since it started recording.
    fn end(mut self) -> (Option<i32>, String) {
        let mut messages = String::new();
        self.messages.read_to_string(&mut messages).unwrap();
        (self.process.0.wait().unwrap().code(), messages)
    }
}

fn read(path: &Path) -> Log {
    Log::from_bytes(&std::fs::read(path).unwrap()).unwrap()
}

fn plain(log: &Log) -> Vec<(u16, Status)> {
    log.transitions.iter().map(|t| (t.uid, t.status)).collect()
}

#[test]
#[ignore = "needs the BehaviorTree.CPP harness: run `just oracle`"]
fn a_recording_is_the_librarys_own_log_whenever_it_is_stopped() {
    let mut harness = Harness::start();
    let recording = Recording::start("record.btlog", &harness);
    let path = recording.path.clone();
    let theirs = path.with_file_name("record-library.btlog");
    harness.tell(&format!("log {}", theirs.display()));
    for _ in 0..20 {
        harness.tell("tick");
        sleep(Duration::from_millis(50));
    }
    harness.tell("halt");
    harness.tell("endlog");
    // Ctrl-C while a drain waits for its reply: the reply is not dropped.
    harness.process.signal("-STOP");
    sleep(Duration::from_millis(700));
    recording.process.signal("-INT");
    sleep(Duration::from_millis(50));
    harness.process.signal("-CONT");

    let (code, messages) = recording.end();
    let (ours, theirs) = (read(&path), read(&theirs));
    assert_eq!(code, Some(0), "{messages}");
    assert_eq!(
        messages,
        format!(
            "coppice: {}: {} records\n",
            path.display(),
            theirs.transitions.len()
        )
    );
    assert_eq!(ours.xml, theirs.xml);
    assert_eq!(plain(&ours), plain(&theirs));
    for (a, b) in ours.transitions.iter().zip(&theirs.transitions) {
        let apart = ours.absolute_us(a).unwrap() - theirs.absolute_us(b).unwrap();
        assert!(apart.abs() < 50_000, "{apart} us apart");
    }
}

#[test]
#[ignore = "needs the BehaviorTree.CPP harness: run `just oracle`"]
fn a_restart_ends_a_recording_and_keeps_it() {
    let mut harness = Harness::start();
    let recording = Recording::start("restart.btlog", &harness);
    let path = recording.path.clone();
    harness.tell("tick");
    sleep(Duration::from_millis(700));
    harness.tell("restart");
    let (code, messages) = recording.end();
    assert_eq!(code, Some(1), "{messages}");
    assert!(messages.contains("restarted"), "{messages}");
    assert!(!read(&path).transitions.is_empty());
}

#[test]
#[ignore = "needs the BehaviorTree.CPP harness: run `just oracle`"]
fn a_recording_whose_directory_is_gone_is_kept_elsewhere() {
    let mut harness = Harness::start();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("record-gone");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let recording = Recording::start("record-gone/gone.btlog", &harness);
    harness.tell("tick");
    std::fs::remove_dir(&dir).unwrap();
    recording.process.signal("-HUP");
    let (code, messages) = recording.end();
    assert_eq!(code, Some(1), "{messages}");
    let (_, kept) = messages.trim_end().rsplit_once(" is in ").unwrap();
    assert!(!read(Path::new(kept)).transitions.is_empty());
    std::fs::remove_file(kept).unwrap();
}

#[test]
#[ignore = "needs the BehaviorTree.CPP harness: run `just oracle`"]
fn a_recording_whose_name_was_taken_meanwhile_is_kept_beside_it() {
    let mut harness = Harness::start();
    let recording = Recording::start("taken.btlog", &harness);
    let path = recording.path.clone();
    // By now the drains are 250 ms apart: these records are almost surely in
    // the last one, after `stop`.
    sleep(Duration::from_millis(1500));
    harness.tell("tick");
    std::fs::write(&path, b"keep").unwrap();
    recording.process.signal("-TERM");
    let (code, messages) = recording.end();
    assert_eq!(code, Some(1), "{messages}");
    assert_eq!(std::fs::read(&path).unwrap(), b"keep");
    let (_, kept) = messages.trim_end().rsplit_once(" is in ").unwrap();
    assert!(!read(Path::new(kept)).transitions.is_empty());
    std::fs::remove_file(kept).unwrap();
}
