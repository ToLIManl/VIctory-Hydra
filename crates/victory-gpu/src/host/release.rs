//! Async destruction of D3D12 resources whose GPU work has completed.
//! Keeps COM `Release()` / KMD heap teardown off the submit, relay, and pool locks.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, SyncSender};

const QUEUED_BATCHES: usize = 64;
static WORKER: OnceLock<Option<SyncSender<Batch>>> = OnceLock::new();
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

#[derive(Default)]
pub(crate) struct Batch(Vec<Box<dyn Send>>);

impl Batch {
    pub(crate) fn push<T: Send + 'static>(&mut self, value: T) {
        self.0.push(Box::new(value));
    }

    pub(crate) fn dispatch(self) {
        if self.0.is_empty() {
            return;
        }
        self.dispatch_to(WORKER.get_or_init(start).as_ref());
    }

    fn dispatch_to(self, worker: Option<&SyncSender<Batch>>) {
        let inline = match worker {
            Some(worker) => match worker.try_send(self) {
                Ok(()) => return,
                Err(mpsc::TrySendError::Full(batch) | mpsc::TrySendError::Disconnected(batch)) => batch,
            },
            None => self,
        };
        STATS[2].fetch_add(1, Relaxed);
        let start = std::time::Instant::now();
        drop(inline);
        STATS[3].fetch_add(start.elapsed().as_micros() as u64, Relaxed);
    }
}

pub(crate) fn dispatch_one<T: Send + 'static>(value: T) {
    let mut batch = Batch::default();
    batch.push(value);
    batch.dispatch();
}

fn start() -> Option<SyncSender<Batch>> {
    let (send, receive) = mpsc::sync_channel::<Batch>(QUEUED_BATCHES);
    let launched = std::thread::Builder::new().name("victory-release".into()).spawn(move || {
        for batch in receive {
            let start = std::time::Instant::now();
            drop(batch);
            STATS[0].fetch_add(1, Relaxed);
            STATS[1].fetch_add(start.elapsed().as_micros() as u64, Relaxed);
        }
    });
    if let Err(error) = launched {
        tracing::warn!(%error, "could not start the resource release worker");
        return None;
    }
    Some(send)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SendThread(mpsc::Sender<std::thread::ThreadId>);

    impl Drop for SendThread {
        fn drop(&mut self) {
            let _ = self.0.send(std::thread::current().id());
        }
    }

    #[test]
    fn dispatch_destroys_resources_on_a_worker() {
        let (send, receive) = mpsc::channel();
        let mut batch = Batch::default();
        batch.push(SendThread(send));
        batch.dispatch();
        let thread = receive.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_ne!(thread, std::thread::current().id());
    }
}
