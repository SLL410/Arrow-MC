//! Read-only current-thread CPU time for tick telemetry.
//! No wall-clock substitution: unsupported platforms and failed queries
//! leave the observation unavailable.

use std::time::Duration;

/// Cumulative CPU time consumed by the calling OS thread, if measurable.
#[cfg(all(
    target_pointer_width = "64",
    any(target_os = "linux", target_os = "macos")
))]
pub fn current_thread_cpu_time() -> Option<Duration> {
    // R481: only audited 64-bit POSIX timespec layouts. Do not assume the
    // time_t/time64 ABI of 32-bit Linux targets.
    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }

    #[cfg(target_os = "linux")]
    const CLOCK_THREAD_CPUTIME_ID: i32 = 3;
    #[cfg(target_os = "macos")]
    const CLOCK_THREAD_CPUTIME_ID: i32 = 16;

    // SAFETY: the audited 64-bit POSIX declaration uses the platform C
    // calling convention, clockid_t and the exact repr(C) timespec layout.
    unsafe extern "C" {
        fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
    }

    let mut sample = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: sample is an aligned, initialized, writable stack allocation
    // of the audited ABI type. This clock only queries the current thread.
    let result = unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut sample) };
    if result != 0 || !(0..1_000_000_000).contains(&sample.tv_nsec) {
        return None;
    }
    Some(Duration::new(
        u64::try_from(sample.tv_sec).ok()?,
        u32::try_from(sample.tv_nsec).ok()?,
    ))
}

/// Cumulative CPU time consumed by the calling OS thread, if measurable.
#[cfg(windows)]
pub fn current_thread_cpu_time() -> Option<Duration> {
    use std::ffi::c_void;

    // FILETIME is a pair of DWORDs on both Windows pointer widths.
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    impl FileTime {
        fn ticks_100ns(self) -> u64 {
            (u64::from(self.high) << 32) | u64::from(self.low)
        }
    }

    // SAFETY: these declarations use kernel32's system ABI. The current
    // thread pseudo-handle is borrowed; GetThreadTimes writes four FILETIMEs.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "GetCurrentThread"]
        fn get_current_thread() -> *mut c_void;
        #[link_name = "GetThreadTimes"]
        fn get_thread_times(
            thread: *mut c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }

    let mut creation = FileTime::default();
    let mut exit = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();
    // SAFETY: the current-thread pseudo-handle is valid for this read-only
    // query and does not need closing. All four output pointers are distinct,
    // writable, properly aligned stack allocations of the exact FILETIME ABI.
    let result = unsafe {
        get_thread_times(
            get_current_thread(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if result == 0 {
        return None;
    }
    let ticks = kernel.ticks_100ns().saturating_add(user.ticks_100ns());
    Some(Duration::from_nanos(ticks.saturating_mul(100)))
}

/// Unsupported or unaudited platforms do not provide a CPU sample.
#[cfg(not(any(
    windows,
    all(
        target_pointer_width = "64",
        any(target_os = "linux", target_os = "macos")
    )
)))]
pub fn current_thread_cpu_time() -> Option<Duration> {
    None
}

/// CPU elapsed time for a span within the same OS thread. Moving a span
/// to a different thread cannot turn unrelated CPU counters into a sample.
pub struct ThreadCpuSpan {
    start: Option<Duration>,
    thread_id: std::thread::ThreadId,
}

impl ThreadCpuSpan {
    pub fn start() -> Self {
        Self {
            start: current_thread_cpu_time(),
            thread_id: std::thread::current().id(),
        }
    }

    pub fn elapsed(&self) -> Option<Duration> {
        if self.thread_id != std::thread::current().id() {
            return None;
        }
        Some(current_thread_cpu_time()?.saturating_sub(self.start?))
    }
}
