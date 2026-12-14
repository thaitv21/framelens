//! Returning freed heap memory to the OS.
//!
//! Loading a large page allocates and frees hundreds of megabytes, and every
//! rendered tile passes through large temporary images. The macOS allocator
//! keeps freed regions mapped until the system is under memory pressure, so
//! they still count toward the footprint shown in Activity Monitor.
//! [`request_trim`] hands them back once a burst of work has settled, and
//! [`disable_large_cache`] stops freed large blocks from lingering at all.

use std::{
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Quiet time after the last request before trimming.
const SETTLE: Duration = Duration::from_secs(1);

/// Milliseconds since [`epoch`] of the latest pending request; 0 = none.
static REQUESTED: AtomicU64 = AtomicU64::new(0);

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

fn now_ms() -> u64 {
    epoch().elapsed().as_millis() as u64 + 1
}

/// Turns off the macOS allocator's cache of freed large blocks.
///
/// Parsing a large file frees a few hundred megabytes of large blocks. The
/// allocator keeps them cached for reuse, out of reach of
/// `malloc_zone_pressure_relief`, and only gives them back over the next
/// minute or two: on a 139 MB page the footprint stays near 700 MB instead of
/// 390 MB. The cache can only be turned off through the environment before
/// the allocator starts, so the process re-executes itself once (same pid,
/// same arguments) with `MallocLargeCache=0`. A value already set by the
/// user is respected; if exec fails, the app simply runs with the cache.
/// Call it first thing in `main`, before any thread starts.
pub fn disable_large_cache() {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;
        const VAR: &str = "MallocLargeCache";
        if std::env::var_os(VAR).is_some() {
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let mut args = std::env::args_os();
        let mut cmd = std::process::Command::new(exe);
        if let Some(arg0) = args.next() {
            cmd.arg0(arg0);
        }
        // `exec` only returns if it failed.
        let _ = cmd.args(args).env(VAR, "0").exec();
    }
}

/// Asks for a trim once allocation churn has settled. Cheap: call it after
/// each job, rendered tile or other burst of large allocations.
pub fn request_trim() {
    static TRIMMER: OnceLock<()> = OnceLock::new();
    TRIMMER.get_or_init(|| {
        let _ = thread::Builder::new()
            .name("framelens-trim".into())
            .spawn(|| {
                loop {
                    thread::sleep(SETTLE / 2);
                    let at = REQUESTED.load(Ordering::Acquire);
                    if at != 0
                        && now_ms().saturating_sub(at) >= SETTLE.as_millis() as u64
                        && REQUESTED
                            .compare_exchange(at, 0, Ordering::AcqRel, Ordering::Acquire)
                            .is_ok()
                    {
                        trim();
                    }
                }
            });
    });
    REQUESTED.store(now_ms(), Ordering::Release);
}

/// Hands free allocator regions back to the OS (no-op off macOS).
fn trim() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: a null zone means "all zones" and a goal of 0 means "as much
        // as possible"; only regions holding no live allocations are released.
        unsafe {
            malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
    }
}
