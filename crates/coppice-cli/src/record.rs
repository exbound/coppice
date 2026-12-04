//! `coppice record` (F16): a live session written to a `.btlog` file.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::Duration;

use coppice_btlog::Log;
use coppice_monitor::{Client, ClientError, DEFAULT_PORT, Drain};

use crate::monitor::{TIMEOUT, address};
use crate::{Failure, Outcome, refused, say, temporary, warn, write_new};

const HELP: &str = "\
usage: coppice record <file.btlog> [<host>[:<port>]]

Records a running tree until Ctrl-C, then writes the file. The default
publisher is 127.0.0.1:1667.

- Record from one program at a time. If another one (Groot2, say) starts a
  recording on the same publisher, this one is spoiled, and coppice cannot
  tell.
- BehaviorTree.CPP before 4.10.0 can corrupt its own memory while a recording
  is read from a ticking tree, and so crash the program being recorded. No
  client can prevent it; coppice reads as rarely as it can.";

/// The shortest and the longest wait between drains.
const WAIT: (Duration, Duration) = (Duration::from_millis(10), Duration::from_millis(500));

/// The wait before the next drain, after one `wait` long brought `records`.
/// Each drain may corrupt the publisher's memory (spec §5.6), so they are as
/// rare as a buffer of 1000 records allows: a quarter full, at this rate.
fn next_wait(wait: Duration, records: usize) -> Duration {
    let records = u32::try_from(records).unwrap_or(u32::MAX).max(1);
    (wait * 250 / records).clamp(WAIT.0, WAIT.1)
}

/// What was drained, and what is known to be missing from it.
#[derive(Default)]
struct Recorded {
    log: Vec<coppice_btlog::Transition>,
    /// Drains that came back full.
    full: usize,
    /// Records the publisher sent as zeros.
    lost: usize,
    /// Drains that failed; their records may be gone.
    failed: usize,
}

impl Recorded {
    fn take(&mut self, drain: Drain) {
        self.log.extend(drain.transitions);
        self.full += usize::from(drain.possible_gap);
        self.lost += drain.lost;
    }

    fn report(&self) {
        if self.full > 0 {
            warn(&format!(
                "coppice: the publisher's buffer was full {} times; records may be missing",
                self.full
            ));
        }
        if self.lost > 0 {
            warn(&format!(
                "coppice: {} records were lost by the publisher",
                self.lost
            ));
        }
        if self.failed > 0 {
            warn(&format!(
                "coppice: {} reads failed; records may be missing",
                self.failed
            ));
        }
    }
}

/// A flag that Ctrl-C, a termination request or a closed terminal sets.
fn stop_flag() -> io::Result<Arc<AtomicBool>> {
    use signal_hook::consts::{SIGINT, SIGTERM};
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [
        SIGINT,
        SIGTERM,
        #[cfg(unix)]
        signal_hook::consts::SIGHUP,
    ] {
        signal_hook::flag::register(signal, Arc::clone(&stop))?;
    }
    Ok(stop)
}

pub(crate) fn help() -> Outcome {
    say(&mut io::stdout().lock(), HELP)
}

pub(crate) fn record(output: &Path, target: Option<&str>) -> Outcome {
    let (host, port) = match target {
        Some(target) => address(target)?,
        None => ("127.0.0.1".to_owned(), DEFAULT_PORT),
    };
    // A file that cannot be written is found out before recording.
    if fs::symlink_metadata(output).is_ok() {
        return Err(refused(format!(
            "{}: exists; not overwritten",
            output.display()
        )));
    }
    let _ = fs::remove_file(temporary(output, b"")?);

    let stop = stop_flag().map_err(|e| refused(format!("cannot catch Ctrl-C: {e}")))?;
    let failed = |e: ClientError| refused(format!("{host}:{port}: {e}"));
    let mut client = Client::connect(&host, port, TIMEOUT).map_err(failed)?;
    let xml = client.full_tree().map_err(failed)?.xml;
    let t0_us = client.start_recording().map_err(failed)?;
    warn(&format!(
        "coppice: recording {host}:{port}; Ctrl-C stops and writes {}",
        output.display()
    ));

    let mut recorded = Recorded::default();
    let mut wait = WAIT.0;
    let mut answering = true;
    let mut restarted = false;
    while !restarted {
        sleep(wait);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match client.drain() {
            Ok(drain) => {
                wait = next_wait(wait, drain.transitions.len() + drain.lost);
                recorded.take(drain);
                answering = true;
            }
            // The new publisher is not recording.
            Err(ClientError::Restarted) => restarted = true,
            Err(e) => {
                if answering {
                    warn(&format!("coppice: {host}:{port}: {e}; trying again"));
                }
                answering = false;
                recorded.failed += 1;
            }
        }
    }
    if !restarted {
        // The tail is still buffered after `stop` (spec §5.6).
        match client.stop_recording().and_then(|()| client.drain()) {
            Ok(drain) => recorded.take(drain),
            Err(_) => recorded.failed += 1,
        }
    }

    recorded.report();
    let records = recorded.log.len();
    let log = Log {
        xml,
        t0_us,
        transitions: recorded.log,
    };
    let bytes = log
        .to_bytes()
        .map_err(|e| refused(format!("{}: {e}", output.display())))?;
    if let Err(failure) = write_new(output, &bytes) {
        // A recording cannot be made again: keep it under another name.
        let kept = temporary(output, &bytes)?;
        if let Failure::Refused(why) = failure {
            warn(&format!("coppice: {why}"));
        }
        return Err(refused(format!("the recording is in {}", kept.display())));
    }
    warn(&format!("coppice: {}: {records} records", output.display()));
    if restarted {
        return Err(refused(
            "the publisher restarted, which ended the recording",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drains_are_rare_but_outpace_the_buffer() {
        let ms = Duration::from_millis;
        assert_eq!(next_wait(ms(100), 0), ms(500));
        assert_eq!(next_wait(ms(100), 250), ms(100));
        assert_eq!(next_wait(ms(100), 1000), ms(25));
        assert_eq!(next_wait(ms(10), 1000), ms(10));
    }
}
