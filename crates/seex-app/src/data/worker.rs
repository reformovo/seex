use std::collections::{HashMap, VecDeque};
use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::task::{Poll, Waker};
use std::thread::{self, JoinHandle};
#[cfg(any(test, all(feature = "test-support", target_os = "macos")))]
use std::time::{Duration, Instant};

#[cfg(any(test, all(feature = "desktop", target_os = "macos")))]
use seex::MetricKey;
use seex::ReaderInterrupt;

use crate::data::query::{
    CurveSnapshot, DetailRequest, InspectorRequest, InspectorSnapshot, OverviewRequest, QueryError,
};
use crate::data::source::{ReadSession, SourceError};
use crate::data::{CatalogSnapshot, DiscoveryRequest};
use crate::domain::DataSourceId;

/// Monotonically increasing identity for one read request.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Generation(pub u64);

/// Independent result streams, ordered by dispatch priority.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ReadKind {
    Catalog,
    Overview,
    Detail,
    Inspector,
}

/// Storage work accepted by the native read worker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReadRequest {
    Discover(DiscoveryRequest),
    Overview(OverviewRequest),
    Detail(DetailRequest),
    Inspector(InspectorRequest),
}

impl ReadRequest {
    pub const fn kind(&self) -> ReadKind {
        match self {
            Self::Discover(_) => ReadKind::Catalog,
            Self::Overview(_) => ReadKind::Overview,
            Self::Detail(_) => ReadKind::Detail,
            Self::Inspector(_) => ReadKind::Inspector,
        }
    }

    fn metric_key(&self) -> Option<&str> {
        match self {
            Self::Discover(_) => None,
            Self::Overview(request) => Some(request.selection.metric_key.as_str()),
            Self::Detail(request) => Some(request.selection.metric_key.as_str()),
            Self::Inspector(request) => Some(request.metric_key.as_str()),
        }
    }
}

/// Immutable result payload returned by the worker.
#[derive(Clone, Debug, PartialEq)]
pub enum ReadSnapshot {
    Catalog(CatalogSnapshot),
    Overview(CurveSnapshot),
    Detail(CurveSnapshot),
    Inspector(InspectorSnapshot),
}

impl ReadSnapshot {
    pub const fn kind(&self) -> ReadKind {
        match self {
            Self::Catalog(_) => ReadKind::Catalog,
            Self::Overview(_) => ReadKind::Overview,
            Self::Detail(_) => ReadKind::Detail,
            Self::Inspector(_) => ReadKind::Inspector,
        }
    }
}

/// Worker execution failures.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error(transparent)]
    Query(Box<QueryError>),
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error("native read session was not initialized")]
    SessionUnavailable,
}

impl From<QueryError> for WorkerError {
    fn from(error: QueryError) -> Self {
        Self::Query(Box::new(error))
    }
}

/// One generation-tagged result or failure.
#[derive(Debug)]
pub struct ReadEvent {
    pub source_id: DataSourceId,
    pub generation: Generation,
    pub kind: ReadKind,
    pub metric_key: Option<String>,
    pub result: Result<ReadSnapshot, WorkerError>,
}

/// Returned when the read worker no longer accepts requests.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("native read worker is closed")]
pub struct WorkerClosed;

#[derive(Default)]
struct ReadEventState {
    queue: VecDeque<ReadEvent>,
    waker: Option<Waker>,
    sender_closed: bool,
    receiver_alive: bool,
}

#[derive(Default)]
struct ReadEventChannel {
    state: Mutex<ReadEventState>,
}

impl ReadEventChannel {
    fn lock(&self) -> MutexGuard<'_, ReadEventState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
}

struct ReadEventSender(Arc<ReadEventChannel>);

impl ReadEventSender {
    #[cfg(any(test, all(feature = "desktop", target_os = "macos")))]
    fn cancel(
        &self,
        source_id: &DataSourceId,
        generation: Generation,
        kind: ReadKind,
        metric_key: &MetricKey,
    ) {
        let mut state = self.0.lock();
        state.queue.retain(|event| {
            event.source_id != *source_id
                || event.kind != kind
                || event.metric_key.as_deref() != Some(metric_key.as_str())
                || event.generation > generation
        });
    }

