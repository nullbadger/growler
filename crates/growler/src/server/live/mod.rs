//! The items of one live POST, between the task that executes snapshots and
//! the response body that sends them.
//!
//! The mailbox holds one unsent snapshot. A newer snapshot replaces it: the
//! client replaces its state anyway, so only the latest matters. `seq` is
//! given out when an item is handed to the transport, so the client never
//! sees a gap. A client that is still behind when a second snapshot would be
//! replaced is cut off with `unavailable`.

mod stream;

use std::{
    collections::HashMap,
    future::poll_fn,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    task::{Context, Poll, Waker},
    time::Duration,
};

use crate::exec::Budget;
use crate::wire::{ErrorCode, Response, Value};

/// The shortest ping interval. A zero interval would spin.
const MIN_PING: Duration = Duration::from_millis(10);

/// Caps and timing for live POSTs. Set with `App::with_live_limits`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Open live POSTs per caller. Anonymous callers share one count.
    pub per_caller: u32,
    /// Open live POSTs in this process.
    pub total: u32,
    /// How often an idle stream sends a `ping` item. An interval under 10 ms is 10 ms.
    pub ping: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            per_caller: 32,
            total: 256,
            ping: Duration::from_secs(30),
        }
    }
}

impl Limits {
    /// The same limits with the ping interval raised to the shortest one allowed.
    pub(crate) fn checked(self) -> Self {
        Self {
            ping: self.ping.max(MIN_PING),
            ..self
        }
    }
}

/// Open live POSTs by caller id.
#[derive(Clone, Default)]
pub(crate) struct Posts(Arc<Mutex<HashMap<String, u32>>>);

impl Posts {
    /// Count one more live POST for `caller`, or refuse.
    fn lease(&self, caller: &str, limits: &Limits) -> Option<Lease> {
        let mut posts = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        let total = posts.values().copied().sum::<u32>();
        let count = posts.get(caller).copied().unwrap_or(0);
        if count >= limits.per_caller || total >= limits.total {
            return None;
        }
        posts.insert(caller.to_owned(), count + 1);
        Some(Lease {
            posts: self.clone(),
            caller: caller.to_owned(),
        })
    }
}

struct Lease {
    posts: Posts,
    caller: String,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut posts = self
            .posts
            .0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(count) = posts.get_mut(&self.caller) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                posts.remove(&self.caller);
            }
        }
    }
}

/// What the client has not taken yet.
#[derive(Default)]
enum Pending {
    #[default]
    Nothing,
    Ping,
    Snapshot {
        item: Response,
        /// This snapshot took the place of one the client never saw.
        replaced: bool,
    },
}

/// Whether the executing task may still put items in.
#[derive(Default)]
enum Flow {
    #[default]
    Open,
    /// Nothing more comes. `last` ends the stream, after what is pending.
    Finished { last: Option<Response> },
}

#[derive(Default)]
struct State {
    pending: Pending,
    flow: Flow,
    reader: Option<Waker>,
}

/// What the reader takes out of the mailbox in one step.
enum Taken {
    Snapshot(Response),
    Ping,
    /// The stream is over. This is its last item, if it has one.
    End(Option<Response>),
}

impl State {
    fn wake(&mut self) {
        if let Some(waker) = self.reader.take() {
            waker.wake();
        }
    }

    /// The next thing to send. `None` while there is nothing.
    fn take(&mut self) -> Option<Taken> {
        match std::mem::take(&mut self.pending) {
            Pending::Snapshot { item, .. } => Some(Taken::Snapshot(item)),
            Pending::Ping => Some(Taken::Ping),
            Pending::Nothing => match &mut self.flow {
                Flow::Finished { last } => Some(Taken::End(last.take())),
                Flow::Open => None,
            },
        }
    }
}

struct Mailbox {
    id: String,
    state: Mutex<State>,
    gone: AtomicBool,
    left: tokio::sync::Notify,
}

