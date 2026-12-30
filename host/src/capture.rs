//! wlr-screencopy capture of a single Hyprland output into shared memory.
//!
//! The capture loop copies each ready frame into a reusable owned buffer and
//! publishes it to a bounded latest-frame slot; if the consumer is behind, the
//! older pending frame is dropped instead of queueing latency.
//!
//! Change detection (`--skip-unchanged`, default on) skips publishing frames
//! whose bytes are identical to the last published frame, so a static desktop
//! stops feeding the encoder/tablet at 60 fps without adding latency while
//! content is moving. We deliberately use byte comparison (memcmp) here rather
//! than wlr-screencopy v2's `copy_with_damage` + `damage` event (which
//! `wayland-protocols-wlr` does expose): the protocol makes `copy_with_damage`
//! wait for damage and emit no `ready` at all on a static output, so skipping
//! would require timing out and destroying pending frames (risking missing a
//! damage event at the timeout boundary), and damage can omit cursor-only
//! changes when the cursor is overlaid. Comparing the captured bytes handles
//! every pixel/cursor change deterministically across compositor versions.

use anyhow::{bail, Context, Result};
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wayland_client::backend::WaylandError;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

const OUTPUT_WAIT_TIMEOUT: Duration = Duration::from_secs(3);
const FRAME_EVENT_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_SLICE: Duration = Duration::from_millis(100);

#[derive(Debug, Clone)]
pub struct CaptureTarget {
    pub output_name: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Overlay the compositor cursor into captured frames.
    pub overlay_cursor: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct FrameStamp {
    /// When capture finished copying the frame out of the compositor buffer.
    pub captured_at: Instant,
    /// Host capture-clock timestamp in microseconds (sent as protocol `pts_us`).
    pub pts_us: u64,
}

#[derive(Debug)]
pub struct CapturedFrame {
    pub data: Vec<u8>,
    pub stamp: FrameStamp,
}

#[derive(Default)]
pub struct CaptureStats {
    /// Frames published to `LatestFrame` (encoded/sent).
    pub frames: AtomicU64,
    /// Unchanged frames skipped instead of publishing.
    pub skipped: AtomicU64,
}

/// Retains the last published frame's bytes and compares each new frame
/// against it. The first frame is always changed (no reference yet).
#[derive(Default)]
pub struct ChangeDetector {
    last: Option<Vec<u8>>,
}

impl ChangeDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns true when `frame` differs from the last accepted frame (or there
    /// is no reference yet), recording `frame` as the new reference.
    pub fn is_changed(&mut self, frame: &[u8]) -> bool {
        match &self.last {
            Some(last) if last.as_slice() == frame => false,
            _ => {
                self.last = Some(frame.to_vec());
                true
            }
        }
    }

    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// Frame admission gate for the capture loop: applies change detection when
/// `skip_unchanged` is enabled and updates the `capture_skipped` counter.
pub struct FrameGate {
    skip_unchanged: bool,
    detector: ChangeDetector,
}

impl FrameGate {
    pub fn new(skip_unchanged: bool) -> Self {
        Self {
            skip_unchanged,
            detector: ChangeDetector::new(),
        }
    }

    /// Returns true if the frame should be published. Unchanged frames are
    /// counted in `stats.skipped` and return false.
    pub fn admit(&mut self, frame: &[u8], stats: &CaptureStats) -> bool {
        if !self.skip_unchanged {
            return true;
        }
        if self.detector.is_changed(frame) {
            true
        } else {
            stats.skipped.fetch_add(1, Ordering::Relaxed);
            false
        }
    }
}

/// Bounded single-frame slot shared between the capture thread and the encoder
/// stdin writer. `publish` overwrites an unconsumed frame and counts the drop.
pub struct LatestFrame {
    inner: Mutex<Slot>,
    cv: Condvar,
    dropped: AtomicU64,
}

struct Slot {
    pending: Option<CapturedFrame>,
    spare: Option<Vec<u8>>,
    closed: bool,
}

impl Default for LatestFrame {
    fn default() -> Self {
        Self::new()
    }
}

impl LatestFrame {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Slot {
                pending: None,
                spare: None,
                closed: false,
            }),
            cv: Condvar::new(),
            dropped: AtomicU64::new(0),
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn is_closed(&self) -> bool {
        self.inner.lock().unwrap().closed
    }

    pub fn close(&self) {
        self.inner.lock().unwrap().closed = true;
        self.cv.notify_all();
    }

    fn take_buffer(&self) -> Vec<u8> {
        self.inner.lock().unwrap().spare.take().unwrap_or_default()
    }

    fn publish(&self, frame: CapturedFrame) {
        let mut slot = self.inner.lock().unwrap();
        if slot.closed {
            return;
        }
        if let Some(old) = slot.pending.replace(frame) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            if slot.spare.is_none() {
                slot.spare = Some(old.data);
            }
        }
        self.cv.notify_one();
    }