    fn send(&self, event: ReadEvent) -> bool {
        let waker = {
            let mut state = self.0.lock();
            if !state.receiver_alive {
                return false;
            }
            state.queue.push_back(event);
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
        true
    }
}

impl Drop for ReadEventSender {
    fn drop(&mut self) {
        let waker = {
            let mut state = self.0.lock();
            state.sender_closed = true;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

fn read_event_channel() -> (ReadEventSender, ReadEventReceiver) {
    let channel = Arc::new(ReadEventChannel::default());
    channel.lock().receiver_alive = true;
    (
        ReadEventSender(Arc::clone(&channel)),
        ReadEventReceiver(channel),
    )
}

/// Movable event stream for event-driven viewer integrations.
pub struct ReadEventReceiver(Arc<ReadEventChannel>);

impl ReadEventReceiver {
    pub async fn recv(&self) -> Option<ReadEvent> {
        poll_fn(|cx| {
            let mut state = self.0.lock();
            if let Some(event) = state.queue.pop_front() {
                Poll::Ready(Some(event))
            } else if state.sender_closed {
                Poll::Ready(None)
            } else {
                state.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        })
        .await
    }
}

#[cfg(test)]
pub(crate) fn recv_event_for_test(
    receiver: &ReadEventReceiver,
    timeout: Duration,
) -> Option<ReadEvent> {
    use std::future::Future;
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};

    struct ThreadWake(std::thread::Thread);

    impl Wake for ThreadWake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let deadline = Instant::now() + timeout;
    let mut future = std::pin::pin!(receiver.recv());
    let waker = Waker::from(Arc::new(ThreadWake(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(event) = future.as_mut().poll(&mut cx) {
            return event;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        std::thread::park_timeout(remaining);
    }
}

impl Drop for ReadEventReceiver {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.receiver_alive = false;
        state.waker = None;
    }
}

struct TaggedRequest {
    identity: RequestIdentity,
    request: ReadRequest,
    _ticket: RequestTicket,
}

impl TaggedRequest {
    fn new(
        source_id: DataSourceId,
        generation: Generation,
        token: RequestToken,
        request: ReadRequest,
        ticket: RequestTicket,
    ) -> Self {
        let key = RequestKey {
            source_id,
            kind: request.kind(),
            metric_key: request.metric_key().map(str::to_owned),
        };
        Self {
            identity: RequestIdentity {
                key,
                generation,
                token,
            },
            request,
            _ticket: ticket,
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RequestKey {
    source_id: DataSourceId,
    kind: ReadKind,
    metric_key: Option<String>,
}

#[cfg(any(test, all(feature = "desktop", target_os = "macos")))]
impl RequestKey {
    fn metric(source_id: DataSourceId, kind: ReadKind, metric_key: &MetricKey) -> Self {
        Self {
            source_id,
            kind,
            metric_key: Some(metric_key.as_str().to_owned()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct RequestToken(u64);

#[derive(Clone)]
struct RequestIdentity {
    key: RequestKey,
    generation: Generation,
    token: RequestToken,
}

impl RequestIdentity {
    fn version(&self) -> (Generation, RequestToken) {
        (self.generation, self.token)
    }
}

#[derive(Default)]
struct RequestRegistry {
    next_token: u64,
    latest: HashMap<RequestKey, (Generation, RequestToken)>,
    active: HashMap<RequestKey, ActiveRequest>,
}

struct ActiveRequest {
    generation: Generation,
    token: RequestToken,
    interrupts: Vec<ReaderInterrupt>,
}

impl RequestRegistry {
    fn allocate_token(&mut self) -> RequestToken {
        self.next_token += 1;
        RequestToken(self.next_token)
    }

    fn mark_latest(&mut self, identity: &RequestIdentity) -> Option<Vec<ReaderInterrupt>> {
        let value = identity.version();
        if self
            .latest
            .get(&identity.key)
            .is_some_and(|latest| value <= *latest)
        {
            return None;
        }
        self.latest.insert(identity.key.clone(), value);
        self.active
            .get(&identity.key)
            .filter(|active| (active.generation, active.token) < value)
            .map(|active| active.interrupts.clone())
    }

    fn begin(&mut self, identity: &RequestIdentity, interrupts: Vec<ReaderInterrupt>) -> bool {
        if !self.is_current(identity) {
            return false;
        }
        self.active.insert(
            identity.key.clone(),
            ActiveRequest {
                generation: identity.generation,
                token: identity.token,
                interrupts,
            },
        );
        true
    }

    #[cfg(any(test, all(feature = "desktop", target_os = "macos")))]
    fn cancel(&mut self, identity: &RequestIdentity) -> Vec<ReaderInterrupt> {
        let value = identity.version();
        let Some(latest) = self.latest.get(&identity.key).copied() else {
            return Vec::new();
        };
        if value <= latest {
            return Vec::new();
        }
        // Absence invalidates queued/running tokens without retaining a tombstone.
        self.latest.remove(&identity.key);
        self.active
            .remove(&identity.key)
            .filter(|active| (active.generation, active.token) < value)
            .map_or_else(Vec::new, |active| active.interrupts)
    }

    fn cancel_all(&mut self) -> Vec<ReaderInterrupt> {
        self.latest.clear();
        self.active
            .drain()
            .flat_map(|(_, active)| active.interrupts)
            .collect()
    }

    fn finish(&mut self, identity: &RequestIdentity) {
        let value = identity.version();
        if self
            .active
            .get(&identity.key)
            .is_some_and(|active| (active.generation, active.token) == value)
        {
            self.active.remove(&identity.key);
        }
    }

    fn release(&mut self, identity: &RequestIdentity) {
        if self.is_current(identity) {
            self.latest.remove(&identity.key);
        }
    }

    fn is_current(&self, identity: &RequestIdentity) -> bool {
        self.latest.get(&identity.key) == Some(&identity.version())
    }
}

#[derive(Default)]
struct RequestTicket(Option<Arc<AtomicUsize>>);

impl RequestTicket {
    fn tracked(outstanding: Arc<AtomicUsize>) -> Self {
        outstanding.fetch_add(1, Ordering::Relaxed);
        Self(Some(outstanding))
    }
}

impl Drop for RequestTicket {
    fn drop(&mut self) {
        if let Some(outstanding) = &self.0 {
            outstanding.fetch_sub(1, Ordering::Release);
        }
    }
}

/// Handle for a bounded set of background readers with thread-owned sessions.
pub struct ReadWorker {
    requests: Option<RequestSender>,
    events: Option<ReadEventReceiver>,
    #[cfg(any(test, all(feature = "desktop", target_os = "macos")))]
    event_sender: Arc<ReadEventSender>,
    threads: Vec<JoinHandle<()>>,
    outstanding: Arc<AtomicUsize>,
    registry: Arc<Mutex<RequestRegistry>>,
}

const MAX_WORKERS_PER_SOURCE: usize = 4;

impl ReadWorker {
    #[cfg(all(feature = "test-support", target_os = "macos"))]
    pub(crate) fn shutdown_for_tests(&mut self) {
        let interrupts = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cancel_all();
        for interrupt in interrupts {
            interrupt.interrupt();
        }
        self.requests.take();
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.outstanding.load(Ordering::Acquire) != 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        if self.outstanding.load(Ordering::Acquire) == 0 {
            for thread in self.threads.drain(..) {
                let _ = thread.join();
            }
        }
    }

    /// Starts a worker for one local native source.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the operating system cannot spawn the thread.
    pub fn spawn(root_path: &Path) -> Result<Self, std::io::Error> {
        Self::spawn_with_gate(root_path, Arc::new(ReadConcurrencyGate::new(1)))
    }

    pub(crate) fn spawn_with_gate(
        root_path: &Path,
        gate: Arc<ReadConcurrencyGate>,
    ) -> Result<Self, std::io::Error> {
        let (request_tx, requests) = request_channel();
        let (event_tx, event_rx) = read_event_channel();
        let worker_count = gate.limit.min(MAX_WORKERS_PER_SOURCE);
        let events = Arc::new(event_tx);
        let outstanding = Arc::new(AtomicUsize::new(0));
        let registry = Arc::new(Mutex::new(RequestRegistry::default()));
        let mut threads = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let root_path = root_path.to_owned();
            let requests = Arc::clone(&requests);
            let events = Arc::clone(&events);
            let gate = Arc::clone(&gate);
            let registry = Arc::clone(&registry);
            threads.push(
                thread::Builder::new()
                    .name(format!("seex-native-reader-{index}"))
                    .spawn(move || worker_loop(root_path, requests, events, gate, registry))?,
            );
        }
        Ok(Self {
            requests: Some(request_tx),
            events: Some(event_rx),
            #[cfg(any(test, all(feature = "desktop", target_os = "macos")))]
            event_sender: Arc::clone(&events),
            threads,
            outstanding,
            registry,
        })
    }

    /// Queues storage work without waiting for its execution.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerClosed`] after the worker has stopped.
    pub fn submit(
        &self,
        source_id: DataSourceId,
        generation: Generation,
        request: ReadRequest,
    ) -> Result<(), WorkerClosed> {
        let requests = self.requests.as_ref().ok_or(WorkerClosed)?;
        // Register and enqueue under the same lock as cancellation. Workers
        // only need to consult the registry, not scan the queue for newer work.
        let mut registry = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let tagged = TaggedRequest::new(
            source_id,
            generation,
            registry.allocate_token(),
            request,
            RequestTicket::tracked(Arc::clone(&self.outstanding)),
        );
        let interrupts = registry.mark_latest(&tagged.identity);
        if let Some(interrupts) = interrupts {
            for interrupt in interrupts {
                interrupt.interrupt();
            }
        }
        requests.send(tagged)
    }

    #[cfg(any(test, all(feature = "desktop", target_os = "macos")))]
    pub(crate) fn cancel(
        &self,
        source_id: DataSourceId,
        generation: Generation,
        kind: ReadKind,
        metric_key: &MetricKey,
    ) {
        let mut registry = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let identity = RequestIdentity {
            key: RequestKey::metric(source_id.clone(), kind, metric_key),
            generation,
            token: registry.allocate_token(),
        };
        let interrupts = registry.cancel(&identity);
        self.event_sender
            .cancel(&source_id, generation, kind, metric_key);
        if let Some(sender) = &self.requests {
            sender
                .0
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .pending
                .cancel(&identity);
        }
        for interrupt in interrupts {
            interrupt.interrupt();
        }
    }

    /// Transfers the event stream to an event-driven integration.
    pub fn take_event_receiver(&mut self) -> Option<ReadEventReceiver> {
        self.events.take()
    }
}

pub(crate) struct ReadConcurrencyGate {
    active: Mutex<usize>,
    available: Condvar,
    limit: usize,
}

impl ReadConcurrencyGate {
    pub(crate) fn new(limit: usize) -> Self {
        assert!(limit > 0, "read concurrency limit must be positive");
        Self {
            active: Mutex::new(0),
            available: Condvar::new(),
            limit,
        }
    }

    fn acquire(&self) -> ReadPermit<'_> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while *active == self.limit {
            active = self
                .available
                .wait(active)
                .unwrap_or_else(|error| error.into_inner());
        }
        *active += 1;
        ReadPermit { gate: self }
    }
}

struct ReadPermit<'a> {
    gate: &'a ReadConcurrencyGate,
}

impl Drop for ReadPermit<'_> {
    fn drop(&mut self) {
        let mut active = self
            .gate
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *active -= 1;
        self.gate.available.notify_one();
    }
}

impl Drop for ReadWorker {
    fn drop(&mut self) {
        let interrupts = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cancel_all();
        for interrupt in interrupts {
            interrupt.interrupt();
        }
        self.requests.take();
        // Dropping Viewer state must not block the UI thread on any request
        // that was not superseded before the sender closed.
        if self.outstanding.load(Ordering::Acquire) == 0 {
            for thread in self.threads.drain(..) {
                let _ = thread.join();
            }
        } else {
            self.threads.clear();
        }
    }
}

#[derive(Default)]
struct PendingRequests {
    queued: Vec<TaggedRequest>,
}

impl PendingRequests {
    fn push(&mut self, incoming: TaggedRequest) {
        let previous = self
            .queued
            .iter_mut()
            .find(|queued| queued.identity.key == incoming.identity.key);
        if let Some(previous) = previous {
            if incoming.identity.version() > previous.identity.version() {
                *previous = incoming;
            }
        } else {
            self.queued.push(incoming);
        }
    }

    #[cfg(any(test, all(feature = "desktop", target_os = "macos")))]
    fn cancel(&mut self, identity: &RequestIdentity) {
        self.queued.retain(|pending| {
            pending.identity.key != identity.key || pending.identity.version() >= identity.version()
        });
    }

    fn take_next(&mut self) -> Option<TaggedRequest> {
        // min_by_key preserves arrival order for requests of equal priority.
        let (index, _) = self
            .queued
            .iter()
            .enumerate()
            .min_by_key(|(_, tagged)| tagged.identity.key.kind)?;
        Some(self.queued.remove(index))
    }
}

#[derive(Default)]
struct RequestQueueState {
    pending: PendingRequests,
    closed: bool,
}

#[derive(Default)]
struct RequestQueue {
    state: Mutex<RequestQueueState>,
    available: Condvar,
}

struct RequestSender(Arc<RequestQueue>);

fn request_channel() -> (RequestSender, Arc<RequestQueue>) {
    let queue = Arc::new(RequestQueue::default());
    (RequestSender(Arc::clone(&queue)), queue)
}

impl RequestSender {
    fn send(&self, request: TaggedRequest) -> Result<(), WorkerClosed> {
        let mut state = self
            .0
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.closed {
            return Err(WorkerClosed);
        }
        state.pending.push(request);
        drop(state);
        self.0.available.notify_one();
        Ok(())
    }
}

impl Drop for RequestSender {
    fn drop(&mut self) {
        let mut state = self
            .0
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.closed = true;
        state.pending = PendingRequests::default();
        drop(state);
        self.0.available.notify_all();
    }
}

fn next_request(queue: &RequestQueue) -> Option<TaggedRequest> {
    let mut state = queue
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    loop {
        if let Some(request) = state.pending.take_next() {
            return Some(request);
        }
        if state.closed {
            return None;
        }
        state = queue
            .available
            .wait(state)
            .unwrap_or_else(|error| error.into_inner());
    }
}

fn request_is_current(registry: &Mutex<RequestRegistry>, identity: &RequestIdentity) -> bool {
    registry
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .is_current(identity)
}

fn worker_loop(
    root_path: PathBuf,
    requests: Arc<RequestQueue>,
    events: Arc<ReadEventSender>,
    gate: Arc<ReadConcurrencyGate>,
    registry: Arc<Mutex<RequestRegistry>>,
) {
    let mut session = None;
    while let Some(request) = next_request(&requests) {
        let identity = &request.identity;
        let _permit = gate.acquire();
        if !request_is_current(&registry, identity) {
            continue;
        }
        let Some(event) = execute(&root_path, &mut session, &request, &registry, || {
            !request_is_current(&registry, identity)
        }) else {
            continue;
        };
        let mut registry_guard = registry.lock().unwrap_or_else(|error| error.into_inner());
        if !registry_guard.is_current(identity) {
            continue;
        }
        let delivered = events.send(event);
        registry_guard.release(identity);
        if !delivered {
            return;
        }
    }
}

fn execute(
    root_path: &Path,
    session: &mut Option<ReadSession>,
    tagged: &TaggedRequest,
    registry: &Mutex<RequestRegistry>,
    mut is_superseded: impl FnMut() -> bool,
) -> Option<ReadEvent> {
    let identity = &tagged.identity;
    let result = (|| {
        let mut retried_storage_error = false;
        loop {
            if session.is_none() {
                *session = Some(ReadSession::open_existing(root_path)?);
            }
            let active_session = session.as_ref().ok_or(WorkerError::SessionUnavailable)?;
            if !registry
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .begin(identity, active_session.interrupt_handles())
            {
                return Ok(None);
            }
            let result = execute_read(
                active_session,
                &tagged.request,
                &mut is_superseded,
                &mut |handle| {
                    registry
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .begin(identity, vec![handle])
                },
            );
            registry
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .finish(identity);
            if !retried_storage_error
                && result.as_ref().is_err_and(is_retryable_storage_error)
                && !is_superseded()
            {
                // DuckLake inline-data flushes can invalidate a connection's
                // catalog snapshot. Reopen only this thread's session and retry
                // once instead of restarting the source worker.
                *session = None;
                retried_storage_error = true;
                continue;
            }
            return result;
        }
    })();
    if !request_is_current(registry, identity) {
        return None;
    }
    Some(ReadEvent {
        source_id: identity.key.source_id.clone(),
        generation: identity.generation,
        kind: identity.key.kind,
        metric_key: identity.key.metric_key.clone(),
        result: result.transpose()?,
    })
}

fn execute_read(
    session: &ReadSession,
    request: &ReadRequest,
    is_superseded: &mut impl FnMut() -> bool,
    register: &mut dyn FnMut(ReaderInterrupt) -> bool,
) -> Result<Option<ReadSnapshot>, WorkerError> {
    Ok(match request {
        ReadRequest::Discover(request) => Some(ReadSnapshot::Catalog(session.discover(request)?)),
        ReadRequest::Overview(request) => session
            .query_overview_until(request, is_superseded, register)?
            .map(ReadSnapshot::Overview),
        ReadRequest::Detail(request) => session
            .query_detail_until(request, is_superseded, register)?
            .map(ReadSnapshot::Detail),
        ReadRequest::Inspector(request) => session
            .query_inspector_until(request, is_superseded)?
            .map(ReadSnapshot::Inspector),
    })
}

fn is_retryable_storage_error(error: &WorkerError) -> bool {
    match error {
        WorkerError::Query(error) => {
            matches!(error.as_ref(), QueryError::Sdk(seex::Error::Storage))
        }
        WorkerError::Source(SourceError::Sdk(seex::Error::Storage)) => true,
        WorkerError::Source(_) | WorkerError::SessionUnavailable => false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex, mpsc};
    use std::thread;
    use std::time::Duration;

    use seex::MetricKey;

    use crate::data::query::{CurveAxis, CurveSelection};

    use super::{
        DataSourceId, DiscoveryRequest, Generation, OverviewRequest, PendingRequests,
        ReadConcurrencyGate, ReadEvent, ReadKind, ReadRequest, ReadWorker, RequestIdentity,
        RequestKey, RequestRegistry, RequestTicket, RequestToken, TaggedRequest, WorkerError,
        execute, next_request, read_event_channel, request_channel,
    };

    fn overview_request(metric: &str) -> ReadRequest {
        ReadRequest::Overview(OverviewRequest {
            selection: CurveSelection {
                source_id: DataSourceId::new("source").expect("test alias should be valid"),
                runs: Vec::new(),
                metric_key: MetricKey::from_string(metric),
                axis: CurveAxis::Step,
            },
        })
    }

    fn tagged(generation: u64, request: ReadRequest) -> TaggedRequest {
        TaggedRequest::new(
            DataSourceId::new("source").unwrap(),
            Generation(generation),
            RequestToken(generation),
            request,
            RequestTicket::default(),
        )
    }

    #[test]
    fn dropping_worker_does_not_wait_for_running_thread() {
        let (request_tx, _request_rx) = request_channel();
        let (event_tx, event_rx) = read_event_channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        let thread = thread::spawn(move || {
            let _ = release_rx.recv();
            let _ = finished_tx.send(());
        });
        let worker = ReadWorker {
            requests: Some(request_tx),
            events: Some(event_rx),
            #[cfg(any(test, all(feature = "desktop", target_os = "macos")))]
            event_sender: Arc::new(event_tx),
            threads: vec![thread],
            outstanding: Arc::new(AtomicUsize::new(1)),
            registry: Arc::new(Mutex::new(RequestRegistry::default())),
        };
        let (dropped_tx, dropped_rx) = mpsc::channel();
        let dropper = thread::spawn(move || {
            drop(worker);
            let _ = dropped_tx.send(());
        });

        let dropped = dropped_rx.recv_timeout(Duration::from_secs(1));
        release_tx.send(()).expect("test worker should still exist");
        finished_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("test worker should finish after release");
        dropper.join().expect("dropper should not panic");

        assert!(dropped.is_ok(), "worker drop waited for its running thread");
    }

    #[test]
    fn pending_requests_keep_the_latest_generation_per_kind() {
        let mut pending = PendingRequests::default();
        let ReadRequest::Overview(overview) = overview_request("loss") else {
            unreachable!()
        };
        let inspector = ReadRequest::Inspector(super::InspectorRequest {
            source_id: overview.selection.source_id.clone(),
            runs: Vec::new(),
            metric_key: overview.selection.metric_key.clone(),
        });
        let detail = ReadRequest::Detail(super::DetailRequest {
            selection: overview.selection.clone(),
            viewport: seex::AlignmentViewport::new(0, 10).unwrap(),
        });
        for (generation, request) in [
            (1, inspector),
            (2, detail),
            (3, ReadRequest::Overview(overview)),
            (4, ReadRequest::Discover(DiscoveryRequest::default())),
            (5, ReadRequest::Discover(DiscoveryRequest::default())),
        ] {
            pending.push(tagged(generation, request));
        }
        let order = std::iter::from_fn(|| pending.take_next())
            .map(|request| request.identity.generation.0)
            .collect::<Vec<_>>();
        assert_eq!(order, [5, 3, 2, 1]);
    }

    #[test]
    fn an_older_token_cannot_displace_a_newer_queued_request() {
        let mut pending = PendingRequests::default();
        for token in [2, 1] {
            let mut item = tagged(1, overview_request("loss"));
            item.identity.token = RequestToken(token);
            pending.push(item);
        }
        assert_eq!(pending.take_next().unwrap().identity.token, RequestToken(2));
        assert!(pending.take_next().is_none());
    }

    #[test]
    fn scrolling_keeps_only_retained_pending_requests() {
        const METRICS: usize = 60;
        const WINDOW: usize = 6; // Four visible rows plus two Overview prefetch rows.
        let outstanding = Arc::new(AtomicUsize::new(0));
        let mut pending = PendingRequests::default();
        let mut registry = RequestRegistry::default();
        let mut retained = Vec::<RequestIdentity>::new();
        let mut generation = 0;
        let mut peak_pending = 0;
        // Visit every identity, jump to tail, reverse, and return to the head.
        let starts = (0..METRICS)
            .step_by(WINDOW)
            .chain([METRICS - WINDOW, METRICS / 2, 0]);
        for start in starts {
            for identity in retained.drain(..) {
                let cancellation = RequestIdentity {
                    key: identity.key,
                    generation: identity.generation,
                    token: RequestToken(identity.token.0 + 1),
                };
                assert!(registry.cancel(&cancellation).is_empty());
                pending.cancel(&cancellation);
            }
            for metric in start..(start + WINDOW).min(METRICS) {
                generation += 1;
                let request = TaggedRequest::new(
                    DataSourceId::new("source").unwrap(),
                    Generation(generation),
                    RequestToken(generation * 2),
                    overview_request(&format!("metric-{metric}")),
                    RequestTicket::tracked(Arc::clone(&outstanding)),
                );
                registry.mark_latest(&request.identity);
                retained.push(request.identity.clone());
                pending.push(request);
            }
            peak_pending = peak_pending.max(pending.queued.len());
            assert!(retained.len() <= WINDOW);
            assert!(registry.active.is_empty()); // Controlled reader is paused.
        }
        assert_eq!(peak_pending, WINDOW);
        assert_eq!(outstanding.load(Ordering::Acquire), WINDOW);
        assert_eq!(registry.latest.len(), WINDOW);
        let mut executed = 0;
        let mut cancelled = 0;
        while let Some(request) = pending.take_next() {
            let identity = request.identity;
            if registry.is_current(&identity) {
                assert!(registry.begin(&identity, Vec::new()));
                assert_eq!(registry.active.len(), 1);
                registry.finish(&identity);
                registry.release(&identity);
                executed += 1;
            } else {
                cancelled += 1;
            }
        }
        assert_eq!((executed, cancelled), (WINDOW, 0));
        assert_eq!(outstanding.load(Ordering::Acquire), 0);
        assert!(registry.active.is_empty());
        // Cancellation tombstones and completed identities are released on drain.
        assert!(registry.latest.is_empty());
    }

    #[test]
    fn cancelled_events_are_discarded_while_consumer_is_paused() {
        let (sender, receiver) = read_event_channel();
        for generation in 0..64 {
            assert!(sender.send(super::ReadEvent {
                source_id: DataSourceId::new("source").unwrap(),
                generation: Generation(generation),
                kind: ReadKind::Overview,
                metric_key: Some(format!("metric-{generation}")),
                result: Err(super::WorkerError::SessionUnavailable),
            }));
        }
        let state = receiver.0.lock();
        assert_eq!(state.queue.len(), 64);
        drop(state);
        for generation in 0..64 {
            sender.cancel(
                &DataSourceId::new("source").unwrap(),
                Generation(generation),
                ReadKind::Overview,
                &MetricKey::from_string(format!("metric-{generation}")),
            );
        }
        let state = receiver.0.lock();
        assert!(state.queue.is_empty());
    }

    #[test]
    fn pending_curve_requests_coalesce_per_metric_panel() {
        let mut pending = PendingRequests::default();
        for (generation, metric) in [(1, "loss"), (2, "accuracy"), (3, "loss")] {
            pending.push(tagged(generation, overview_request(metric)));
        }

        assert_eq!(
            [pending.take_next(), pending.take_next()].map(|request| {
                request
                    .expect("both metric panels should retain pending work")
                    .identity
                    .generation
            }),
            [Generation(3), Generation(2)]
        );
        assert!(pending.take_next().is_none());
    }

    #[test]
    fn request_queue_serves_distinct_metrics_to_parallel_consumers() {
        let (request_tx, queue) = request_channel();
        for (generation, metric) in [(1, "loss"), (2, "accuracy")] {
            request_tx
                .send(tagged(generation, overview_request(metric)))
                .expect("test request queue should remain open");
        }
        assert_eq!(queue.state.lock().unwrap().pending.queued.len(), 2);
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let consumers = (0..2)
            .map(|_| {
                let queue = Arc::clone(&queue);
                let release = Arc::clone(&release);
                let acquired_tx = acquired_tx.clone();
                thread::spawn(move || {
                    let request = next_request(&queue).expect("queued metric should be available");
                    acquired_tx
                        .send(request.identity.generation)
                        .expect("test receiver should remain open");
                    let (released, available) = &*release;
                    let released = released.lock().unwrap_or_else(|error| error.into_inner());
                    drop(
                        available
                            .wait_while(released, |released| !*released)
                            .unwrap_or_else(|error| error.into_inner()),
                    );
                })
            })
            .collect::<Vec<_>>();
        drop(acquired_tx);
        let mut acquired = (0..2)
            .map(|_| acquired_rx.recv_timeout(Duration::from_secs(1)))
            .collect::<Vec<_>>();
        let (released, available) = &*release;
        *released.lock().unwrap_or_else(|error| error.into_inner()) = true;
        available.notify_all();
        for consumer in consumers {
            consumer.join().expect("request consumer should not panic");
        }
        acquired.sort_unstable_by_key(|result| result.as_ref().copied().ok());
        assert_eq!(acquired, [Ok(Generation(1)), Ok(Generation(2))]);
    }

    #[test]
    fn queued_newer_generation_supersedes_before_execution() {
        let root = tempfile::tempdir().unwrap();
        let gate = Arc::new(ReadConcurrencyGate::new(1));
        let pause = gate.acquire();
        let worker = ReadWorker::spawn_with_gate(root.path(), Arc::clone(&gate)).unwrap();
        let source = DataSourceId::new("source").unwrap();
        let metric = MetricKey::from_string("loss");
        let key = RequestKey::metric(source.clone(), ReadKind::Overview, &metric);
        worker
            .submit(source.clone(), Generation(1), overview_request("loss"))
            .unwrap();
        let (_, token) = worker.registry.lock().unwrap().latest[&key];
        let old = RequestIdentity {
            key,
            generation: Generation(1),
            token,
        };
        worker
            .submit(source.clone(), Generation(2), overview_request("loss"))
            .unwrap();
        assert!(!super::request_is_current(&worker.registry, &old));
        worker.cancel(source, Generation(1), ReadKind::Overview, &metric);
        drop(pause);
        let event =
            super::recv_event_for_test(worker.events.as_ref().unwrap(), Duration::from_secs(10))
                .expect("newer request should complete");
        assert_eq!(event.generation, Generation(2));
        assert!(event.result.is_err()); // No native store in the test directory.
    }

    #[test]
    fn cancellation_invalidates_queued_and_active_request_identity() {
        let identity = tagged(1, overview_request("loss")).identity;
        let cancellation = RequestIdentity {
            key: identity.key.clone(),
            generation: identity.generation,
            token: RequestToken(2),
        };
        let mut registry = RequestRegistry::default();
        let _ = registry.mark_latest(&identity);
        assert!(registry.begin(&identity, Vec::new()));

        assert!(registry.cancel(&cancellation).is_empty());
        assert!(!registry.is_current(&identity));
        assert!(registry.active.is_empty());
        assert!(registry.latest.is_empty());
    }

    #[test]
    fn scroll_cancel_drain_keeps_worker_queues_bounded() {
        let root = tempfile::tempdir().unwrap();
        let gate = Arc::new(ReadConcurrencyGate::new(1));
        let pause = gate.acquire();
        let worker = ReadWorker::spawn_with_gate(root.path(), Arc::clone(&gate)).unwrap();
        let source = DataSourceId::new("source").unwrap();
        for metric in 0..64 {
            let name = format!("metric-{metric}");
            let generation = Generation(metric as u64 + 1);
            worker
                .submit(source.clone(), generation, overview_request(&name))
                .unwrap();
            worker.event_sender.send(ReadEvent {
                source_id: source.clone(),
                generation,
                kind: ReadKind::Overview,
                metric_key: Some(name.clone()),
                result: Err(WorkerError::SessionUnavailable),
            });
            worker.cancel(
                source.clone(),
                generation,
                ReadKind::Overview,
                &MetricKey::from_string(name),
            );
            let request_depth = worker.outstanding.load(Ordering::Acquire);
            let event_depth = worker.event_sender.0.lock().queue.len();
            assert!(request_depth <= 1, "request depth grew to {request_depth}");
            assert_eq!(
                event_depth, 0,
                "cancelled event remained at iteration {metric}"
            );
        }
        drop(pause);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while worker.outstanding.load(Ordering::Acquire) != 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "cancelled work did not drain"
            );
            thread::sleep(Duration::from_millis(1));
        }
        assert!(worker.event_sender.0.lock().queue.is_empty());
        assert!(worker.registry.lock().unwrap().latest.is_empty());
    }

    #[test]
    fn cancelled_worker_transport_drains_without_opening_storage() {
        let root = tempfile::tempdir().unwrap(); // No native store: no SQL should execute.
        let gate = Arc::new(ReadConcurrencyGate::new(1));
        let pause = gate.acquire();
        let worker = ReadWorker::spawn_with_gate(root.path(), Arc::clone(&gate)).unwrap();
        let source = DataSourceId::new("source").unwrap();
        for metric in 0..64 {
            let name = format!("metric-{metric}");
            worker
                .submit(source.clone(), Generation(metric), overview_request(&name))
                .unwrap();
            worker.cancel(
                source.clone(),
                Generation(metric),
                ReadKind::Overview,
                &MetricKey::from_string(name),
            );
            assert!(worker.registry.lock().unwrap().latest.is_empty());
            assert!(worker.outstanding.load(Ordering::Acquire) <= 1);
        }
        // At most one request has left the cancellable queue and is gate-blocked.
        assert!(worker.outstanding.load(Ordering::Acquire) <= 1);
        drop(pause);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while worker.outstanding.load(Ordering::Acquire) != 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "cancelled transport did not drain"
            );
            thread::sleep(Duration::from_millis(1));
        }
        assert!(worker.events.as_ref().unwrap().0.lock().queue.is_empty());
        assert!(worker.registry.lock().unwrap().active.is_empty());
    }

    #[test]
    fn worker_publishes_failure_before_releasing_identity() {
        let root = tempfile::tempdir().unwrap();
        let worker = ReadWorker::spawn(root.path()).unwrap();
        worker
            .submit(
                DataSourceId::new("source").unwrap(),
                Generation(1),
                overview_request("loss"),
            )
            .unwrap();
        let event =
            super::recv_event_for_test(worker.events.as_ref().unwrap(), Duration::from_secs(10))
                .expect("worker should publish a failure");
        assert_eq!(event.generation, Generation(1));
        assert!(event.result.is_err()); // Empty directory, no native store.
        assert!(worker.registry.lock().unwrap().latest.is_empty());
    }

    #[test]
    fn completed_request_releases_registry_identity() {
        let identity = RequestIdentity {
            key: RequestKey {
                source_id: DataSourceId::new("source").unwrap(),
                kind: ReadKind::Overview,
                metric_key: Some("loss".to_owned()),
            },
            generation: Generation(1),
            token: RequestToken(1),
        };
        let mut registry = RequestRegistry::default();
        registry.mark_latest(&identity);
        assert!(registry.begin(&identity, Vec::new()));
        registry.finish(&identity);
        // Retry teardown must not invalidate the identity before publication.
        assert!(registry.is_current(&identity));
        let newer = RequestIdentity {
            key: identity.key.clone(),
            generation: Generation(2),
            token: RequestToken(2),
        };
        registry.mark_latest(&newer);
        registry.release(&identity);
        registry.cancel(&identity); // Delayed cancellation must preserve newer work.
        assert!(registry.is_current(&newer));
        registry.release(&newer);
        assert!(registry.latest.is_empty());
        assert!(registry.active.is_empty());
    }

    #[test]
    fn cancel_executing_sql_releases_worker_slot_for_queued_curve() {
        let root = tempfile::tempdir().unwrap();
        let client = seex::Client::builder(root.path()).open().unwrap();
        let run = client
            .start_run(seex::RunOptions::new("project").id("worker-sql-probe"))
            .unwrap();
        run.log_with(
            [("loss", 1.), ("next", 2.)],
            seex::LogOptions::new().step(0),
        )
        .unwrap();
        run.finish().unwrap();
        client.shutdown().unwrap();
        let source = DataSourceId::new("source").unwrap();
        let request = |metric| {
            let mut request = overview_request(metric);
            if let ReadRequest::Overview(curve) = &mut request {
                curve.selection.runs.push(crate::domain::RunRef::new(
                    source.clone(),
                    seex::ProjectId::from_string("project"),
                    run.run_id().clone(),
                ));
            }
            request
        };
        let mut probe = seex::Reader::arm_executing_query_probe(
            run.run_id().clone(),
            MetricKey::from_string("loss"),
        );
        let gate = Arc::new(ReadConcurrencyGate::new(1));
        let mut worker = ReadWorker::spawn_with_gate(root.path(), gate.clone()).unwrap();
        worker
            .submit(source.clone(), Generation(1), request("loss"))
            .unwrap();
        probe.wait_until_running(Duration::from_secs(10)).unwrap();
        worker
            .submit(source.clone(), Generation(2), request("next"))
            .unwrap();
        assert_eq!(worker.outstanding.load(Ordering::Acquire), 2);
        assert_eq!(*gate.active.lock().unwrap(), 1);
        worker.cancel(
            source.clone(),
            Generation(1),
            ReadKind::Overview,
            &MetricKey::from_string("loss"),
        );
        // This must be the worker interrupt, not the guard's failure-cleanup path.
        assert!(probe.wait_interrupted(Duration::from_secs(10)).unwrap());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let idle = worker.outstanding.load(Ordering::Acquire) == 0
                && *gate.active.lock().unwrap() == 0;
            if idle && worker.event_sender.0.lock().queue.len() == 1 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "queued curve did not complete"
            );
            thread::sleep(Duration::from_millis(1));
        }
        let event = worker.event_sender.0.lock().queue.pop_front().unwrap();
        assert_eq!(event.generation, Generation(2));
        assert_eq!(event.metric_key.as_deref(), Some("next"));
        let super::ReadSnapshot::Overview(snapshot) = event.result.unwrap() else {
            panic!("expected curve");
        };
        assert_eq!(snapshot.series[0].returned_point_count, 1);
        assert!(
            snapshot.series[0]
                .chart_series
                .as_ref()
                .is_some_and(|s| !s.points().is_empty())
        );
        assert!(worker.registry.lock().unwrap().active.is_empty());
        assert!(worker.registry.lock().unwrap().latest.is_empty());
        assert!(worker.event_sender.0.lock().queue.is_empty());
        worker.requests.take();
        for reader in worker.threads.drain(..) {
            reader.join().unwrap();
        }
        drop(probe);
    }

    #[test]
    fn cancel_registered_read_suppresses_completion_and_preserves_return_request() {
        let root = tempfile::tempdir().unwrap();
        let client = seex::Client::builder(root.path()).open().unwrap();
        let run = client
            .start_run(seex::RunOptions::new("project").id("run"))
            .unwrap();
        run.log_with([("loss", 1.)], seex::LogOptions::new().step(0))
            .unwrap();
        run.finish().unwrap();
        client.shutdown().unwrap();
        let source = DataSourceId::new("source").unwrap();
        let mut request = overview_request("loss");
        if let ReadRequest::Overview(request) = &mut request {
            request.selection.runs.push(crate::domain::RunRef::new(
                source.clone(),
                seex::ProjectId::from_string("project"),
                run.run_id().clone(),
            ));
        }
        let outstanding = Arc::new(AtomicUsize::new(0));
        let first = TaggedRequest::new(
            source.clone(),
            Generation(1),
            RequestToken(1),
            request.clone(),
            RequestTicket::tracked(Arc::clone(&outstanding)),
        );
        let cancel = RequestIdentity {
            key: first.identity.key.clone(),
            generation: first.identity.generation,
            token: RequestToken(2),
        };
        let returned = TaggedRequest::new(
            source,
            Generation(2),
            RequestToken(3),
            request,
            RequestTicket::default(),
        );
        let current = &returned.identity;
        let registry = Mutex::new(RequestRegistry::default());
        registry.lock().unwrap().mark_latest(&first.identity);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        thread::scope(|scope| {
            let registry = &registry;
            let root_path = root.path();
            let reader = scope.spawn(move || {
                let mut paused = false;
                execute(root_path, &mut None, &first, registry, || {
                    if !paused {
                        paused = true;
                        entered_tx.send(()).unwrap();
                        release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                    }
                    !super::request_is_current(registry, &first.identity)
                })
            });
            entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(registry.lock().unwrap().active.len(), 1);
            for interrupt in registry.lock().unwrap().cancel(&cancel) {
                interrupt.interrupt();
            }
            registry.lock().unwrap().mark_latest(current);
            release_tx.send(()).unwrap();
            assert!(reader.join().unwrap().is_none());
        });
        assert_eq!(outstanding.load(Ordering::Acquire), 0);
        assert!(registry.lock().unwrap().active.is_empty());
        assert!(registry.lock().unwrap().is_current(current));
        let event = execute(root.path(), &mut None, &returned, &registry, || false).unwrap();
        assert_eq!(event.generation, Generation(2));
        let super::ReadSnapshot::Overview(snapshot) = event.result.unwrap() else {
            panic!("expected Overview");
        };
        assert_eq!(snapshot.series.len(), 1);
        registry.lock().unwrap().release(current);
        assert!(registry.lock().unwrap().latest.is_empty());
    }

    #[test]
    fn superseded_storage_error_emits_no_event() {
        let root = tempfile::tempdir().expect("test directory should initialize");
        let outstanding = Arc::new(AtomicUsize::new(0));
        let request = TaggedRequest::new(
            DataSourceId::new("source").unwrap(),
            Generation(1),
            RequestToken(1),
            ReadRequest::Discover(DiscoveryRequest::default()),
            RequestTicket::tracked(Arc::clone(&outstanding)),
        );
        let newer = RequestIdentity {
            key: request.identity.key.clone(),
            generation: Generation(2),
            token: RequestToken(2),
        };
        let registry = Mutex::new(RequestRegistry::default());
        {
            let mut registry = registry.lock().expect("test registry should lock");
            let _ = registry.mark_latest(&request.identity);
            let _ = registry.mark_latest(&newer);
        }

        let event = execute(root.path(), &mut None, &request, &registry, || true);

        assert!(event.is_none());
        drop(request);
        assert_eq!(outstanding.load(Ordering::Acquire), 0);
        assert!(
            registry
                .lock()
                .expect("test registry should lock")
                .active
                .is_empty()
        );
    }

    #[test]
    fn request_ticket_releases_outstanding_work() {
        let outstanding = Arc::new(AtomicUsize::new(0));
        let ticket = RequestTicket::tracked(Arc::clone(&outstanding));
        assert_eq!(outstanding.load(Ordering::Acquire), 1);

        drop(ticket);

        assert_eq!(outstanding.load(Ordering::Acquire), 0);
    }

    #[test]
    fn request_tokens_isolate_keys_and_old_completion() {
        let identity = |metric: &str, generation, token| RequestIdentity {
            key: RequestKey {
                source_id: DataSourceId::new("source").expect("test alias should be valid"),
                kind: ReadKind::Detail,
                metric_key: Some(metric.to_owned()),
            },
            generation: Generation(generation),
            token: RequestToken(token),
        };
        let old = identity("loss", 1, 1);
        let current = identity("loss", 2, 2);
        let unrelated = identity("accuracy", 1, 3);
        let mut registry = RequestRegistry::default();

        assert!(registry.mark_latest(&old).is_none());
        assert!(registry.begin(&old, Vec::new()));
        assert!(registry.mark_latest(&current).is_some());
        assert!(registry.mark_latest(&unrelated).is_none());
        assert!(!registry.is_current(&old));
        assert!(registry.is_current(&current));
        assert!(registry.is_current(&unrelated));
        assert!(registry.begin(&current, Vec::new()));
        registry.finish(&old);
        let active = registry
            .active
            .get(&current.key)
            .expect("new token must remain active");
        assert_eq!(
            (active.generation, active.token),
            (Generation(2), RequestToken(2))
        );
    }

    #[test]
    fn event_receiver_can_only_be_taken_once() {
        let (request_tx, _request_rx) = request_channel();
        let (event_tx, event_rx) = read_event_channel();
        let mut worker = ReadWorker {
            requests: Some(request_tx),
            events: Some(event_rx),
            #[cfg(any(test, all(feature = "desktop", target_os = "macos")))]
            event_sender: Arc::new(event_tx),
            threads: Vec::new(),
            outstanding: Arc::new(AtomicUsize::new(0)),
            registry: Arc::new(Mutex::new(RequestRegistry::default())),
        };

        assert!(worker.take_event_receiver().is_some());
        assert!(worker.take_event_receiver().is_none());
    }

    #[test]
    fn concurrency_gate_blocks_reads_beyond_its_limit() {
        let gate = Arc::new(ReadConcurrencyGate::new(1));
        let first = gate.acquire();
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let waiting_gate = Arc::clone(&gate);
        let waiting = thread::spawn(move || {
            let _permit = waiting_gate.acquire();
            acquired_tx
                .send(())
                .expect("test receiver should remain open");
        });

        assert_eq!(
            acquired_rx.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        drop(first);
        acquired_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("waiting read should acquire the released permit");
        waiting.join().expect("waiting thread should not panic");
    }
}
