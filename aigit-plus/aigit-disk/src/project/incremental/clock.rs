//! CPU counters for the comparison command on macOS.
fn usage_us(who: libc::c_int) -> u64 {
    // SAFETY: getrusage initializes usage on success.
    let mut usage = std::mem::MaybeUninit::uninit();
    if unsafe { libc::getrusage(who, usage.as_mut_ptr()) } != 0 {
        return 0;
    }
    let usage = unsafe { usage.assume_init() };
    [usage.ru_utime, usage.ru_stime]
        .iter()
        .map(|t| (t.tv_sec * 1_000_000 + i64::from(t.tv_usec)) as u64)
        .sum()
}

pub(super) fn time_us() -> u64 {
    usage_us(libc::RUSAGE_SELF) + usage_us(libc::RUSAGE_CHILDREN)
}

// These two timers overlap. Only discovery launches subprocesses.
pub(super) fn thread_us() -> u64 {
    let mut t = std::mem::MaybeUninit::uninit();
    // SAFETY: clock_gettime initializes t on success.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, t.as_mut_ptr()) } != 0 {
        return 0;
    }
    let t = unsafe { t.assume_init() };
    (t.tv_sec * 1_000_000 + t.tv_nsec / 1_000) as u64
}

pub(super) fn discovery_us() -> u64 {
    thread_us() + usage_us(libc::RUSAGE_CHILDREN)
}