    pub fn recycle(&self, data: Vec<u8>) {
        let mut slot = self.inner.lock().unwrap();
        if slot.spare.is_none() && !slot.closed {
            slot.spare = Some(data);
        }
    }

    /// Block until a new frame is available, returning `None` on stop/close.
    pub fn take(&self, stop: &AtomicBool) -> Option<CapturedFrame> {
        self.take_with_deadline(stop, None)
    }

    /// Like `take`, but also returns `None` once `deadline` has elapsed.
    /// Used by bounded live capture-to-file so a static screen cannot hang.
    pub fn take_with_deadline(
        &self,
        stop: &AtomicBool,
        deadline: Option<Instant>,
    ) -> Option<CapturedFrame> {
        let mut slot = self.inner.lock().unwrap();
        loop {
            if let Some(frame) = slot.pending.take() {
                return Some(frame);
            }
            if slot.closed || stop.load(Ordering::Relaxed) {
                return None;
            }
            let mut wait = Duration::from_millis(50);
            if let Some(deadline) = deadline {
                let now = Instant::now();
                if now >= deadline {
                    return None;
                }
                wait = wait.min(deadline.saturating_duration_since(now));
            }
            let (guard, _) = self.cv.wait_timeout(slot, wait).unwrap();
            slot = guard;
        }
    }
}

/// Publish `raw` to the bounded frame slot only when the change gate admits
/// it. This is the single capture-loop admission point shared by live
/// wlr-screencopy and the device-free skip tests.
pub fn publish_captured(
    gate: &mut FrameGate,
    sink: &LatestFrame,
    stats: &CaptureStats,
    raw: &[u8],
    epoch: Instant,
) -> bool {
    if !gate.admit(raw, stats) {
        return false;
    }
    let mut data = sink.take_buffer();
    data.clear();
    data.extend_from_slice(raw);
    let captured_at = Instant::now();
    let pts_us = epoch.elapsed().as_micros() as u64;
    sink.publish(CapturedFrame {
        data,
        stamp: FrameStamp {
            captured_at,
            pts_us,
        },
    });
    stats.frames.fetch_add(1, Ordering::Relaxed);
    true
}

/// Shared capture error, readable by the server thread.
#[derive(Clone, Default)]
pub struct CaptureStatus {
    error: Arc<Mutex<Option<String>>>,
}

impl CaptureStatus {
    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }

    fn set_error(&self, message: String) {
        let mut slot = self.error.lock().unwrap();
        if slot.is_none() {
            *slot = Some(message);
        }
    }
}

pub struct CaptureHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    status: CaptureStatus,
}

impl CaptureHandle {
    pub fn status(&self) -> CaptureStatus {
        self.status.clone()
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn stop_and_join(&mut self) -> Result<()> {
        self.stop();
        if let Some(handle) = self.thread.take() {
            handle
                .join()
                .map_err(|_| anyhow::anyhow!("capture thread panicked"))?;
        }
        if let Some(error) = self.status.error() {
            bail!("{error}");
        }
        Ok(())
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.stop();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct OutputHandle {
    proxy: wl_output::WlOutput,
    name: Option<String>,
}

struct WaylandState {
    outputs: Vec<OutputHandle>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_registry::WlRegistry,
        _event: wl_registry::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &wl_output::WlOutput,
        event: wl_output::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            let id = proxy.id();
            if let Some(output) = state.outputs.iter_mut().find(|o| o.proxy.id() == id) {
                output.name = Some(name);
            }
        }
    }
}

delegate_noop!(WaylandState: ignore wl_shm::WlShm);
delegate_noop!(WaylandState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(WaylandState: ignore wl_buffer::WlBuffer);
delegate_noop!(WaylandState: ignore ZwlrScreencopyManagerV1);

#[derive(Default)]
struct FrameEvents {
    buffer: Option<BufferInfo>,
    ready: bool,
    failed: bool,
}

#[derive(Clone, Copy)]
struct BufferInfo {
    format: WEnum<wl_shm::Format>,
    width: u32,
    height: u32,
    stride: u32,
}

impl Dispatch<ZwlrScreencopyFrameV1, Arc<Mutex<FrameEvents>>> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        data: &Arc<Mutex<FrameEvents>>,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let mut events = data.lock().unwrap();
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                events.buffer = Some(BufferInfo {
                    format,
                    width,
                    height,
                    stride,
                });
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => events.ready = true,
            zwlr_screencopy_frame_v1::Event::Failed => events.failed = true,
            _ => {}
        }
    }
}

