//! The topic bus that wakes live calls.

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use tokio::sync::mpsc::{channel, Receiver, Sender};

/// Topic bus. `notify` wakes subscribers of that topic.
pub trait Notify: Send + Sync {
    /// Wake every live call that watches `topic`.
    fn notify(&self, topic: &[u8]);

    /// A counter that moves on every notify, for any topic. A live call
    /// reads it around a snapshot whose topics it has not subscribed to yet.
    fn generation(&self) -> u64;

    /// Subscribe to `topics`. The subscription ends when the returned value is dropped.
    fn open(&self, topics: &[Vec<u8>]) -> Box<dyn Waiter>;
}

/// One live POST's subscription. Dropping it ends the subscription.
///
/// A live call keeps its subscription while the next snapshot executes, so a
/// notify that arrives between two `wait` calls must not be lost: the next
/// `wait` reports it.
///
/// `wait` must yield. A blocking recv stalls the runtime that is also serving the response.
pub trait Waiter: Send {
    /// Wait for a notify on one of the topics, for at most `timeout`.
    fn wait<'a>(&'a mut self, timeout: Duration)
        -> Pin<Box<dyn Future<Output = Wait> + Send + 'a>>;
}

/// In-memory topic bus. One process. `notify` wakes every subscriber of that topic.
#[derive(Clone, Default)]
pub struct Memory {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    waiters: Mutex<HashMap<Vec<u8>, Vec<Weak<Wake>>>>,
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

/// How a [`Waiter::wait`] ended.
pub enum Wait {
    /// A watched topic was notified.
    Notify,
    /// Nothing happened within the timeout.
    Timeout,
    /// The bus is gone. The live call ends.
    Closed,
}

impl Notify for Memory {
    fn notify(&self, topic: &[u8]) {
        self.publish(topic);
    }

    fn generation(&self) -> u64 {
        self.shared
            .generation
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn open(&self, topics: &[Vec<u8>]) -> Box<dyn Waiter> {
        Box::new(self.subscribe(topics))
    }
}

impl Memory {
    /// An empty bus. Clones share it.
    pub fn new() -> Self {
        Self::default()
    }

    /// A counter that moves on every notify.
    pub fn generation(&self) -> u64 {
        Notify::generation(self)
    }

    /// Wake every live call that watches `topic`. A mutation calls this after it has changed something.
    pub fn notify(&self, topic: &[u8]) {
        self.publish(topic);
    }

    fn publish(&self, topic: &[u8]) {
        self.shared
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut waiters = self.shared.lock();
        let Some(waiters) = waiters.get_mut(topic) else {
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

    /// Subscribe to `topics`. Dropping the subscription unsubscribes.
    pub fn subscribe(&self, topics: &[Vec<u8>]) -> Subscription {
        // One slot: a notify that lands while nobody waits is kept for the next `wait`.
        let (tx, rx) = channel(1);
        let wake = Arc::new(Wake { tx });
        let mut waiters = self.shared.lock();
        for topic in topics {
            waiters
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

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Vec<u8>, Vec<Weak<Wake>>>> {
        self.waiters
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

impl Waiter for Subscription {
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
        let mut all = self.shared.lock();
        for topic in &self.topics {
            let Some(waiters) = all.get_mut(topic) else {
                continue;
            };
            waiters.retain(|waiter| waiter.strong_count() > 0);
            if waiters.is_empty() {
                all.remove(topic);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn notify_does_not_wake_other_topics() {
        let bus = Memory::new();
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
        let bus = Memory::new();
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
        let bus = Memory::new();
        drop(bus.subscribe(&[b"a".to_vec()]));
        assert!(bus.shared.lock().is_empty());
    }

    #[tokio::test]
    async fn a_notify_between_two_waits_is_kept() {
        let bus = Memory::new();
        let mut sub = bus.subscribe(&[b"a".to_vec()]);
        assert!(matches!(
            sub.wait(Duration::from_millis(5)).await,
            Wait::Timeout
        ));
        // Nobody is waiting now, as while a live call executes its next snapshot.
        bus.notify(b"a");
        assert!(matches!(
            sub.wait(Duration::from_millis(20)).await,
            Wait::Notify
        ));
    }
}
