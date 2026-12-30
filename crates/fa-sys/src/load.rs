//! How busy the whole machine is, to tell how much of it other programs took during a run.
#![allow(unsafe_code)]

/// Processor time used by everything on the machine and processor time there was, in seconds over
/// all processors, both since the machine started.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Processors {
    busy: f64,
    all: f64,
}

/// Less processor time than this passed says nothing: Windows and Linux count in steps of 10 to 16 ms.
const LEAST: f64 = 0.2;

impl Processors {
    /// `None` where the system does not say.
    pub fn now() -> Option<Processors> {
        read()
    }

    /// The share of the machine, 0.0 to 1.0, that others than a program took since `self`, when the
    /// program itself used `own` seconds of processor time in between. `None` when the time was too
    /// short to tell.
    pub fn others_since(self, own: f64) -> Option<f64> {
        read().and_then(|now| self.others_until(now, own))
    }

    fn others_until(self, now: Processors, own: f64) -> Option<f64> {
        let all = now.all - self.all;
        (all >= LEAST && own.is_finite()).then(|| ((now.busy - self.busy - own) / all).clamp(0.0, 1.0))
    }
}

#[cfg(windows)]
fn read() -> Option<Processors> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut idle, mut kernel, mut user) = (zero, zero, zero);
    // SAFETY: three valid places to write to.
    let done = unsafe { GetSystemTimes(&raw mut idle, &raw mut kernel, &raw mut user) };
    let seconds = |t: FILETIME| {
        #[allow(clippy::cast_precision_loss, reason = "a time since the machine started, far below 2^52 steps")]
        let steps = ((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)) as f64;
        steps / 1e7
    };
    // The time in the kernel includes the idle time.
    let all = seconds(kernel) + seconds(user);
    (done != 0).then(|| Processors { busy: all - seconds(idle), all })
}

#[cfg(target_os = "linux")]
fn read() -> Option<Processors> {
    parse(&std::fs::read_to_string("/proc/stat").ok()?)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn read() -> Option<Processors> {
    None
}

/// The first line of `/proc/stat`: user, nice, system, idle, iowait, irq, softirq, steal, then two
/// that are part of user and nice already. All in steps of 10 ms.
#[cfg(any(target_os = "linux", test))]
fn parse(stat: &str) -> Option<Processors> {
    let line = stat.lines().next()?.strip_prefix("cpu ")?;
    let steps: Vec<f64> = line.split_whitespace().take(8).map_while(|n| n.parse().ok()).collect();
    let all: f64 = steps.iter().sum();
    (steps.len() >= 5).then(|| Processors { busy: (all - steps[3] - steps[4]) / 100.0, all: all / 100.0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_program_used_itself_is_not_load() {
        let start = Processors { busy: 10.0, all: 100.0 };
        let end = Processors { busy: 14.0, all: 108.0 };
        assert_eq!(start.others_until(end, 1.0), Some(3.0 / 8.0));
        // the two clocks do not agree to the last step
        assert_eq!(start.others_until(end, 4.1), Some(0.0));
        assert_eq!(start.others_until(Processors { busy: 10.1, all: 100.1 }, 0.0), None);
        assert_eq!(start.others_until(end, f64::NAN), None);
    }

    #[test]
    fn linux_counts_waiting_for_a_disk_as_idle() {
        let read = parse("cpu  100 0 100 700 100 0 0 0 0 0\ncpu0 1 2 3\n").unwrap();
        assert_eq!(read, Processors { busy: 2.0, all: 10.0 });
        assert_eq!(parse("intr 5"), None);
    }

    #[test]
    #[cfg(any(windows, target_os = "linux"))]
    fn a_busy_thread_is_seen() {
        let start = Processors::now().unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_millis(300);
        while std::time::Instant::now() < until {
            std::hint::spin_loop();
        }
        let load = start.others_since(0.0).unwrap();
        assert!(load > 0.0 && load <= 1.0, "{load}");
    }
}