struct ShmBuffer {
    ptr: *mut u8,
    len: usize,
    buffer: wl_buffer::WlBuffer,
    pool: wl_shm_pool::WlShmPool,
    fd: OwnedFd,
    format: wl_shm::Format,
    width: u32,
    height: u32,
    stride: u32,
}

// The mmap pointer is exclusively owned by the ShmBuffer and the capture
// thread; moving it to the capture thread is sound.
unsafe impl Send for ShmBuffer {}

impl ShmBuffer {
    fn new(
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<WaylandState>,
        format: wl_shm::Format,
        width: u32,
        height: u32,
        stride: u32,
    ) -> Result<Self> {
        let len = (stride as usize)
            .checked_mul(height as usize)
            .context("shm buffer size overflow")?;
        if len == 0 {
            bail!("refusing to allocate empty shm buffer");
        }
        let name = CString::new("virtualtablet-capture")?;
        let raw_fd = unsafe {
            libc::syscall(
                libc::SYS_memfd_create,
                name.as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error()).context("memfd_create failed");
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd as i32) };
        let rc = unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) };
        if rc != 0 {
            return Err(io::Error::last_os_error()).context("ftruncate shm memfd failed");
        }
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error()).context("mmap shm memfd failed");
        }
        let ptr = ptr as *mut u8;
        let pool = shm.create_pool(fd.as_fd(), len as i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            format,
            qh,
            (),
        );
        Ok(Self {
            ptr,
            len,
            buffer,
            pool,
            fd,
            format,
            width,
            height,
            stride,
        })
    }

    fn matches(&self, format: wl_shm::Format, width: u32, height: u32, stride: u32) -> bool {
        self.format == format
            && self.width == width
            && self.height == height
            && self.stride == stride
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, self.len);
        }
        let _ = &self.fd;
    }
}

struct CaptureSession {
    _conn: Connection,
    queue: EventQueue<WaylandState>,
    state: WaylandState,
    shm: wl_shm::WlShm,
    manager: ZwlrScreencopyManagerV1,
    output: wl_output::WlOutput,
    target: CaptureTarget,
    shm_buffer: Option<ShmBuffer>,
    gate: FrameGate,
    epoch: Instant,
}

fn pump_wayland(
    queue: &mut EventQueue<WaylandState>,
    state: &mut WaylandState,
    stop: &AtomicBool,
    timeout: Duration,
) -> Result<()> {
    if stop.load(Ordering::Relaxed) {
        bail!("capture stopped");
    }
    queue
        .dispatch_pending(state)
        .context("Wayland event dispatch failed")?;
    queue.flush().context("Wayland flush failed")?;
    if let Some(guard) = queue.prepare_read() {
        let fd = guard.connection_fd().as_raw_fd();
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
        if rc < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                drop(guard);
                bail!("poll on Wayland fd failed: {error}");
            }
        } else if rc > 0 {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error).context("reading Wayland events failed"),
            }
        }
    }
    queue
        .dispatch_pending(state)
        .context("Wayland event dispatch failed")?;
    Ok(())
}