impl Mailbox {
    pub(crate) fn new(id: &str) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_owned(),
            state: Mutex::new(State::default()),
            gone: AtomicBool::new(false),
            left: tokio::sync::Notify::new(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Put in the latest snapshot. False when the stream is over: the client
    /// left, or it was cut off for being too slow.
    pub(crate) fn push(&self, snapshot: Response) -> bool {
        if self.is_gone() {
            return false;
        }
        let mut state = self.lock();
        if matches!(state.flow, Flow::Finished { .. }) {
            return false;
        }
        let replaced = match std::mem::take(&mut state.pending) {
            // The client is still behind after one replacement. It is cut off.
            Pending::Snapshot { replaced: true, .. } => {
                let slow = Response::failure(&self.id, ErrorCode::Unavailable, "slow client");
                state.flow = Flow::Finished { last: Some(slow) };
                state.wake();
                return false;
            }
            Pending::Snapshot { .. } => true,
            Pending::Ping | Pending::Nothing => false,
        };
        state.pending = Pending::Snapshot {
            item: snapshot,
            replaced,
        };
        state.wake();
        true
    }

    /// Queue a ping, unless something is already waiting to be sent.
    pub(crate) fn ping(&self) {
        let mut state = self.lock();
        if matches!(state.pending, Pending::Nothing) {
            state.pending = Pending::Ping;
            state.wake();
        }
    }

    /// End the stream with `last` as its final item. An unsent snapshot is still sent first.
    pub(crate) fn finish(&self, last: Option<Response>) {
        let mut state = self.lock();
        if matches!(state.flow, Flow::Open) {
            state.flow = Flow::Finished { last };
            state.wake();
        }
    }

    pub(crate) fn is_gone(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }

    /// Resolves when the client has gone away.
    pub(crate) async fn gone(&self) {
        if self.is_gone() {
            return;
        }
        // `notify_one` leaves a permit, so a departure between the check and the await is not lost.
        self.left.notified().await;
    }

    fn leave(&self) {
        self.gone.store(true, Ordering::SeqCst);
        self.left.notify_one();
    }
}

/// The items of one live call, in order.
///
/// Returned by `App::live`. The HTTP handler sends them as the response body.
/// A test or another transport can read them directly. Dropping it ends the
/// call, like a client that aborts the POST.
pub struct Frames {
    mailbox: Arc<Mailbox>,
    cancel: Arc<Budget>,
    seq: u64,
    done: bool,
}

impl Frames {
    fn new(mailbox: Arc<Mailbox>, cancel: Arc<Budget>) -> Self {
        Self {
            mailbox,
            cancel,
            seq: 0,
            done: false,
        }
    }

    /// The next item as CBOR. `None` when the stream has ended.
    pub async fn next(&mut self) -> Option<Vec<u8>> {
        poll_fn(|cx| self.poll_next(cx)).await
    }

    pub(crate) fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Vec<u8>>> {
        if self.done {
            return Poll::Ready(None);
        }
        let taken = {
            let mut state = self.mailbox.lock();
            let taken = state.take();
            if taken.is_none() {
                state.reader = Some(cx.waker().clone());
            }
            taken
        };
        Poll::Ready(match taken {
            None => return Poll::Pending,
            Some(Taken::Snapshot(item)) => Some(self.number(item)),
            Some(Taken::Ping) => Some(self.ping()),
            Some(Taken::End(last)) => {
                self.done = true;
                last.map(|last| self.number(last))
            }
        })
    }

    /// `seq` is given out here, when an item is handed over, so it has no gaps.
    /// An item was held to the response limit when it was put in.
    fn number(&mut self, item: Response) -> Vec<u8> {
        self.seq += 1;
        item.with_seq(self.seq).encode()
    }

    fn ping(&self) -> Vec<u8> {
        Value::Map(vec![
            ("v".into(), Value::Int(1)),
            ("id".into(), Value::Text(self.mailbox.id.clone())),
            ("kind".into(), Value::Text("ping".into())),
        ])
        .encode()
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.mailbox.leave();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Codec;

    fn snapshot(n: i64) -> Response {
        Response::ok("live", Value::Int(n))
    }

    fn frames(mailbox: &Arc<Mailbox>) -> Frames {
        Frames::new(Arc::clone(mailbox), Budget::new(1))
    }

    fn decode(bytes: &[u8]) -> Value {
        Codec::new(crate::schema::Limits::new())
            .decode_value(bytes)
            .unwrap()
    }

    fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
        value.map_get(key)
    }

