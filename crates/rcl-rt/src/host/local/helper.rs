//! The threads that make the calls that nothing can end.
//!
//! To start a thread takes several times as long as to give work to one
//! that waits, so a thread that is done waits for the next job. One whose
//! call never returns is not there for a job, and the next job gets a new
//! thread. No thread waits for that one when the program exits. The threads
//! that wait for a job end when the clock of the run goes away, which keeps
//! them ([`Clock::kept`]).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use super::line::Line;
use crate::clock::Clock;

/// The work of a thread.
type Job = Box<dyn FnOnce() + Send>;

/// Does `job` on a thread that `clock` keeps, or on a new one. The caller can
/// stop waiting for it.
pub(super) fn aside(clock: &dyn Clock, job: Job) {
    let kept = clock.kept().map(|kept| {
        let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(kept.get_or_insert_with(|| Arc::new(Helpers::default())))
    });
    match kept
        .as_ref()
        .and_then(|kept| kept.downcast_ref::<Helpers>())
    {
        Some(helpers) => helpers.run(job),
        None => {
            thread::spawn(job);
        }
    }
}

/// The threads of a run.
#[derive(Default)]
struct Helpers(Arc<Mutex<Pool>>);

#[derive(Default)]
struct Pool {
    /// The way to each thread that waits for a job.
    idle: Vec<Arc<Line<Job>>>,
    /// Whether the run is over.
    over: bool,
}

impl Helpers {
    /// Does `job` on a thread that waits, or on a new one.
    fn run(&self, job: Job) {
        let idle = lock(&self.0).idle.pop();
        if let Some(line) = idle {
            line.put(job, usize::MAX);
            return;
        }
        let pool = Arc::clone(&self.0);
        thread::spawn(move || serve(job, &pool));
    }
}

impl Drop for Helpers {
    fn drop(&mut self) {
        let mut pool = lock(&self.0);
        pool.over = true;
        for line in pool.idle.drain(..) {
            line.end();
        }
    }
}

fn lock(pool: &Mutex<Pool>) -> MutexGuard<'_, Pool> {
    pool.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Does `job`, and then every job that comes until the run is over.
fn serve(mut job: Job, pool: &Mutex<Pool>) {
    let line = Arc::new(Line::new());
    loop {
        job();
        {
            let mut pool = lock(pool);
            if pool.over {
                return;
            }
            pool.idle.push(Arc::clone(&line));
        }
        match line.take(None) {
            Ok(next) => job = next,
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    /// Gives what `job` says about its thread.
    fn on(helpers: &Helpers, wait: Option<mpsc::Receiver<()>>) -> thread::ThreadId {
        let (to, id) = mpsc::channel();
        helpers.run(Box::new(move || {
            to.send(thread::current().id()).unwrap();
            if let Some(wait) = wait {
                let _ = wait.recv();
            }
        }));
        id.recv().unwrap()
    }

    fn idle(helpers: &Helpers) -> usize {
        for _ in 0..500 {
            thread::sleep(Duration::from_millis(2));
            let n = lock(&helpers.0).idle.len();
            if n > 0 {
                return n;
            }
        }
        0
    }

    #[test]
    fn a_thread_is_used_again_unless_its_job_never_ends() {
        let helpers = Helpers::default();
        let first = on(&helpers, None);
        assert_eq!(idle(&helpers), 1);
        // The job holds the thread, so the next one gets another.
        let (release, held) = mpsc::channel();
        assert_eq!(on(&helpers, Some(held)), first);
        let second = on(&helpers, None);
        assert_ne!(second, first);
        assert_eq!(idle(&helpers), 1);
        assert_eq!(on(&helpers, None), second);
        // The end of the run ends the threads: one that waits now, and the
        // other one after its job.
        let pool = Arc::downgrade(&helpers.0);
        drop(helpers);
        drop(release);
        for _ in 0..500 {
            if pool.strong_count() == 0 {
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
        panic!("a thread waits for a job after the end of the run");
    }
}
