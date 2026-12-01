use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use tokio::sync::mpsc::{channel, Receiver, Sender};

/// In-process topic bus. `notify` wakes subscribers of that topic in this process.
pub trait Notify: Send + Sync {
    fn notify(&self, topic: &[u8]);
    fn generation(&self) -> u64;
    fn open(&self, topics: &[Vec<u8>]) -> Box<dyn LiveWait>;
}

/// One live POST's wait. Dropping it ends the local subscription.
///
/// `wait` must yield. A blocking recv stalls the runtime that is also serving the response.
pub trait LiveWait: Send {
    fn wait<'a>(&'a mut self, timeout: Duration)
        -> Pin<Box<dyn Future<Output = Wait> + Send + 'a>>;
}

/// In-memory topic bus. One process. `notify` wakes every subscriber of that topic.
#[derive(Clone, Default)]
pub struct MemoryNotifier {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    inner: Mutex<HashMap<Vec<u8>, Vec<Weak<Wake>>>>,
    generation: std::sync::atomic::AtomicU64,
}

struct Wake {
    tx: Sender<()>,
}

/// A live POST's subscription. Dropping it unwatches its topics.
pub struct Subscription {
    rx: Receiver<()>,
    topics: Vec<Vec<u8>>,
    shared: Arc<Shared>,
    _wake: Option<Arc<Wake>>,
}

pub enum Wait {
    Notify,
    Timeout,
    Closed,
}

impl Notify for MemoryNotifier {
    fn notify(&self, topic: &[u8]) {
        self.publish(topic);
    }

    fn generation(&self) -> u64 {
        self.shared
            .generation
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn open(&self, topics: &[Vec<u8>]) -> Box<dyn LiveWait> {
        Box::new(self.subscribe(topics))
    }
}

impl MemoryNotifier {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn generation(&self) -> u64 {
        Notify::generation(self)
    }

    pub fn notify(&self, topic: &[u8]) {
        self.publish(topic);
    }

    fn publish(&self, topic: &[u8]) {
        self.shared
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut inner = self
            .shared
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let Some(waiters) = inner.get_mut(topic) else {
            return;
        };
        waiters.retain(|waiter| {
            let Some(wake) = waiter.upgrade() else {
                return false;
            };
            match wake.tx.try_send(()) {
                Ok(()) | Err(tokio::sync::mpsc::error::TrySendError::Full(())) => true,
                Err(tokio::sync::mpsc::error::TrySendError::Closed(())) => false,
            }
        });
    }

    pub fn subscribe(&self, topics: &[Vec<u8>]) -> Subscription {
        let (tx, rx) = channel(1);
        let wake = Arc::new(Wake { tx });
        let mut inner = self
            .shared
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        for topic in topics {
            inner
                .entry(topic.clone())
                .or_default()
                .push(Arc::downgrade(&wake));
        }
        Subscription {
            rx,
            topics: topics.to_vec(),
            shared: Arc::clone(&self.shared),
            _wake: Some(wake),
        }
    }
}

impl LiveWait for Subscription {
    fn wait<'a>(
        &'a mut self,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Wait> + Send + 'a>> {
        Box::pin(async move {
            match tokio::time::timeout(timeout, self.rx.recv()).await {
                Ok(Some(())) => Wait::Notify,
                Ok(None) => Wait::Closed,
                Err(_) => Wait::Timeout,
            }
        })
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self._wake.take();
        let mut inner = self
            .shared
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        for topic in &self.topics {
            let Some(waiters) = inner.get_mut(topic) else {
                continue;
            };
            waiters.retain(|waiter| waiter.strong_count() > 0);
            if waiters.is_empty() {
                inner.remove(topic);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn notify_does_not_wake_other_topics() {
        let bus = MemoryNotifier::new();
        let mut left = bus.subscribe(&[b"a".to_vec()]);
        let mut right = bus.subscribe(&[b"b".to_vec()]);
        bus.notify(b"a");
        assert!(matches!(
            left.wait(Duration::from_millis(20)).await,
            Wait::Notify
        ));
        assert!(matches!(
            right.wait(Duration::from_millis(20)).await,
            Wait::Timeout
        ));
    }

    #[tokio::test]
    async fn notify_coalesces_until_the_waiter_runs() {
        let bus = MemoryNotifier::new();
        let mut sub = bus.subscribe(&[b"a".to_vec()]);
        for _ in 0..100 {
            bus.notify(b"a");
        }
        assert!(matches!(
            sub.wait(Duration::from_millis(20)).await,
            Wait::Notify
        ));
        assert!(matches!(
            sub.wait(Duration::from_millis(20)).await,
            Wait::Timeout
        ));
    }

    #[test]
    fn last_subscriber_drops_the_topic() {
        let bus = MemoryNotifier::new();
        drop(bus.subscribe(&[b"a".to_vec()]));
        let inner = bus.shared.inner.lock().expect("lock");
        assert!(inner.is_empty());
    }
}