impl CaptureSession {
    fn connect(target: CaptureTarget, stop: &AtomicBool, skip_unchanged: bool) -> Result<Self> {
        let conn = Connection::connect_to_env()
            .context("failed to connect to the Wayland display (is WAYLAND_DISPLAY set?)")?;
        let (globals, queue) = registry_queue_init::<WaylandState>(&conn)
            .context("failed to initialize Wayland registry")?;
        let qh = queue.handle();
        let shm: wl_shm::WlShm = globals
            .bind(&qh, 1..=1, ())
            .context("Wayland compositor does not expose wl_shm")?;
        let manager: ZwlrScreencopyManagerV1 = globals.bind(&qh, 1..=3, ()).context(
            "Wayland compositor does not expose zwlr_screencopy_manager_v1 (wlr-screencopy)",
        )?;

        let output_globals: Vec<(u32, u32)> = globals.contents().with_list(|list| {
            list.iter()
                .filter(|global| global.interface == "wl_output")
                .map(|global| (global.name, global.version))
                .collect()
        });
        let mut state = WaylandState {
            outputs: Vec::new(),
        };
        for (name, version) in output_globals {
            let proxy: wl_output::WlOutput = globals.registry().bind(name, version.min(4), &qh, ());
            state.outputs.push(OutputHandle { proxy, name: None });
        }

        let mut queue = queue;
        let deadline = Instant::now() + OUTPUT_WAIT_TIMEOUT;
        let output = loop {
            pump_wayland(&mut queue, &mut state, stop, POLL_SLICE)?;
            if let Some(found) = state
                .outputs
                .iter()
                .find(|output| output.name.as_deref() == Some(target.output_name.as_str()))
            {
                break found.proxy.clone();
            }
            if stop.load(Ordering::Relaxed) {
                bail!("capture stopped while waiting for output");
            }
            if Instant::now() >= deadline {
                let seen: Vec<String> = state
                    .outputs
                    .iter()
                    .map(|o| o.name.clone().unwrap_or_else(|| "<unnamed>".to_string()))
                    .collect();
                bail!(
                    "Wayland output `{}` not found within {:.1}s (seen: {})",
                    target.output_name,
                    OUTPUT_WAIT_TIMEOUT.as_secs_f64(),
                    seen.join(", ")
                );
            }
        };

        Ok(Self {
            _conn: conn,
            queue,
            state,
            shm,
            manager,
            output,
            target,
            shm_buffer: None,
            gate: FrameGate::new(skip_unchanged),
            epoch: Instant::now(),
        })
    }

    fn capture_one(
        &mut self,
        sink: &LatestFrame,
        stop: &AtomicBool,
        stats: &CaptureStats,
    ) -> Result<()> {
        if stop.load(Ordering::Relaxed) || sink.is_closed() {
            return Ok(());
        }
        let events = Arc::new(Mutex::new(FrameEvents::default()));
        let frame = self.manager.capture_output(
            self.target.overlay_cursor as i32,
            &self.output,
            &self.queue.handle(),
            events.clone(),
        );

        let deadline = Instant::now() + FRAME_EVENT_TIMEOUT;
        let buffer_info = loop {
            {
                let current = events.lock().unwrap();
                if current.failed {
                    frame.destroy();
                    bail!("wlr-screencopy reported frame failure");
                }
                if let Some(info) = current.buffer {
                    break info;
                }
            }
            if stop.load(Ordering::Relaxed) || sink.is_closed() {
                frame.destroy();
                return Ok(());
            }
            if Instant::now() >= deadline {
                frame.destroy();
                bail!("timed out waiting for wlr-screencopy buffer event");
            }
            pump_wayland(&mut self.queue, &mut self.state, stop, POLL_SLICE)?;
        };

        let format = match buffer_info.format {
            WEnum::Value(format) => format,
            WEnum::Unknown(value) => {
                frame.destroy();
                bail!("wlr-screencopy returned unsupported shm format {value}");
            }
        };
        if format != wl_shm::Format::Xrgb8888 && format != wl_shm::Format::Argb8888 {
            frame.destroy();
            bail!("wlr-screencopy returned unsupported shm format {format:?}");
        }
        if buffer_info.width != self.target.width || buffer_info.height != self.target.height {
            frame.destroy();
            bail!(
                "wlr-screencopy buffer size {}x{} does not match requested {}x{}",
                buffer_info.width,
                buffer_info.height,
                self.target.width,
                self.target.height
            );
        }
        let expected_stride = self.target.width * 4;
        if buffer_info.stride != expected_stride {
            frame.destroy();
            bail!(
                "wlr-screencopy stride {} does not match expected {} (width*4)",
                buffer_info.stride,
                expected_stride
            );
        }

        let needs_new = !self.shm_buffer.as_ref().is_some_and(|buf| {
            buf.matches(
                format,
                buffer_info.width,
                buffer_info.height,
                buffer_info.stride,
            )
        });
        if needs_new {
            self.shm_buffer = Some(ShmBuffer::new(
                &self.shm,
                &self.queue.handle(),
                format,
                buffer_info.width,
                buffer_info.height,
                buffer_info.stride,
            )?);
        }
        let shm_buffer = self.shm_buffer.as_ref().unwrap();
        frame.copy(&shm_buffer.buffer);

        let deadline = Instant::now() + FRAME_EVENT_TIMEOUT;
        loop {
            {
                let current = events.lock().unwrap();
                if current.failed {
                    frame.destroy();
                    bail!("wlr-screencopy frame copy failed");
                }
                if current.ready {
                    break;
                }
            }
            if stop.load(Ordering::Relaxed) || sink.is_closed() {
                frame.destroy();
                return Ok(());
            }
            if Instant::now() >= deadline {
                frame.destroy();
                bail!("timed out waiting for wlr-screencopy ready event");
            }
            pump_wayland(&mut self.queue, &mut self.state, stop, POLL_SLICE)?;
        }
        frame.destroy();

        publish_captured(&mut self.gate, sink, stats, shm_buffer.bytes(), self.epoch);
        Ok(())
    }
}

