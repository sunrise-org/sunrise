//! Keep pool workers off the dedicated server tick thread's physical core on Linux.
//!
//! Off unless the environment has `SUNRISE_TICK_CORE=own`: it costs new terrain where generation is the limit. On two
//! cores 16 flying bots got about half the new chunks. Machines with more cores, or with fast and slow ones, are unmeasured.

#[cfg(target_os = "linux")]
pub(crate) use linux::avoid_tick_core;
#[cfg(target_os = "linux")]
pub use linux::mark_tick_core;

/// Records the calling tick thread's current CPU so pool workers avoid its physical core.
#[cfg(not(target_os = "linux"))]
pub fn mark_tick_core() {}

#[cfg(not(target_os = "linux"))]
pub(crate) fn avoid_tick_core() {}

#[cfg(target_os = "linux")]
mod linux {
    use std::cell::Cell;
    use std::io::Error;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::{Once, OnceLock};
    use std::time::{Duration, Instant};

    const UNSET: i32 = -1;
    const REPUBLISH_INTERVAL: Duration = Duration::from_secs(1);
    /// How long a worker waits after a refused move before it tries again.
    const RETRY_INTERVAL: Duration = Duration::from_secs(1);
    // `cpu_set_t` holds 1024 bits on Linux; using its size avoids musl's older `CPU_SETSIZE` of 128.
    const CPU_SET_BITS: usize = std::mem::size_of::<libc::cpu_set_t>() * 8;

    static TICK_CPU: AtomicI32 = AtomicI32::new(UNSET);

    /// The CPUs a worker may use without this module, and those this module last left it.
    #[derive(Clone, Copy)]
    struct Masks {
        own: libc::cpu_set_t,
        applied: libc::cpu_set_t,
    }

    thread_local! {
        static LAST_PUBLISHED: Cell<Option<(i32, Instant)>> = const { Cell::new(None) };
        /// The tick CPU this worker has moved away from.
        static SETTLED: Cell<i32> = const { Cell::new(UNSET) };
        static RETRY_AT: Cell<Option<Instant>> = const { Cell::new(None) };
        static MASKS: Cell<Option<Masks>> = const { Cell::new(None) };
    }

    fn enabled() -> bool {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        *ENABLED.get_or_init(|| {
            let value = std::env::var_os("SUNRISE_TICK_CORE").unwrap_or_default();
            let value = value.to_string_lossy();
            asks_for_own_core(&value).unwrap_or_else(|| {
                log::warn!(
                    "Sunrise: SUNRISE_TICK_CORE is \"{value}\", not \"own\" or \"shared\", so the workers share the tick thread's core"
                );
                false
            })
        })
    }

    /// Whether `SUNRISE_TICK_CORE` asks for a core without workers; `None` for a value it doesn't have.
    fn asks_for_own_core(value: &str) -> Option<bool> {
        match value.trim().to_ascii_lowercase().as_str() {
            "own" => Some(true),
            "" | "shared" => Some(false),
            _ => None,
        }
    }

    /// Records the calling tick thread's current CPU without changing its affinity.
    /// A changed CPU is published at most once per [`REPUBLISH_INTERVAL`].
    pub fn mark_tick_core() {
        if enabled() {
            publish_tick_core();
        }
    }

    fn publish_tick_core() {
        // SAFETY: `sched_getcpu` takes no arguments and reads the calling thread's current CPU.
        let cpu = unsafe { libc::sched_getcpu() };
        if cpu < 0 || cpu as usize >= CPU_SET_BITS {
            static WARNED: Once = Once::new();
            WARNED.call_once(|| {
                log::warn!(
                    "Sunrise: the tick thread's CPU is unknown ({cpu}: {}), so the workers may share its core",
                    Error::last_os_error()
                );
            });
            return;
        }
        let publish = LAST_PUBLISHED.with(|cell| {
            let Some((prev, at)) = cell.get() else {
                cell.set(Some((cpu, Instant::now())));
                return true;
            };
            if prev == cpu {
                return false;
            }
            let now = Instant::now();
            if now.duration_since(at) < REPUBLISH_INTERVAL {
                return false;
            }
            cell.set(Some((cpu, now)));
            true
        });
        if publish {
            TICK_CPU.store(cpu, Ordering::Relaxed);
        }
    }

    /// Moves the calling pool worker off the published tick core (scheduling hint).
    pub(crate) fn avoid_tick_core() {
        let cpu = TICK_CPU.load(Ordering::Relaxed);
        if cpu != UNSET && SETTLED.get() != cpu {
            settle(cpu, Instant::now(), leave_core);
        }
    }

    /// Runs `leave` for the tick CPU `cpu`, again after [`RETRY_INTERVAL`] when it fails.
    fn settle(cpu: i32, now: Instant, leave: impl FnOnce(usize) -> bool) {
        if RETRY_AT.get().is_some_and(|at| now < at) {
            return;
        }
        if leave(cpu as usize) {
            SETTLED.set(cpu);
            RETRY_AT.set(None);
        } else {
            RETRY_AT.set(Some(now + RETRY_INTERVAL));
        }
    }

