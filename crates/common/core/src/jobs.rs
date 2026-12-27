//! Parallel work for console runtimes: a pool of helper threads that run
//! numbered jobs, fork-join.
//!
//! A runtime splits work it can split (a renderer's lines, say) into jobs
//! and calls [`run`]; the calling thread works on jobs too, and `run`
//! returns once every job is done. How many threads there are is the
//! host's choice ([`set_threads`]), never the runtime's: a runtime must
//! give the same results with one thread as with many, so jobs write only
//! what is theirs.
//!
//! Jobs should not allocate. In a module that can make its memory grow, and
//! another thread may be given some of the new memory before its engine has
//! noticed: clearing it then traps ("memory access out of bounds"), and `run`
//! waits for that job for good. Allocate before calling `run`.
//!
//! Helpers are `std` threads: native threads in a native host, and in a
//! module, workers the host starts on the module's shared memory. A helper
//! takes a job only once it is running, and the caller takes jobs itself,
//! so `run` never waits on a helper that hasn't started.

use std::sync::{Condvar, Mutex, MutexGuard, TryLockError};

/// A job function, its lifetime erased: [`run`] waits for every call to
/// it before returning, so it outlives them all.
#[derive(Clone, Copy)]
struct Job(*const (dyn Fn(usize) + Sync));

// SAFETY: the function is `Sync`, and only called while `run` holds it.
unsafe impl Send for Job {}

struct Work {
    job: Option<Job>,
    /// The next job to take, how many there are, and how many are still
    /// running or not yet taken.
    next: usize,
    count: usize,
    left: usize,
    /// Whether a job panicked.
    panicked: bool,
}

struct Pool {
    work: Mutex<Work>,
    /// Signalled when there are jobs to take, and when the last finishes.
    ready: Condvar,
    done: Condvar,
    /// Helpers started, and the lock `run` holds so only one runs at once.
    helpers: Mutex<usize>,
    running: Mutex<()>,
}

static POOL: Pool = Pool {
    work: Mutex::new(Work {
        job: None,
        next: 0,
        count: 0,
        left: 0,
        panicked: false,
    }),
    ready: Condvar::new(),
    done: Condvar::new(),
    helpers: Mutex::new(0),
    running: Mutex::new(()),
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Use `n` threads, the caller's included: starts helpers until there are
/// `n - 1`. Threads are never stopped, so asking for fewer than there are
/// changes nothing. Returns how many threads there are; fewer than asked
/// if the host could not start more.
pub fn set_threads(n: usize) -> usize {
    let mut helpers = lock(&POOL.helpers);
    while *helpers + 1 < n {
        let spawned = std::thread::Builder::new()
            .name(format!("hoist-job-{}", *helpers + 1))
            .spawn(helper);
        if spawned.is_err() {
            break;
        }
        *helpers += 1;
    }
    *helpers + 1
}

/// How many threads run jobs, the caller's included.
pub fn threads() -> usize {
    *lock(&POOL.helpers) + 1
}

/// Take the next job, if there is one.
fn take(w: &mut Work) -> Option<(Job, usize)> {
    let job = w.job?;
    if w.next >= w.count {
        return None;
    }
    w.next += 1;
    Some((job, w.next - 1))
}

/// Run job `i`, then count it done.
fn finish(job: Job, i: usize) {
    // SAFETY: `run` keeps the function alive until `left` reaches 0.
    let f = unsafe { &*job.0 };
    let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(i))).is_ok();
    let mut w = lock(&POOL.work);
    w.panicked |= !ok;
    w.left -= 1;
    if w.left == 0 {
        w.job = None;
        POOL.done.notify_all();
    }
}

fn helper() {
    loop {
        let (job, i) = {
            let mut w = lock(&POOL.work);
            loop {
                if let Some(t) = take(&mut w) {
                    break t;
                }
                w = POOL.ready.wait(w).unwrap_or_else(|e| e.into_inner());
            }
        };
        finish(job, i);
    }
}

/// Run `f(0)` to `f(n - 1)`, across the pool's threads, and return once
/// all have. Jobs may run in any order and at once, so each must touch
/// only what is its own. Called from a job, it runs the jobs itself.
pub fn run(n: usize, f: &(dyn Fn(usize) + Sync)) {
    let serial = || (0..n).for_each(f);
    if n <= 1 || threads() == 1 {
        return serial();
    }
    let _running = match POOL.running.try_lock() {
        Ok(guard) => guard,
        // A job panicked in an earlier `run`, which passed it on once every
        // job was done: the pool is as good as before.
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        // A job calling `run`, or a second caller: run the jobs here.
        Err(TryLockError::WouldBlock) => return serial(),
    };
    // SAFETY: erases the lifetime; every call to `f` ends before this
    // function returns (it waits for `left` to reach 0 below).
    let f: &'static (dyn Fn(usize) + Sync) = unsafe { std::mem::transmute(f) };
    {
        let mut w = lock(&POOL.work);
        *w = Work {
            job: Some(Job(f)),
            next: 0,
            count: n,
            left: n,
            panicked: false,
        };
        POOL.ready.notify_all();
    }
    loop {
        let taken = take(&mut lock(&POOL.work));
        match taken {
            Some((job, i)) => finish(job, i),
            None => break,
        }
    }
    let mut w = lock(&POOL.work);
    while w.left != 0 {
        w = POOL.done.wait(w).unwrap_or_else(|e| e.into_inner());
    }
    if w.panicked {
        drop(w);
        panic!("a job panicked");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn runs_every_job_once() {
        set_threads(4);
        for n in [0, 1, 3, 64] {
            let seen: Vec<AtomicUsize> = (0..n).map(|_| AtomicUsize::new(0)).collect();
            run(n, &|i| {
                seen[i].fetch_add(1, Ordering::Relaxed);
            });
            assert!(seen.iter().all(|s| s.load(Ordering::Relaxed) == 1));
        }
    }

    /// Whether two jobs run side by side: each waits a while for the other.
    fn side_by_side() -> bool {
        let started = AtomicUsize::new(0);
        let met = AtomicUsize::new(0);
        run(2, &|_| {
            started.fetch_add(1, Ordering::SeqCst);
            let until = Instant::now() + Duration::from_millis(200);
            while started.load(Ordering::SeqCst) < 2 && Instant::now() < until {
                std::thread::yield_now();
            }
            if started.load(Ordering::SeqCst) == 2 {
                met.fetch_add(1, Ordering::SeqCst);
            }
        });
        met.load(Ordering::SeqCst) == 2
    }

    #[test]
    fn a_panic_leaves_the_pool_working() {
        set_threads(3);
        // Another test may have the pool, and then the jobs run in place.
        let poisoned = || {
            let r = std::panic::catch_unwind(|| run(2, &|i| assert_ne!(i, 1, "on purpose")));
            assert!(r.is_err());
            POOL.running.is_poisoned()
        };
        assert!((0..50).any(|_| poisoned()));
        assert!((0..50).any(|_| side_by_side()));
    }

    #[test]
    fn nested_runs_run_in_place() {
        set_threads(3);
        let total = AtomicUsize::new(0);
        run(4, &|_| {
            run(4, &|j| {
                total.fetch_add(j, Ordering::Relaxed);
            })
        });
        assert_eq!(total.load(Ordering::Relaxed), 4 * 6);
    }
}