fn current_tid() -> u32 {
    unsafe { libc::syscall(libc::SYS_gettid) as u32 }
}

impl CaptureSession {
    fn run(
        mut self,
        sink: Arc<LatestFrame>,
        stop: Arc<AtomicBool>,
        stats: Arc<CaptureStats>,
        status: CaptureStatus,
    ) {
        let tid = current_tid();
        eprintln!(
            "capture: started pid={} tid={} output={} cursor={}",
            std::process::id(),
            tid,
            self.target.output_name,
            if self.target.overlay_cursor {
                "on"
            } else {
                "off"
            }
        );
        let result = (|| -> Result<()> {
            while !stop.load(Ordering::Relaxed) && !sink.is_closed() {
                self.capture_one(&sink, &stop, &stats)?;
            }
            Ok(())
        })();
        let ok = result.is_ok();
        if let Err(error) = result {
            if !stop.load(Ordering::Relaxed) && !sink.is_closed() {
                status.set_error(format!("capture failed: {error:#}"));
            }
        }
        eprintln!(
            "capture: stopped pid={} tid={} frames={} skipped={} status={}",
            std::process::id(),
            tid,
            stats.frames.load(Ordering::Relaxed),
            stats.skipped.load(Ordering::Relaxed),
            if ok { "ok" } else { "error" }
        );
        sink.close();
    }
}

/// Capture `frames` frames from an existing output and write them as binary
/// PPM (P6) images into `out_dir`. Cursor overlay is controlled by the target.
/// This never creates or removes a Hyprland output.
pub fn capture_frames_to_dir(
    target: CaptureTarget,
    frames: u32,
    out_dir: &Path,
    stop: &AtomicBool,
) -> Result<Vec<PathBuf>> {
    if frames == 0 {
        bail!("frames must be greater than zero");
    }
    fs::create_dir_all(out_dir)
        .with_context(|| format!("failed to create output directory {}", out_dir.display()))?;
    let mut session = CaptureSession::connect(target.clone(), stop, false)?;
    let sink = LatestFrame::new();
    let stats = CaptureStats::default();
    let mut paths = Vec::with_capacity(frames as usize);
    for index in 0..frames {
        if stop.load(Ordering::Relaxed) {
            bail!("capture interrupted after {index} frame(s)");
        }
        session.capture_one(&sink, stop, &stats)?;
        if stop.load(Ordering::Relaxed) {
            bail!("capture interrupted after {index} frame(s)");
        }
        let Some(frame) = sink.take(stop) else {
            bail!("capture stopped before frame {index}");
        };
        let path = out_dir.join(format!("frame-{index:04}.ppm"));
        write_ppm(&path, target.width, target.height, &frame.data)?;
        eprintln!(
            "capture: wrote frame={} path={} bytes={}",
            index,
            path.display(),
            frame.data.len()
        );
        sink.recycle(frame.data);
        paths.push(path);
    }
    Ok(paths)
}

fn write_ppm(path: &Path, width: u32, height: u32, bgrx: &[u8]) -> Result<()> {
    let expected = width as usize * height as usize * 4;
    if bgrx.len() != expected {
        bail!(
            "captured frame has {} bytes, expected {} for {}x{} BGRX",
            bgrx.len(),
            expected,
            width,
            height
        );
    }
    let mut out = Vec::with_capacity(32 + width as usize * height as usize * 3);
    out.extend_from_slice(format!("P6\n{width} {height}\n255\n").as_bytes());
    for pixel in bgrx.as_chunks::<4>().0 {
        // wl_shm Xrgb8888/Argb8888 little-endian memory layout is B,G,R,X.
        out.push(pixel[2]);
        out.push(pixel[1]);
        out.push(pixel[0]);
    }
    fs::write(path, &out).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}