    /// Limits the calling thread to its own CPUs without `cpu`'s core. Whether the OS took it.
    fn leave_core(cpu: usize) -> bool {
        let Some(live) = current_affinity() else {
            return false;
        };
        let masks = masks_without_core(MASKS.get(), live, &thread_siblings(cpu));
        if !same_cpus(&masks.applied, &live) {
            // SAFETY: pid 0 sets only the calling thread's own affinity from a live `cpu_set_t`.
            let rc = unsafe {
                libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &masks.applied)
            };
            if rc != 0 {
                static WARNED: Once = Once::new();
                WARNED.call_once(|| {
                    log::warn!(
                        "Sunrise: a worker could not leave the tick thread's core, and will try again: {}",
                        Error::last_os_error()
                    );
                });
                return false;
            }
        }
        MASKS.set(Some(masks));
        true
    }

    /// The masks for a worker now limited to `live`. When `live` is not what this module last applied,
    /// someone else set it (`taskset`, a container's cpuset), and it is the worker's own from now on.
    fn masks_without_core(
        before: Option<Masks>,
        live: libc::cpu_set_t,
        siblings: &[usize],
    ) -> Masks {
        let own = before
            .filter(|masks| same_cpus(&masks.applied, &live))
            .map_or(live, |masks| masks.own);
        Masks {
            own,
            applied: mask_without_core(&own, siblings),
        }
    }

    fn same_cpus(a: &libc::cpu_set_t, b: &libc::cpu_set_t) -> bool {
        // SAFETY: compares two initialized `cpu_set_t` values.
        unsafe { libc::CPU_EQUAL(a, b) }
    }

    fn cpu_count(set: &libc::cpu_set_t) -> usize {
        // SAFETY: reads bit counts from an initialized `cpu_set_t`.
        unsafe { libc::CPU_COUNT(set) as usize }
    }

    fn current_affinity() -> Option<libc::cpu_set_t> {
        // SAFETY: `cpu_set_t` is plain integer words; all-zero is valid and cleared.
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: pid 0 reads the calling thread's own affinity into `set` of matching size.
        let rc =
            unsafe { libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) };
        if rc != 0 {
            static WARNED: Once = Once::new();
            WARNED.call_once(|| {
                log::warn!(
                    "Sunrise: a thread's CPUs could not be read, so the workers may share the tick thread's core: {}",
                    Error::last_os_error()
                );
            });
            return None;
        }
        Some(set)
    }

    /// The CPUs that share `cpu`'s physical core, itself included.
    fn thread_siblings(cpu: usize) -> Vec<usize> {
        let path = format!("/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list");
        let read = std::fs::read_to_string(&path);
        let siblings = read.as_deref().map(parse_cpu_list).unwrap_or_default();
        if !siblings.is_empty() {
            return siblings;
        }
        static WARNED: Once = Once::new();
        WARNED.call_once(|| {
            log::warn!(
                "Sunrise: {path} does not name a core's threads ({read:?}), so the workers only leave the tick thread's own CPU"
            );
        });
        vec![cpu]
    }

    fn parse_cpu_list(text: &str) -> Vec<usize> {
        let mut cpus = Vec::new();
        for part in text.trim().split(',') {
            if part.is_empty() {
                continue;
            }
            let range: Option<(usize, usize)> = match part.split_once('-') {
                Some((a, b)) => a.trim().parse().ok().zip(b.trim().parse().ok()),
                None => part.trim().parse().ok().map(|n| (n, n)),
            };
            let Some((start, end)) = range else {
                return Vec::new();
            };
            if start > end || start >= CPU_SET_BITS {
                continue;
            }
            cpus.extend(start..=end.min(CPU_SET_BITS - 1));
        }
        cpus
    }

    fn mask_without_core(allowed: &libc::cpu_set_t, siblings: &[usize]) -> libc::cpu_set_t {
        let mut mask = *allowed;
        for &cpu in siblings {
            if cpu < CPU_SET_BITS {
                // SAFETY: `cpu < CPU_SET_BITS` keeps the bit index within `mask`.
                unsafe { libc::CPU_CLR(cpu, &mut mask) };
            }
        }
        if cpu_count(&mask) == 0 {
            *allowed
        } else {
            mask
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn cpu_set(cpus: &[usize]) -> libc::cpu_set_t {
            // SAFETY: `cpu_set_t` is plain integer words; all-zero is valid and cleared.
            let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
            for &cpu in cpus {
                assert!(cpu < CPU_SET_BITS);
                // SAFETY: `cpu < CPU_SET_BITS` keeps the bit index within `set`.
                unsafe { libc::CPU_SET(cpu, &mut set) };
            }
            set
        }

        struct ResetTickCpu(i32);

        impl Drop for ResetTickCpu {
            fn drop(&mut self) {
                TICK_CPU.store(self.0, Ordering::Relaxed);
                LAST_PUBLISHED.set(None);
            }
        }

        #[test]
        fn parses_sibling_list_formats() {
            assert_eq!(parse_cpu_list("0-1\n"), [0, 1]);
            assert_eq!(parse_cpu_list("0,4\n"), [0, 4]);
            assert_eq!(parse_cpu_list("0-1,8-9\n"), [0, 1, 8, 9]);
            assert_eq!(parse_cpu_list("0,4-5,12\n"), [0, 4, 5, 12]);
            assert_eq!(parse_cpu_list("3\n"), [3]);
            assert_eq!(parse_cpu_list(""), Vec::<usize>::new());
            assert_eq!(parse_cpu_list("bad\n"), Vec::<usize>::new());
            assert_eq!(parse_cpu_list("5-2\n"), Vec::<usize>::new());
            assert_eq!(parse_cpu_list("0,1024\n"), [0]);
            assert_eq!(parse_cpu_list("1022-1030\n"), [1022, 1023]);
            assert_eq!(parse_cpu_list("1024-1030\n"), Vec::<usize>::new());
        }

        #[test]
        fn mask_excludes_core_siblings_respecting_allowed_set() {
            let allowed = cpu_set(&[0, 1, 2, 3]);
            assert!(same_cpus(
                &mask_without_core(&allowed, &[0, 2]),
                &cpu_set(&[1, 3])
            ));

            let single_core = cpu_set(&[0, 1]);
            assert!(same_cpus(
                &mask_without_core(&single_core, &[0, 1]),
                &single_core
            ));

            let restricted = cpu_set(&[2, 3, 5]);
            assert!(same_cpus(
                &mask_without_core(&restricted, &[0, 2]),
                &cpu_set(&[3, 5])
            ));

            assert!(same_cpus(
                &mask_without_core(&single_core, &[CPU_SET_BITS, 0]),
                &cpu_set(&[1])
            ));
        }

        /// Two threads a core: CPU n and n + 4.
        fn paired(cpu: usize) -> Vec<usize> {
            vec![cpu % 4, cpu % 4 + 4]
        }

        #[test]
        fn a_worker_returns_to_its_own_cpus_when_the_tick_moves() {
            let all = cpu_set(&[0, 1, 2, 3, 4, 5, 6, 7]);
            let first = masks_without_core(None, all, &paired(0));
            assert!(same_cpus(&first.applied, &cpu_set(&[1, 2, 3, 5, 6, 7])));
            let second = masks_without_core(Some(first), first.applied, &paired(1));
            assert!(same_cpus(&second.applied, &cpu_set(&[0, 2, 3, 4, 6, 7])));
        }

        #[test]
        fn a_mask_set_from_outside_becomes_the_workers_own() {
            let all = cpu_set(&[0, 1, 2, 3, 4, 5, 6, 7]);
            let first = masks_without_core(None, all, &paired(0));
            // `taskset` narrows the worker while it runs: the next moves stay inside.
            let taskset = cpu_set(&[1, 2, 5]);
            let second = masks_without_core(Some(first), taskset, &paired(1));
            assert!(same_cpus(&second.applied, &cpu_set(&[2])));
            let third = masks_without_core(Some(second), second.applied, &paired(3));
            assert!(same_cpus(&third.applied, &taskset));
        }

        #[test]
        fn the_workers_share_the_core_unless_asked() {
            for (value, own) in [
                ("", Some(false)),
                ("shared", Some(false)),
                ("own", Some(true)),
                (" Own ", Some(true)),
                ("1", None),
            ] {
                assert_eq!(asks_for_own_core(value), own, "{value:?}");
            }
        }

        #[test]
        fn a_refused_move_is_tried_again() {
            std::thread::spawn(|| {
                let start = Instant::now();
                settle(2, start, |_| false);
                assert_eq!(SETTLED.get(), UNSET);
                settle(2, start + RETRY_INTERVAL / 2, |_| {
                    panic!("tried again too soon")
                });
                settle(2, start + RETRY_INTERVAL, |cpu| cpu == 2);
                assert_eq!(SETTLED.get(), 2);
            })
            .join()
            .unwrap();
        }

        #[test]
        fn spawned_thread_avoids_published_tick_core() {
            let before = current_affinity().expect("sched_getaffinity");
            let _reset = ResetTickCpu(TICK_CPU.load(Ordering::Relaxed));
            publish_tick_core();
            let published = TICK_CPU.load(Ordering::Relaxed);
            assert!(published >= 0 && (published as usize) < CPU_SET_BITS);
            let after = current_affinity().expect("sched_getaffinity");
            assert!(same_cpus(&before, &after));

            let worker = std::thread::spawn(|| {
                avoid_tick_core();
                current_affinity().expect("sched_getaffinity")
            })
            .join()
            .unwrap();

            let expected = mask_without_core(&before, &thread_siblings(published as usize));
            assert!(same_cpus(&worker, &expected));
        }
    }
}
