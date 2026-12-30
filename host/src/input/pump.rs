//! Dedicated per-session input thread (`vt-input`).

use crate::input::backend::{BackendAction, InputBackend, ReleaseReason};
use crate::input::geometry::{InputGeometry, PenMapping};
use crate::input::host::{InputConfig, InputHost, PalmRejection};
use crate::input::protocol::InputGrant;
use crate::input::queue::{
    InputEvent, InputPipeline, InputRoute, InputSnapshot, QueuedInput, RejectLogger,
};
use crate::input::router::{InputRouter, PalmPolicy, PalmRejectionMode, RouterContext};
use anyhow::{Context, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const INPUT_POLL_INTERVAL: Duration = Duration::from_millis(50);

pub struct InputSession {
    pipeline: Arc<InputPipeline>,
    route: Arc<InputRoute>,
    stop: Arc<AtomicBool>,
    reason: Arc<Mutex<Option<ReleaseReason>>>,
    handle: Option<JoinHandle<usize>>,
}

pub struct InputSessionConfig<'a> {
    pub host: &'a Arc<InputHost>,
    pub pipeline: Arc<InputPipeline>,
    pub route: Arc<InputRoute>,
    pub grant: InputGrant,
    pub geometry: InputGeometry,
    pub pen_mapping: PenMapping,
    pub config: &'a InputConfig,
    pub session_id: String,
}

impl InputSession {
    pub fn snapshot_interval(&self) -> InputSnapshot {
        self.pipeline.stats.snapshot_interval()
    }

    pub fn stats_snapshot(&self) -> InputSnapshot {
        self.pipeline.stats.snapshot_session()
    }

    pub fn ingest_line(&self, line: &str, now: std::time::Instant) -> bool {
        self.pipeline.ingest_line(line, now)
    }

    /// Stop the pump, wait for it to execute `release_all`, and return
    /// (active contacts released, session totals).
    pub fn finish(mut self, reason: ReleaseReason) -> (usize, InputSnapshot) {
        self.route.deactivate();
        *self.reason.lock().unwrap() = Some(reason);
        self.stop.store(true, Ordering::SeqCst);
        self.pipeline.queue.notify_all();
        let contacts = match self.handle.take() {
            Some(handle) => handle.join().unwrap_or(0),
            None => 0,
        };
        (contacts, self.pipeline.stats.snapshot_session())
    }
}

pub fn spawn_input_session(cfg: InputSessionConfig<'_>) -> Result<InputSession> {
    let palm = PalmPolicy {
        mode: match cfg.config.palm_rejection {
            PalmRejection::Pen => PalmRejectionMode::Pen,
            PalmRejection::Off => PalmRejectionMode::Off,
        },
        guard_ms: cfg.config.palm_guard_ms,
    };
    let ctx = RouterContext {
        geometry: cfg.geometry,
        grant: cfg.grant.clone(),
        palm,
        pen_mapping: cfg.pen_mapping,
        scroll_threshold_px: cfg.config.scroll_threshold_px,
    };
    let host = cfg.host.clone();
    let pipeline = cfg.pipeline;
    let route = cfg.route;
    let session_id = cfg.session_id;
    let stop = Arc::new(AtomicBool::new(false));
    let reason: Arc<Mutex<Option<ReleaseReason>>> = Arc::new(Mutex::new(None));
    let thread_stop = stop.clone();
    let thread_reason = reason.clone();
    let thread_pipeline = pipeline.clone();
    route.activate(pipeline.clone());
    let handle = match thread::Builder::new()
        .name("vt-input".to_string())
        .spawn(move || {
            input_thread_main(
                host,
                thread_pipeline,
                ctx,
                session_id,
                thread_stop,
                thread_reason,
            )
        }) {
        Ok(handle) => handle,
        Err(error) => {
            route.deactivate();
            return Err(error).context("failed to spawn vt-input thread");
        }
    };
    Ok(InputSession {
        pipeline,
        route,
        stop,
        reason,
        handle: Some(handle),
    })
}

fn input_thread_main(
    host: Arc<InputHost>,
    pipeline: Arc<InputPipeline>,
    ctx: RouterContext,
    session_id: String,
    stop: Arc<AtomicBool>,
    reason_slot: Arc<Mutex<Option<ReleaseReason>>>,
) -> usize {
    let epoch = pipeline.epoch();
    let queue = pipeline.queue.clone();
    let stats = pipeline.stats.clone();
    let logger = pipeline.logger.clone();
    let mut router = InputRouter::new(ctx);
    let mut backend = host.backend().lock().unwrap();
    backend.start_session(&session_id);
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Some(queued) = queue.pop_wait(&stop, INPUT_POLL_INTERVAL) else {
            continue;
        };
        let now_ms = queued
            .received_at
            .saturating_duration_since(epoch)
            .as_millis() as u64;
        let before = router.counters();
        let actions = match queued.event {
            InputEvent::Input(input) => router.handle(now_ms, input),
            InputEvent::Key(key) => router.handle_key(key),
        };
        let after = router.counters();
        stats.record_router_delta(before, after);
        execute_actions(&mut **backend, &actions, &logger);
        let latency_ms = queued.received_at.elapsed().as_secs_f64() * 1000.0;
        stats.record_latency(latency_ms);
    }
    let pending = queue.drain_and_count();
    if pending > 0 {
        stats.record_dropped(pending);
    }
    let reason = reason_slot
        .lock()
        .unwrap()
        .unwrap_or(ReleaseReason::SessionEnd);
    let contacts = router.active_contact_count();
    let actions = router.release_all(reason);
    execute_actions(&mut **backend, &actions, &logger);
    contacts
}

fn execute_actions(
    backend: &mut dyn InputBackend,
    actions: &[BackendAction],
    logger: &RejectLogger,
) {
    for action in actions {
        let result = match action {
            BackendAction::PointerMove { x, y } => backend.pointer_move(*x, *y),
            BackendAction::PointerButton { button, pressed } => {
                backend.pointer_button(*button, *pressed)
            }
            BackendAction::Modifiers { keys, pressed } => backend.modifiers(keys, *pressed),
            BackendAction::Tablet(tablet) => backend.tablet(tablet),
            BackendAction::Key {
                keycode,
                phase,
                modifiers,
            } => backend.key(*keycode, *phase, modifiers),
            BackendAction::Scroll { dx, dy } => backend.scroll(*dx, *dy),
            BackendAction::ReleaseAll { reason } => backend.release_all(*reason),
        };
        if let Err(error) = result {
            logger.log_reason(format!("backend action failed: {error:#}"));
        }
    }
}

/// Helper used by server tests or diagnostics to inspect a queued event.
pub fn queued_phase(queued: &QueuedInput) -> Option<crate::input::protocol::InputPhase> {
    match &queued.event {
        InputEvent::Input(input) => Some(input.phase),
        InputEvent::Key(_) => None,
    }
}
