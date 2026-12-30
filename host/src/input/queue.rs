//! Bounded input queue, token bucket, session counters, and line ingestion.

use crate::input::protocol::{validate_input, InputGrant, InputMessage, ValidatedInput};
use crate::input::router::RouterCounters;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const INPUT_QUEUE_CAPACITY: usize = 256;
pub const INPUT_RATE_SUSTAINED: f64 = 4000.0;
pub const INPUT_RATE_BURST: f64 = 4000.0;

#[derive(Debug, Clone)]
pub struct TokenBucket {
    tokens: f64,
    capacity: f64,
    rate_per_s: f64,
    last_refill: Instant,
}

impl TokenBucket {
    pub fn new(rate_per_s: f64, capacity: f64, now: Instant) -> Self {
        Self {
            tokens: capacity,
            capacity,
            rate_per_s,
            last_refill: now,
        }
    }

    pub fn try_acquire(&mut self, now: Instant) -> bool {
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.rate_per_s).min(self.capacity);
        self.last_refill = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone)]
pub struct QueuedInput {
    pub input: ValidatedInput,
    pub received_at: Instant,
}

struct QueueState {
    queue: VecDeque<QueuedInput>,
}

pub struct InputQueue {
    state: Mutex<QueueState>,
    cv: Condvar,
    capacity: usize,
}