/// Connect to the target output synchronously (so setup errors surface on the
/// session) and spawn the capture loop thread.
pub fn spawn_capture(
    target: CaptureTarget,
    sink: Arc<LatestFrame>,
    stop: Arc<AtomicBool>,
    stats: Arc<CaptureStats>,
    skip_unchanged: bool,
) -> Result<CaptureHandle> {
    let session = CaptureSession::connect(target, &stop, skip_unchanged)?;
    let status = CaptureStatus::default();
    let thread_status = status.clone();
    let thread_sink = sink;
    let thread_stop = stop.clone();
    let thread = thread::Builder::new()
        .name("vt-capture".to_string())
        .spawn(move || session.run(thread_sink, thread_stop, stats, thread_status))
        .context("failed to spawn capture thread")?;
    Ok(CaptureHandle {
        stop,
        thread: Some(thread),
        status,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_frame_overwrites_and_counts_drops() {
        let sink = LatestFrame::new();
        let stamp = FrameStamp {
            captured_at: Instant::now(),
            pts_us: 7,
        };
        sink.publish(CapturedFrame {
            data: vec![1],
            stamp,
        });
        sink.publish(CapturedFrame {
            data: vec![2],
            stamp,
        });
        sink.publish(CapturedFrame {
            data: vec![3],
            stamp,
        });
        assert_eq!(sink.dropped(), 2);
        let stop = AtomicBool::new(false);
        let frame = sink.take(&stop).unwrap();
        assert_eq!(frame.data, vec![3]);
        assert_eq!(frame.stamp.pts_us, 7);

        sink.recycle(frame.data);
        let reused = sink.take_buffer();
        assert!(!reused.is_empty(), "spare buffer is recycled");

        sink.close();
        assert!(sink.take(&stop).is_none());
        sink.publish(CapturedFrame {
            data: vec![4],
            stamp,
        });
        assert_eq!(sink.dropped(), 2);
    }

    #[test]
    fn change_detector_accepts_first_changed_and_skips_identical_frames() {
        let mut detector = ChangeDetector::new();
        assert!(detector.is_changed(b"first"));
        assert!(!detector.is_changed(b"first"));
        assert!(detector.is_changed(b"second"));
        assert!(!detector.is_changed(b"second"));
        assert!(detector.is_changed(b"first"));
        detector.reset();
        assert!(detector.is_changed(b"first"), "reset clears the reference");
    }

    #[test]
    fn frame_gate_skips_unchanged_and_supports_disabling() {
        let stats = CaptureStats::default();
        let mut gate = FrameGate::new(true);
        assert!(gate.admit(b"aaa", &stats));
        assert!(!gate.admit(b"aaa", &stats));
        assert!(gate.admit(b"aab", &stats));
        assert_eq!(stats.frames.load(Ordering::Relaxed), 0);
        assert_eq!(stats.skipped.load(Ordering::Relaxed), 1);

        let disabled_stats = CaptureStats::default();
        let mut disabled = FrameGate::new(false);
        assert!(disabled.admit(b"same", &disabled_stats));
        assert!(disabled.admit(b"same", &disabled_stats));
        assert_eq!(disabled_stats.frames.load(Ordering::Relaxed), 0);
        assert_eq!(disabled_stats.skipped.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn publish_captured_skips_unchanged_and_publishes_changes() {
        let sink = LatestFrame::new();
        let stats = CaptureStats::default();
        let mut gate = FrameGate::new(true);
        let stop = AtomicBool::new(false);
        let epoch = Instant::now();

        assert!(publish_captured(&mut gate, &sink, &stats, b"static", epoch));
        assert!(!publish_captured(
            &mut gate, &sink, &stats, b"static", epoch
        ));
        let first = sink.take(&stop).expect("first frame was published");
        assert_eq!(first.data, b"static");
        assert_eq!(stats.frames.load(Ordering::Relaxed), 1);
        assert_eq!(stats.skipped.load(Ordering::Relaxed), 1);

        assert!(publish_captured(&mut gate, &sink, &stats, b"moved!", epoch));
        let second = sink.take(&stop).expect("changed frame was published");
        assert_eq!(second.data, b"moved!");
        assert_eq!(stats.frames.load(Ordering::Relaxed), 2);
        assert_eq!(stats.skipped.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn latest_frame_take_stops_when_flag_set() {
        let sink = Arc::new(LatestFrame::new());
        let stop = Arc::new(AtomicBool::new(false));
        let t = {
            let sink = sink.clone();
            let stop = stop.clone();
            thread::spawn(move || sink.take(&stop))
        };
        thread::sleep(Duration::from_millis(120));
        stop.store(true, Ordering::SeqCst);
        assert!(t.join().unwrap().is_none());
    }
}
