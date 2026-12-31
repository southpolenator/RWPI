//! Manual requests only. A slow filesystem can occupy at most one thread,
//! independently of the regular samplers and without delaying shutdown.
use super::channel::{channel, Sender};
use crate::service::{client::CallFailed, source::connect_installed};
use crate::{collectors::open_files, model::open_files::Snapshot};
use anyhow::Context;
use std::future::Future;
use std::sync::{mpsc, Arc, Weak};

struct Request {
    alive: Weak<()>,
    result: Sender<anyhow::Result<Snapshot>>,
}

#[derive(Default)]
pub struct Scanner {
    requests: Option<mpsc::Sender<Request>>,
}

impl Scanner {
    /// Dropping the future cancels the scan. A later request has its own reply channel.
    pub fn request(&mut self) -> impl Future<Output = anyhow::Result<Snapshot>> + 'static {
        let requests = self.worker();
        async move {
            let alive = Arc::new(());
            let (result, receive) = channel();
            requests?
                .send(Request {
                    alive: Arc::downgrade(&alive),
                    result,
                })
                .map_err(|_| anyhow::anyhow!("open files worker stopped"))?;
            let result = receive.recv().await.and_then(|mut batch| batch.pop());
            drop(alive);
            result.context("open files worker stopped")?
        }
    }

    fn worker(&mut self) -> std::io::Result<mpsc::Sender<Request>> {
        if let Some(sender) = &self.requests {
            return Ok(sender.clone());
        }
        let (send, receive) = mpsc::channel::<Request>();
        std::thread::Builder::new()
            .name("open-files".into())
            .spawn(move || {
                for request in receive {
                    let cancelled = || request.alive.strong_count() == 0;
                    if !cancelled() {
                        // Recheck on each request so an install or stop takes
                        // effect without restarting the UI or starting a service.
                        let remote = connect_installed(false).and_then(|client| {
                            client.map(|c| c.open_files(&cancelled)).transpose()
                        });
                        let _ = request.result.send(scan_or_fallback(
                            remote,
                            cancelled,
                            open_files::scan,
                        ));
                    }
                }
            })?;
        self.requests = Some(send.clone());
        Ok(send)
    }
}

fn scan_or_fallback<F: Fn() -> bool>(
    remote: anyhow::Result<Option<Snapshot>>,
    cancelled: F,
    local: impl FnOnce(F) -> anyhow::Result<Snapshot>,
) -> anyhow::Result<Snapshot> {
    match remote {
        Ok(Some(snapshot)) => return Ok(snapshot),
        Ok(None) => {}
        Err(error) if cancelled() || error.is::<CallFailed>() => return Err(error),
        Err(error) => {
            tracing::warn!("open files: service unavailable ({error:#}), scanning locally")
        }
    }
    anyhow::ensure!(!cancelled(), "scan cancelled");
    local(cancelled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::{Context, Poll, Waker};

    #[test]
    fn only_absent_or_disconnected_services_fall_back() {
        let local = |_| {
            Ok(Snapshot {
                unreadable: 7,
                ..Snapshot::default()
            })
        };
        let active = || false;
        for remote in [Ok(None), Err(anyhow::anyhow!("disconnected"))] {
            assert_eq!(
                scan_or_fallback(remote, active, local).unwrap().unreadable,
                7
            );
        }
        let remote = Ok(Some(Snapshot::default()));
        assert_eq!(
            scan_or_fallback(remote, active, local).unwrap().unreadable,
            0
        );
        let failed = Err(CallFailed("failed".into()).into());
        assert!(scan_or_fallback(failed, active, local).is_err());
        assert!(scan_or_fallback(Ok(None), || true, |_| panic!("cancelled")).is_err());
    }

    #[test]
    fn cancellation_retires_only_the_pending_scan_and_discards_late_results() {
        let (send, receive) = mpsc::channel();
        let mut scanner = Scanner {
            requests: Some(send),
        };
        let mut cx = Context::from_waker(Waker::noop());
        let mut first = Box::pin(scanner.request());
        assert!(first.as_mut().poll(&mut cx).is_pending());
        let old = receive.try_recv().unwrap();
        assert_eq!(old.alive.strong_count(), 1);
        drop(first);
        assert_eq!(old.alive.strong_count(), 0);

        let mut next = Box::pin(scanner.request());
        assert!(next.as_mut().poll(&mut cx).is_pending());
        let new = receive.try_recv().unwrap();
        assert!(old.result.send(Ok(Snapshot::default())).is_err());
        assert!(next.as_mut().poll(&mut cx).is_pending());
        assert!(new.result.send(Ok(Snapshot::default())).is_ok());
        assert!(matches!(next.as_mut().poll(&mut cx), Poll::Ready(Ok(_))));
    }
}