    #[tokio::test]
    async fn seq_has_no_gap_when_a_snapshot_is_replaced() {
        let mailbox = Mailbox::new("live");
        let mut reader = frames(&mailbox);
        assert!(mailbox.push(snapshot(1)));
        let first = decode(&reader.next().await.unwrap());
        assert_eq!(field(&first, "seq"), Some(&Value::Int(1)));
        // Two snapshots arrive while the client reads nothing. The newer one wins.
        assert!(mailbox.push(snapshot(2)));
        assert!(mailbox.push(snapshot(3)));
        let second = decode(&reader.next().await.unwrap());
        assert_eq!(field(&second, "seq"), Some(&Value::Int(2)));
        assert_eq!(field(&second, "data"), Some(&Value::Int(3)));
        // The client caught up, so it gets another chance.
        assert!(mailbox.push(snapshot(4)));
        assert!(mailbox.push(snapshot(5)));
        let third = decode(&reader.next().await.unwrap());
        assert_eq!(field(&third, "seq"), Some(&Value::Int(3)));
        assert_eq!(field(&third, "data"), Some(&Value::Int(5)));
    }

    #[tokio::test]
    async fn a_client_that_stays_behind_is_cut_off() {
        let mailbox = Mailbox::new("live");
        let mut reader = frames(&mailbox);
        assert!(mailbox.push(snapshot(1)));
        assert!(mailbox.push(snapshot(2)));
        assert!(!mailbox.push(snapshot(3)));
        let last = decode(&reader.next().await.unwrap());
        assert_eq!(field(&last, "status"), Some(&Value::Text("error".into())));
        let code = field(&last, "error").and_then(|error| field(error, "code"));
        assert_eq!(code, Some(&Value::Text("unavailable".into())));
        assert!(reader.next().await.is_none());
    }

    #[tokio::test]
    async fn a_ping_never_replaces_a_snapshot() {
        let mailbox = Mailbox::new("live");
        let mut reader = frames(&mailbox);
        mailbox.ping();
        assert!(mailbox.push(snapshot(1)));
        mailbox.ping();
        let item = decode(&reader.next().await.unwrap());
        assert_eq!(field(&item, "data"), Some(&Value::Int(1)));
        mailbox.ping();
        let ping = decode(&reader.next().await.unwrap());
        assert_eq!(field(&ping, "kind"), Some(&Value::Text("ping".into())));
        assert_eq!(field(&ping, "seq"), None);
    }

    #[tokio::test]
    async fn the_last_item_follows_an_unsent_snapshot() {
        let mailbox = Mailbox::new("live");
        let mut reader = frames(&mailbox);
        assert!(mailbox.push(snapshot(1)));
        mailbox.finish(Some(Response::failure(
            "live",
            ErrorCode::Timeout,
            "deadline",
        )));
        let first = decode(&reader.next().await.unwrap());
        assert_eq!(field(&first, "seq"), Some(&Value::Int(1)));
        let last = decode(&reader.next().await.unwrap());
        assert_eq!(field(&last, "seq"), Some(&Value::Int(2)));
        assert_eq!(field(&last, "status"), Some(&Value::Text("error".into())));
        assert!(reader.next().await.is_none());
    }

    #[tokio::test]
    async fn dropping_the_reader_cancels_the_call() {
        let mailbox = Mailbox::new("live");
        let budget = Budget::new(1);
        let reader = Frames::new(Arc::clone(&mailbox), Arc::clone(&budget));
        assert!(!budget.cancelled());
        drop(reader);
        assert!(budget.cancelled());
        assert!(!mailbox.push(snapshot(1)));
        mailbox.gone().await;
    }

    #[test]
    fn live_posts_are_counted_per_caller_and_in_total() {
        let posts = Posts::default();
        let limits = Limits {
            per_caller: 2,
            total: 3,
            ..Limits::default()
        };
        assert_eq!(limits.checked(), limits);
        let spinning = Limits {
            ping: Duration::ZERO,
            ..limits
        };
        assert_eq!(spinning.checked().ping, MIN_PING);
        let first = posts.lease("ada", &limits).unwrap();
        let _second = posts.lease("ada", &limits).unwrap();
        assert!(posts.lease("ada", &limits).is_none());
        let _third = posts.lease("grace", &limits).unwrap();
        assert!(posts.lease("grace", &limits).is_none());
        drop(first);
        assert!(posts.lease("grace", &limits).is_some());
    }
}
