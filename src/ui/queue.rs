//! File operations run one at a time on a single worker, in the order
//! they were requested, so two transfers can never work on the same
//! files at once.

use crate::scheduler::CancellationToken;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Mutex, OnceLock,
    },
    thread,
};

type Job = Box<dyn FnOnce() + Send>;

struct Queue {
    jobs: mpsc::Sender<Job>,
    /// Queued plus running.
    pending: AtomicUsize,
    /// Tokens of everything pending, in order.
    tokens: Mutex<Vec<CancellationToken>>,
}

fn queue() -> &'static Queue {
    static QUEUE: OnceLock<Queue> = OnceLock::new();
    QUEUE.get_or_init(|| {
        let (jobs, receiver) = mpsc::channel::<Job>();
        thread::spawn(move || {
            for job in receiver {
                // A bug in one operation must not stall all later ones.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                let queue = queue();
                queue.lock_tokens().remove(0);
                queue.pending.fetch_sub(1, Ordering::SeqCst);
            }
        });
        Queue {
            jobs,
            pending: AtomicUsize::new(0),
            tokens: Mutex::new(Vec::new()),
        }
    })
}

impl Queue {
    fn lock_tokens(&self) -> std::sync::MutexGuard<'_, Vec<CancellationToken>> {
        self.tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Add a job. Returns `true` if it has to wait for another one first.
pub(crate) fn submit(token: CancellationToken, job: impl FnOnce() + Send + 'static) -> bool {
    let queue = queue();
    let mut tokens = queue.lock_tokens();
    tokens.push(token);
    let waiting = queue.pending.fetch_add(1, Ordering::SeqCst) > 0;
    // Sent under the lock, so tokens and jobs stay in the same order.
    let _ = queue.jobs.send(Box::new(job));
    waiting
}

pub(crate) fn pending() -> usize {
    queue().pending.load(Ordering::SeqCst)
}

/// Ask every running and waiting operation to stop.
pub(crate) fn cancel_all() {
    for token in queue().lock_tokens().iter() {
        token.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn jobs_run_in_order_one_at_a_time_and_survive_a_panic() {
        let (sender, receiver) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let first = sender.clone();
        submit(CancellationToken::new(), move || {
            gate.recv().unwrap();
            first.send(1).unwrap();
        });
        assert!(submit(CancellationToken::new(), || panic!("boom")));
        let token = CancellationToken::new();
        let seen = token.clone();
        assert!(submit(token, move || {
            sender
                .send(if seen.is_cancelled() { 3 } else { 2 })
                .unwrap();
        }));
        // Nothing may overtake the blocked first job.
        assert!(receiver.recv_timeout(Duration::from_millis(50)).is_err());
        cancel_all();
        release.send(()).unwrap();
        assert_eq!(receiver.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        assert_eq!(receiver.recv_timeout(Duration::from_secs(5)).unwrap(), 3);
    }
}