impl InputQueue {
    pub fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(QueueState {
                queue: VecDeque::with_capacity(capacity),
            }),
            cv: Condvar::new(),
            capacity: capacity.max(1),
        })
    }

    /// Push an event, coalescing pending moves/hovers per (tool, contact) and
    /// evicting oldest non-terminal moves when full. Returns the number of
    /// events dropped (including a dropped incoming terminal when full).
    pub fn push(&self, event: QueuedInput) -> u64 {
        let mut state = self.state.lock().unwrap();
        let queue = &mut state.queue;
        let incoming_move = event.input.phase.is_move_or_hover();
        if incoming_move {
            // Only coalesce with the newest pending event for the same
            // (tool, contact) when it is itself a move/hover; never reorder
            // across a terminal down/up/cancel boundary.
            if let Some(index) = queue.iter().rposition(|existing| {
                existing.input.tool == event.input.tool
                    && existing.input.contact == event.input.contact
            }) {
                if queue[index].input.phase.is_move_or_hover() {
                    queue[index] = event;
                    self.cv.notify_one();
                    return 1;
                }
            }
        }
        let mut dropped = 0u64;
        if queue.len() >= self.capacity {
            if let Some(index) = queue
                .iter()
                .position(|existing| existing.input.phase.is_move_or_hover())
            {
                queue.remove(index);
                dropped += 1;
            } else {
                // Queue is completely full of terminal events: drop incoming.
                return 1;
            }
        }
        queue.push_back(event);
        self.cv.notify_one();
        dropped
    }

    pub fn pop_wait(&self, stop: &AtomicBool, timeout: Duration) -> Option<QueuedInput> {
        let mut state = self.state.lock().unwrap();
        loop {
            if stop.load(Ordering::SeqCst) {
                return None;
            }
            if let Some(event) = state.queue.pop_front() {
                return Some(event);
            }
            let (guard, result) = self.cv.wait_timeout(state, timeout).unwrap();
            state = guard;
            if result.timed_out() && state.queue.is_empty() {
                return None;
            }
        }
    }

    /// Wake a waiting consumer (used when requesting stop).
    pub fn notify_all(&self) {
        self.cv.notify_all();
    }

    pub fn drain_and_count(&self) -> u64 {
        let mut state = self.state.lock().unwrap();
        let count = state.queue.len() as u64;
        state.queue.clear();
        count
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InputCounters {
    pub events: u64,
    pub accepted: u64,
    pub rejected: u64,
    pub dropped: u64,
    pub suppressed_touch: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct LatencyAccum {
    samples: u64,
    total_ms: f64,
    max_ms: f64,
}

impl LatencyAccum {
    fn record(&mut self, ms: f64) {
        if !ms.is_finite() || ms < 0.0 {
            return;
        }
        self.samples += 1;
        self.total_ms += ms;
        if ms > self.max_ms {
            self.max_ms = ms;
        }
    }

    fn avg_ms(&self) -> f64 {
        if self.samples == 0 {
            0.0
        } else {
            self.total_ms / self.samples as f64
        }
    }

    fn max_ms(&self) -> f64 {
        self.max_ms
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct StatsBucket {
    counters: InputCounters,
    latency: LatencyAccum,
}

struct StatsInner {
    session: StatsBucket,
    interval: StatsBucket,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct InputSnapshot {
    pub counters: InputCounters,
    pub latency_avg_ms: f64,
    pub latency_max_ms: f64,
    pub latency_samples: u64,
}

pub struct InputSessionStats {
    inner: Mutex<StatsInner>,
}

impl InputSessionStats {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(StatsInner {
                session: StatsBucket::default(),
                interval: StatsBucket::default(),
            }),
        })
    }

    fn update(&self, f: impl Fn(&mut StatsBucket)) {
        let mut inner = self.inner.lock().unwrap();
        f(&mut inner.session);
        f(&mut inner.interval);
    }

    pub fn record_event(&self) {
        self.update(|bucket| bucket.counters.events += 1);
    }

    pub fn record_accepted(&self, count: u64) {
        if count > 0 {
            self.update(|bucket| bucket.counters.accepted += count);
        }
    }

    pub fn record_rejected(&self, count: u64) {
        if count > 0 {
            self.update(|bucket| bucket.counters.rejected += count);
        }
    }

    pub fn record_dropped(&self, count: u64) {
        if count > 0 {
            self.update(|bucket| bucket.counters.dropped += count);
        }
    }

    pub fn record_router_delta(&self, before: RouterCounters, after: RouterCounters) {
        let accepted = after.accepted.saturating_sub(before.accepted);
        let rejected = after.rejected.saturating_sub(before.rejected);
        let suppressed = after
            .suppressed_touch
            .saturating_sub(before.suppressed_touch);
        self.update(|bucket| {
            bucket.counters.accepted += accepted;
            bucket.counters.rejected += rejected;
            bucket.counters.suppressed_touch += suppressed;
        });
    }

    pub fn record_latency(&self, ms: f64) {
        self.update(|bucket| bucket.latency.record(ms));
    }

    fn snapshot(bucket: &StatsBucket) -> InputSnapshot {
        InputSnapshot {
            counters: bucket.counters,
            latency_avg_ms: bucket.latency.avg_ms(),
            latency_max_ms: bucket.latency.max_ms(),
            latency_samples: bucket.latency.samples,
        }
    }

    pub fn snapshot_session(&self) -> InputSnapshot {
        let inner = self.inner.lock().unwrap();
        Self::snapshot(&inner.session)
    }

    pub fn snapshot_interval(&self) -> InputSnapshot {
        let mut inner = self.inner.lock().unwrap();
        let snapshot = Self::snapshot(&inner.interval);
        inner.interval = StatsBucket::default();
        snapshot
    }
}

pub struct RejectLogger {
    last: Mutex<Option<Instant>>,
}

impl RejectLogger {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            last: Mutex::new(None),
        })
    }

    pub fn log_reason(&self, reason: impl AsRef<str>) {
        let now = Instant::now();
        let mut last = self.last.lock().unwrap();
        let allowed = match *last {
            None => true,
            Some(previous) => now.saturating_duration_since(previous) >= Duration::from_secs(5),
        };
        if allowed {
            *last = Some(now);
            eprintln!("input: rejected reason={}", reason.as_ref());
        }
    }
}

pub enum ParsedInputLine {
    NotInput,
    Input(Result<InputMessage, String>),
    MalformedJson(String),
}

fn compact_looks_like_input(line: &str) -> bool {
    let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    compact.starts_with("{\"type\":\"input\"")
}

/// Parse once and classify a client line as an input message (or not).
pub fn parse_input_line(line: &str) -> ParsedInputLine {
    let trimmed = line.trim();
    match serde_json::from_str::<Value>(trimmed) {
        Ok(value) => {
            if value.get("type").and_then(Value::as_str) != Some("input") {
                return ParsedInputLine::NotInput;
            }
            match serde_json::from_value::<InputMessage>(value) {
                Ok(message) => ParsedInputLine::Input(Ok(message)),
                Err(error) => ParsedInputLine::Input(Err(error.to_string())),
            }
        }
        Err(error) => {
            if compact_looks_like_input(trimmed) {
                ParsedInputLine::MalformedJson(format!("invalid JSON: {error}"))
            } else {
                ParsedInputLine::NotInput
            }
        }
    }
}

