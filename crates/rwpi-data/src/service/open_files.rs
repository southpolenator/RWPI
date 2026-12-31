//! One lazy worker for the service. A slow filesystem can occupy that worker
//! but cannot tie up the pipe, the regular samplers or another worker per UI.
use std::sync::{mpsc, Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use crate::{collectors::open_files, model::open_files::Snapshot};

const POLL: Duration = Duration::from_millis(100);

struct Request {
    alive: Weak<()>,
    result: mpsc::Sender<anyhow::Result<Snapshot>>,
}

#[derive(Default)]
pub(super) struct Queue {
    worker: Mutex<Option<mpsc::SyncSender<Request>>>,
}

impl Queue {
    fn start(&self) -> anyhow::Result<Pending> {
        let mut worker = self.worker.lock().unwrap_or_else(PoisonError::into_inner);
        let sender = match worker.as_ref() {
            Some(sender) => sender,
            None => {
                let capacity = super::server::MAX_CLIENT_PROCESSES
                    * super::server::MAX_CONNECTIONS_PER_PROCESS;
                let (send, receive) = mpsc::sync_channel::<Request>(capacity);
                std::thread::Builder::new()
                    .name("open-files".into())
                    .spawn(move || {
                        for request in receive {
                            let cancelled = || request.alive.strong_count() == 0;
                            if !cancelled() {
                                let _ = request.result.send(open_files::scan(cancelled));
                            }
                        }
                    })?;
                worker.insert(send)
            }
        };
        let (result, receive) = mpsc::channel();
        let alive = Arc::new(());
        sender
            .try_send(Request {
                alive: Arc::downgrade(&alive),
                result,
            })
            .map_err(|_| anyhow::anyhow!("open files worker unavailable"))?;
        Ok(Pending {
            _alive: alive,
            receive,
        })
    }

    /// Return to the pipe periodically so a disconnect drops this client's
    /// pending request. Only the final reply transfers the rows.
    pub(super) fn poll(&self, pending: &mut Option<Pending>) -> anyhow::Result<Option<Snapshot>> {
        let scan = match pending {
            Some(scan) => scan,
            None => pending.insert(self.start()?),
        };
        let result = scan.receive.recv_timeout(POLL);
        if matches!(result, Err(mpsc::RecvTimeoutError::Timeout)) {
            return Ok(None);
        }
        *pending = None;
        result?.map(Some)
    }
}

pub(super) struct Pending {
    _alive: Arc<()>,
    receive: mpsc::Receiver<anyhow::Result<Snapshot>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnect_cancels_only_the_pending_request() {
        let (send, receive) = mpsc::sync_channel(2);
        let queue = Queue {
            worker: Mutex::new(Some(send)),
        };
        let mut first = None;
        assert!(queue.poll(&mut first).unwrap().is_none());
        let old = receive.recv().unwrap();
        let mut second = Some(queue.start().unwrap());
        let next = receive.recv().unwrap();
        drop(first);
        assert!(old.alive.upgrade().is_none());
        assert!(old.result.send(Ok(Snapshot::default())).is_err());
        assert!(next.alive.upgrade().is_some());
        next.result.send(Ok(Snapshot::default())).unwrap();
        assert!(queue.poll(&mut second).unwrap().is_some());
        assert!(second.is_none());
        assert!(receive.try_recv().is_err());
    }
}
