//! Event-driven, best-effort cold-history maintenance for retained exited panes.
//! A single lazy process-wide worker owns no terminal between bounded steps.
use super::{ghostty, mutex, Shared, SnapshotUnlockWake};
use std::{
    sync::{
        Arc, Condvar, Mutex, OnceLock, Weak,
        atomic::Ordering,
    },
    thread,
    time::Instant,
};

type Terminal = Mutex<ghostty::Backend>;

struct Work {
    due: Instant,
    shared: Weak<Shared>,
    terminal: Weak<Terminal>,
}

#[derive(Default)]
struct Queue {
    pending: Mutex<Vec<Work>>,
    changed: Condvar,
}

static MAINTENANCE: OnceLock<Option<Arc<Queue>>> = OnceLock::new();

fn queue() -> Option<&'static Arc<Queue>> {
    MAINTENANCE
        .get_or_init(|| {
            let queue = Arc::new(Queue::default());
            let worker = queue.clone();
            // Detach one process-wide worker; it sleeps with an empty queue.
            drop(thread::Builder::new()
                .name("myterm-retained-history".into())
                .stack_size(256 * 1024)
                .spawn(move || worker.run())
                .ok()?);
            Some(queue)
        })
        .as_ref()
}

impl Queue {
    fn push(&self, work: Work, shared: &Shared) -> bool {
        let mut pending = mutex(&self.pending);
        // Closing publishes stop before removing its queued weak entry.
        // Check under the queue lock so a concurrent requeue cannot undo it.
        if shared.stop.load(Ordering::Acquire) || pending.try_reserve(1).is_err() {
            return false;
        }
        pending.push(work);
        self.changed.notify_one();
        true
    }

    fn next(&self) -> Work {
        let mut pending = mutex(&self.pending);
        loop {
            let next = pending
                .iter()
                .enumerate()
                .min_by_key(|(_, work)| work.due)
                .map(|(i, work)| (i, work.due));
            if let Some((i, due)) = next {
                let now = Instant::now();
                if due <= now {
                    return pending.swap_remove(i);
                }
                let (guard, _) = self
                    .changed
                    .wait_timeout(pending, due.saturating_duration_since(now))
                    .unwrap_or_else(|error| error.into_inner());
                pending = guard;
            } else {
                // Keep a small reusable queue; a burst of closed panes must
                // not leave a huge empty reservation.
                if pending.capacity() > 256 {
                    *pending = Vec::new();
                }
                pending = self
                    .changed
                    .wait(pending)
                    .unwrap_or_else(|error| error.into_inner());
            }
        }
    }

    fn run(&self) {
        loop {
            let mut work = self.next();
            let Some(shared) = work.shared.upgrade() else {
                continue;
            };
            let Some(terminal) = work.terminal.upgrade() else {
                shared.retained_maintenance.store(false, Ordering::Release);
                continue;
            };
            // Never hold the queue lock while acquiring a terminal. Waiting
            // here uses no CPU and does not block the UI on a timer thread.
            let _snapshot_wake = SnapshotUnlockWake(&shared);
            let mut backend = mutex(&terminal);
            if shared.stop.load(Ordering::Acquire) {
                shared.retained_maintenance.store(false, Ordering::Release);
                continue;
            }
            if let Some(due) = backend.service_retained_compression(Instant::now()) {
                work.due = due;
                if self.push(work, &shared) {
                    continue;
                }
            }
            // Activity admission uses this same terminal lock, so clearing
            // ownership here cannot race a newer compression deadline.
            shared.retained_maintenance.store(false, Ordering::Release);
        }
    }
}

// Called under the terminal lock. A running final PTY compaction, queued job,
// or in-flight job owns the bit; subsequent activity coalesces behind it.
pub(super) fn schedule(shared: &Arc<Shared>, due: Instant) {
    if shared.stop.load(Ordering::Acquire) || !shared.exited.load(Ordering::Acquire) {
        return;
    }
    let Some(terminal) = shared.retained_terminal.get() else {
        return;
    };
    if shared.retained_maintenance.swap(true, Ordering::AcqRel) {
        return;
    }
    let queued = queue().is_some_and(|queue| {
        queue.push(
            Work {
                due,
                shared: Arc::downgrade(shared),
                terminal: terminal.clone(),
            },
            shared,
        )
    });
    if !queued {
        shared.retained_maintenance.store(false, Ordering::Release);
    }
}

// Called on logical close, after stop is published, without the terminal lock.
pub(super) fn cancel(shared: &Shared) {
    if let Some(Some(queue)) = MAINTENANCE.get() {
        let mut pending = mutex(&queue.pending);
        pending.retain(|work| !std::ptr::eq(work.shared.as_ptr(), shared));
        queue.changed.notify_one();
    }
    shared.retained_maintenance.store(false, Ordering::Release);
}
