//! Process wait-with-timeout helper replacing `wait-timeout` using only `std`.

use std::io;
use std::process::{Child, ExitStatus};
use std::time::{Duration, Instant};

pub trait ChildExt {
    fn wait_timeout(&mut self, dur: Duration) -> io::Result<Option<ExitStatus>>;
}

impl ChildExt for Child {
    fn wait_timeout(&mut self, dur: Duration) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.try_wait()? {
            return Ok(Some(status));
        }
        if dur.is_zero() {
            return Ok(None);
        }

        let Some(deadline) = Instant::now().checked_add(dur) else {
            return self.wait().map(Some);
        };
        let mut sleep_ms = 1u64;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return self.try_wait();
            }
            let remaining = deadline.saturating_duration_since(now);
            let step = Duration::from_millis(sleep_ms).min(remaining);
            std::thread::sleep(step);
            if let Some(status) = self.try_wait()? {
                return Ok(Some(status));
            }
            sleep_ms = match sleep_ms {
                1 => 2,
                2 => 5,
                5 => 10,
                _ => 25,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn wait_timeout_detects_exit_and_timeout() {
        #[cfg(unix)]
        let mut fast = Command::new("sh").args(["-c", "exit 0"]).spawn().unwrap();
        #[cfg(windows)]
        let mut fast = Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap();

        let status = fast
            .wait_timeout(Duration::from_secs(5))
            .unwrap()
            .expect("fast child should exit");
        assert!(status.success());

        #[cfg(unix)]
        let mut slow = Command::new("sh").args(["-c", "sleep 5"]).spawn().unwrap();
        #[cfg(windows)]
        let mut slow = Command::new("cmd")
            .args(["/C", "ping -n 6 127.0.0.1 >NUL"])
            .spawn()
            .unwrap();

        let timed_out = slow.wait_timeout(Duration::from_millis(40)).unwrap();
        assert!(timed_out.is_none());
        let _ = slow.kill();
        let _ = slow.wait();
    }

    #[test]
    fn wait_timeout_handles_duration_max_without_overflow() {
        #[cfg(unix)]
        let mut child = Command::new("sh")
            .args(["-c", "sleep 0.05"])
            .spawn()
            .unwrap();
        #[cfg(windows)]
        let mut child = Command::new("cmd")
            .args(["/D", "/C", "ping -n 2 127.0.0.1 >NUL"])
            .spawn()
            .unwrap();

        let status = child
            .wait_timeout(Duration::MAX)
            .unwrap()
            .expect("child should exit");
        assert!(status.success());
    }
}
