//! Other programs.

use std::ffi::OsStr;
use std::process::Command;
use std::time::{Duration, Instant};

use crate::journal::log;

const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(60);

/// `program` in group 0: stationd's own group is what the firewall lets
/// through to Yandex, and no child may have it.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let command = Command::new(program);
    #[cfg(target_os = "linux")]
    let command = {
        let mut command = command;
        use std::os::unix::process::CommandExt;
        // SAFETY: geteuid only reads the caller's id.
        if unsafe { libc::geteuid() } == 0 {
            command.gid(0);
        }
        command
    };
    command
}

/// Asks the child `pid` to end. Never SIGKILL: an `aplay` killed outright
/// leaves the dmix's shared memory locked, and every later one waits forever.
pub fn terminate(pid: u32) {
    #[cfg(target_os = "linux")]
    if let Ok(pid) = i32::try_from(pid) {
        // SAFETY: kill(2) only sends a signal; the pid is our own child's.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = pid;
}

/// Runs the program for ever on a thread of its own, starting it again after
/// pauses that grow while it fails at once.
pub fn keep(name: &'static str, make: impl Fn() -> Command + Send + 'static) {
    let started = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let mut pause = FIRST_PAUSE;
            loop {
                let since = Instant::now();
                match make().status() {
                    Ok(status) => log(format_args!("{name}: {status}")),
                    Err(err) => log(format_args!("{name}: {err}")),
                }
                pause = next_pause(pause, since.elapsed());
                std::thread::sleep(pause);
            }
        });
    if let Err(err) = started {
        log(format_args!("{name}: {err}"));
    }
}

fn next_pause(last: Duration, ran: Duration) -> Duration {
    if ran > LONGEST_PAUSE {
        FIRST_PAUSE
    } else {
        (last * 2).min(LONGEST_PAUSE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_grow_until_the_program_runs_for_a_while() {
        let at_once = Duration::ZERO;
        let mut pause = FIRST_PAUSE;
        for _ in 0..10 {
            pause = next_pause(pause, at_once);
        }
        assert_eq!(pause, LONGEST_PAUSE);
        assert_eq!(next_pause(pause, Duration::from_secs(3600)), FIRST_PAUSE);
    }
}
