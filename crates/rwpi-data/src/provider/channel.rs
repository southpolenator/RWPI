//! A channel from worker threads to the UI whose receiving end is a future: the UI
//! task sleeps until a value arrives instead of polling. A thread can also block
//! on it (the service's chart history).

use std::collections::VecDeque;
use std::future::poll_fn;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Poll, Waker};

struct Inner<T> {
    queue: VecDeque<T>,
    waker: Option<Waker>,
    senders: usize,
    receiver: bool,
}

struct Shared<T> {
    inner: Mutex<Inner<T>>,
    /// For blocking receives.
    arrived: Condvar,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, Inner<T>> {
        // Plain data, valid even if a holder panicked.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wake(&self, inner: MutexGuard<'_, Inner<T>>) {
        let waker = {
            let mut inner = inner;
            inner.waker.take()
        };
        self.arrived.notify_all();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

pub struct Sender<T> {
    shared: Arc<Shared<T>>,
}

pub struct Receiver<T> {
    shared: Arc<Shared<T>>,
}

pub fn channel<T>() -> (Sender<T>, Receiver<T>) {
    let shared = Arc::new(Shared {
        inner: Mutex::new(Inner {
            queue: VecDeque::new(),
            waker: None,
            senders: 1,
            receiver: true,
        }),
        arrived: Condvar::new(),
    });
    (
        Sender {
            shared: shared.clone(),
        },
        Receiver { shared },
    )
}

impl<T> Sender<T> {
    /// Fails when the receiver is gone.
    pub fn send(&self, value: T) -> Result<(), T> {
        let mut inner = self.shared.lock();
        if !inner.receiver {
            return Err(value);
        }
        inner.queue.push_back(value);
        self.shared.wake(inner);
        Ok(())
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        self.shared.lock().senders += 1;
        Self {
            shared: self.shared.clone(),
        }
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let mut inner = self.shared.lock();
        inner.senders -= 1;
        if inner.senders == 0 {
            self.shared.wake(inner);
        }
    }
}

impl<T> Receiver<T> {
    /// Everything sent since the last receive, oldest first, once there is
    /// something; `None` when every sender is gone and nothing is left.
    pub async fn recv(&self) -> Option<Vec<T>> {
        poll_fn(|cx| {
            let mut inner = self.shared.lock();
            if !inner.queue.is_empty() {
                return Poll::Ready(Some(inner.queue.drain(..).collect()));
            }
            if inner.senders == 0 {
                return Poll::Ready(None);
            }
            inner.waker = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }

    /// Like [`Receiver::recv`], blocking the thread.
    pub fn recv_blocking(&self) -> Option<Vec<T>> {
        let mut inner = self.shared.lock();
        loop {
            if !inner.queue.is_empty() {
                return Some(inner.queue.drain(..).collect());
            }
            if inner.senders == 0 {
                return None;
            }
            inner = self
                .shared
                .arrived
                .wait(inner)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    #[cfg(test)]
    pub fn try_recv_all(&self) -> Vec<T> {
        self.shared.lock().queue.drain(..).collect()
    }

    /// The next value; `None` on timeout or when every sender is gone.
    #[cfg(test)]
    pub fn recv_timeout(&self, timeout: std::time::Duration) -> Option<T> {
        let deadline = std::time::Instant::now() + timeout;
        let mut inner = self.shared.lock();
        loop {
            if let Some(value) = inner.queue.pop_front() {
                return Some(value);
            }
            let left = deadline.checked_duration_since(std::time::Instant::now())?;
            if inner.senders == 0 {
                return None;
            }
            inner = self
                .shared
                .arrived
                .wait_timeout(inner, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        let mut inner = self.shared.lock();
        inner.receiver = false;
        inner.queue.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Wake};

    struct CountWakes(AtomicUsize);

    impl Wake for CountWakes {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn receiving_sleeps_until_a_value_arrives_and_ends_with_the_senders() {
        let (tx, rx) = channel();
        let wakes = Arc::new(CountWakes(AtomicUsize::new(0)));
        let waker = Waker::from(wakes.clone());
        let mut cx = Context::from_waker(&waker);
        let mut recv = Box::pin(rx.recv());
        assert!(recv.as_mut().poll(&mut cx).is_pending());
        tx.send(1).expect("receiver alive");
        tx.send(2).expect("receiver alive");
        assert_eq!(wakes.0.load(Ordering::SeqCst), 1, "woken once");
        assert_eq!(recv.as_mut().poll(&mut cx), Poll::Ready(Some(vec![1, 2])));
        drop(recv);

        let mut recv = Box::pin(rx.recv());
        assert!(recv.as_mut().poll(&mut cx).is_pending());
        drop(tx);
        assert_eq!(
            wakes.0.load(Ordering::SeqCst),
            2,
            "woken when the sender goes"
        );
        assert_eq!(recv.as_mut().poll(&mut cx), Poll::Ready(None));
    }

    #[test]
    fn sending_fails_once_the_receiver_is_gone() {
        let (tx, rx) = channel();
        drop(rx);
        assert_eq!(tx.send(1), Err(1));
    }
}