pub fn raw_is_input_line(line: &str) -> bool {
    !matches!(parse_input_line(line), ParsedInputLine::NotInput)
}

pub struct InputPipeline {
    pub grant: InputGrant,
    pub stats: Arc<InputSessionStats>,
    pub queue: Arc<InputQueue>,
    pub logger: Arc<RejectLogger>,
    bucket: Mutex<TokenBucket>,
    epoch: Instant,
}

impl InputPipeline {
    pub fn new(grant: InputGrant, now: Instant) -> Arc<Self> {
        Arc::new(Self {
            grant,
            stats: InputSessionStats::new(),
            queue: InputQueue::new(INPUT_QUEUE_CAPACITY),
            logger: RejectLogger::new(),
            bucket: Mutex::new(TokenBucket::new(
                INPUT_RATE_SUSTAINED,
                INPUT_RATE_BURST,
                now,
            )),
            epoch: now,
        })
    }

    pub fn epoch(&self) -> Instant {
        self.epoch
    }

    pub fn ingest_line(&self, line: &str, now: Instant) -> bool {
        match parse_input_line(line) {
            ParsedInputLine::NotInput => false,
            parsed => {
                self.ingest_parsed(parsed, now);
                true
            }
        }
    }

    pub fn ingest_parsed(&self, parsed: ParsedInputLine, now: Instant) {
        if matches!(parsed, ParsedInputLine::NotInput) {
            return;
        }
        self.stats.record_event();
        let message = match parsed {
            ParsedInputLine::Input(Ok(message)) => message,
            ParsedInputLine::Input(Err(error)) => {
                self.stats.record_rejected(1);
                self.logger
                    .log_reason(format!("malformed input message: {error}"));
                return;
            }
            ParsedInputLine::MalformedJson(error) => {
                self.stats.record_rejected(1);
                self.logger
                    .log_reason(format!("malformed input line: {error}"));
                return;
            }
            ParsedInputLine::NotInput => return,
        };
        let validated = match validate_input(&message, &self.grant) {
            Ok(validated) => validated,
            Err(rejection) => {
                self.stats.record_rejected(1);
                self.logger.log_reason(rejection.reason);
                return;
            }
        };
        let allowed = {
            let mut bucket = self.bucket.lock().unwrap();
            bucket.try_acquire(now)
        };
        if !allowed {
            self.stats.record_dropped(1);
            self.logger
                .log_reason("input rate limit exceeded (token bucket)");
            return;
        }
        let dropped = self.queue.push(QueuedInput {
            input: validated,
            received_at: now,
        });
        if dropped > 0 {
            self.stats.record_dropped(dropped);
        }
    }

    /// Count an input line as rejected without enqueueing it (before `ready`
    /// or when no input grant exists).
    pub fn reject_line(&self, line: &str, reason: &str) -> bool {
        match parse_input_line(line) {
            ParsedInputLine::NotInput => false,
            _ => {
                self.stats.record_event();
                self.stats.record_rejected(1);
                self.logger.log_reason(reason);
                true
            }
        }
    }
}

/// Shared route between the TCP reader and the active session pipeline.
pub struct InputRoute {
    active: AtomicBool,
    pipeline: Mutex<Option<Arc<InputPipeline>>>,
}

