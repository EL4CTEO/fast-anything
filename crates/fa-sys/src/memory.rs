//! How much memory the machine has left.
#![allow(unsafe_code)]

/// Bytes a new program can use without pushing others out. `None` where the system does not say.
#[cfg(windows)]
pub fn free() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: u32::try_from(size_of::<MEMORYSTATUSEX>()).unwrap_or_default(),
        ..Default::default()
    };
    // SAFETY: `status` is a live structure of the size it states.
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status.ullAvailPhys)
}

#[cfg(not(windows))]
pub fn free() -> Option<u64> {
    available(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

#[cfg(any(not(windows), test))]
fn available(meminfo: &str) -> Option<u64> {
    let kib = meminfo.lines().find_map(|line| line.strip_prefix("MemAvailable:"))?;
    kib.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()?.checked_mul(1024)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_free_memory_is_read() {
        assert_eq!(super::available("MemTotal: 9 kB\nMemAvailable:    2048 kB\n"), Some(2048 * 1024));
        assert_eq!(super::available("MemTotal: 9 kB\n"), None);
        #[cfg(any(windows, target_os = "linux"))]
        assert!(super::free().is_some_and(|bytes| bytes > 0));
    }
}