impl InputRoute {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            active: AtomicBool::new(false),
            pipeline: Mutex::new(None),
        })
    }

    pub fn activate(&self, pipeline: Arc<InputPipeline>) {
        *self.pipeline.lock().unwrap() = Some(pipeline);
        self.active.store(true, Ordering::SeqCst);
    }

    pub fn deactivate(&self) {
        self.active.store(false, Ordering::SeqCst);
    }

    pub fn current_pipeline(&self) -> Option<Arc<InputPipeline>> {
        if !self.active.load(Ordering::SeqCst) {
            return None;
        }
        self.pipeline.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::protocol::{
        negotiate_input, InputAvailability, InputPhase, InputRequest, InputTool,
    };

    fn valid_input(phase: InputPhase, contact: u32, timestamp_us: i64) -> ValidatedInput {
        ValidatedInput {
            tool: InputTool::Touch,
            phase,
            contact,
            x: 0.5,
            y: 0.5,
            pressure: 0.0,
            tilt_x: 0.0,
            tilt_y: 0.0,
            timestamp_us,
            modifiers: Vec::new(),
        }
    }

    #[test]
    fn token_bucket_allows_burst_and_refills() {
        let now = Instant::now();
        let mut bucket = TokenBucket::new(4000.0, 4000.0, now);
        for _ in 0..4000 {
            assert!(bucket.try_acquire(now));
        }
        assert!(!bucket.try_acquire(now));
        assert!(bucket.try_acquire(now + Duration::from_millis(1)));
    }

    #[test]
    fn queue_coalesces_moves_and_preserves_terminals() {
        let now = Instant::now();
        let queue = InputQueue::new(4);
        assert_eq!(
            queue.push(QueuedInput {
                input: valid_input(InputPhase::Down, 0, 0),
                received_at: now,
            }),
            0
        );
        assert_eq!(
            queue.push(QueuedInput {
                input: valid_input(InputPhase::Move, 0, 1),
                received_at: now,
            }),
            0
        );
        // Replacing the pending move drops the old sample.
        assert_eq!(
            queue.push(QueuedInput {
                input: valid_input(InputPhase::Move, 0, 2),
                received_at: now,
            }),
            1
        );
        assert_eq!(
            queue.push(QueuedInput {
                input: valid_input(InputPhase::Up, 0, 3),
                received_at: now,
            }),
            0
        );
        let stop = AtomicBool::new(false);
        let first = queue.pop_wait(&stop, Duration::from_millis(1)).unwrap();
        assert_eq!(first.input.phase, InputPhase::Down);
        let second = queue.pop_wait(&stop, Duration::from_millis(1)).unwrap();
        assert_eq!(second.input.timestamp_us, 2);
        let third = queue.pop_wait(&stop, Duration::from_millis(1)).unwrap();
        assert_eq!(third.input.phase, InputPhase::Up);
        assert!(queue.pop_wait(&stop, Duration::from_millis(1)).is_none());
    }

    #[test]
    fn queue_evicts_oldest_move_when_full() {
        let now = Instant::now();
        let queue = InputQueue::new(2);
        assert_eq!(
            queue.push(QueuedInput {
                input: valid_input(InputPhase::Down, 0, 0),
                received_at: now,
            }),
            0
        );
        assert_eq!(
            queue.push(QueuedInput {
                input: valid_input(InputPhase::Move, 0, 1),
                received_at: now,
            }),
            0
        );
        // Full; this terminal evicts the old move.
        assert_eq!(
            queue.push(QueuedInput {
                input: valid_input(InputPhase::Up, 0, 2),
                received_at: now,
            }),
            1
        );
        // Full of terminals now; incoming is dropped.
        assert_eq!(
            queue.push(QueuedInput {
                input: valid_input(InputPhase::Cancel, 0, 3),
                received_at: now,
            }),
            1
        );
    }

    #[test]
    fn pipeline_validation_and_accounting() {
        let request = InputRequest {
            version: 1,
            touch: true,
            pen: true,
            max_contacts: 2,
        };
        let grant = negotiate_input(Some(&request), &InputAvailability::fake(), true).unwrap();
        let now = Instant::now();
        let pipeline = InputPipeline::new(grant, now);
        let line = r#"{"type":"input","tool":"touch","phase":"down","contact":0,"x":0.5,"y":0.5}"#;
        assert!(pipeline.ingest_line(line, now));
        let bad = r#"{"type":"input","tool":"touch","phase":"down","contact":3,"x":0.5,"y":0.5}"#;
        assert!(pipeline.ingest_line(bad, now));
        let bad_json =
            r#"{"type":"input","tool":"bogus","phase":"down","contact":0,"x":0.5,"y":0.5}"#;
        assert!(pipeline.ingest_line(bad_json, now));
        let snap = pipeline.stats.snapshot_session();
        assert_eq!(snap.counters.events, 3);
        assert_eq!(snap.counters.rejected, 2);
        assert_eq!(snap.counters.accepted, 0);
        assert!(!pipeline.ingest_line(r#"{"type":"ready"}"#, now));
    }
}
