#![forbid(unsafe_code)]
//! Pure-Rust, in-process Linux/BSD file clipboard backend (zero external CLI tools).
//!
//! Automatically selects the best available backend in order:
//! 1. Native Wayland data-control (`ext_data_control_manager_v1`, fallback
//!    `zwlr_data_control_manager_v1`) — covers KDE Plasma 6 Wayland, Sway,
//!    Hyprland, River, Niri, COSMIC, and future GNOME versions supporting it.
//! 2. In-process `x11rb` X11 `CLIPBOARD` selection owner with ICCCM `INCR`
//!    chunked transfer — covers GNOME Wayland via Mutter's XWayland bridge
//!    (Ubuntu 24.04/26.04, Fedora) and all X11 desktops.
//! 3. Pure Wayland core `wl_data_device` fallback with a transient 1×1
//!    `xdg_toplevel` — covers XWayland-free GNOME Wayland sessions.
//!
//! Offers only `x-special/gnome-copied-files` and `text/uri-list` (never
//! `text/plain` / `UTF8_STRING`), retains `Arc<StagedClipboardDir>` across
//! repeated pastes, and releases it on replacement, `SelectionClear`/`Cancelled`,
//! or explicit [`clear_file_clipboard`] on process exit.

use crate::preview::StagedClipboardDir;
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fd::{AsFd, BorrowedFd, OwnedFd};
use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
use rustix::io::read as rustix_read;
use rustix::pipe::{pipe_with, PipeFlags};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_keyboard, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1, ext_data_control_manager_v1, ext_data_control_offer_v1,
    ext_data_control_source_v1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1, zwlr_data_control_manager_v1, zwlr_data_control_offer_v1,
    zwlr_data_control_source_v1,
};
use x11rb::connection::{Connection as X11Connection, RequestConnection};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, Property,
    SelectionNotifyEvent, WindowClass,
};
use x11rb::protocol::Event as X11Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

pub const MIME_GNOME_COPIED_FILES: &str = "x-special/gnome-copied-files";
pub const MIME_URI_LIST: &str = "text/uri-list";

const MAX_CONCURRENT_SEND_THREADS: usize = 16;
const SEND_POLL_TIMEOUT: Duration = Duration::from_millis(500);
const SEND_TOTAL_STALL_TIMEOUT: Duration = Duration::from_secs(30);
const LAYER3_FOCUS_TIMEOUT: Duration = Duration::from_millis(1500);
const X11_TIMESTAMP_TIMEOUT: Duration = Duration::from_millis(500);
const X11_INCR_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const X11_INCR_POLL_INTERVAL: Duration = Duration::from_secs(5);
const X11_INCR_MAX_CHUNK: usize = 256 * 1024;
const X11_INCR_MIN_CHUNK: usize = 4096;

static ACTIVE_SEND_THREADS: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_CLIPBOARD: Mutex<Option<ActiveClipboard>> = Mutex::new(None);
static CLIPBOARD_OP_LOCK: Mutex<()> = Mutex::new(());

struct ActiveClipboard {
    wake_tx: Option<OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

impl ActiveClipboard {
    fn stop(mut self) {
        if let Some(tx) = self.wake_tx.take() {
            let _ = rustix::io::write(tx.as_fd(), b"x");
            drop(tx);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ClipboardPayload {
    pub gnome: Arc<Vec<u8>>,
    pub uri_list: Arc<Vec<u8>>,
}

impl ClipboardPayload {
    pub fn from_paths(paths: &[PathBuf]) -> Result<Self, String> {
        if paths.is_empty() {
            return Err("No files staged for clipboard copy.".to_string());
        }
        let gnome = build_gnome_copied_files_payload(paths)?;
        let uri_list = build_uri_list_payload(paths)?;
        Ok(Self {
            gnome: Arc::new(gnome),
            uri_list: Arc::new(uri_list),
        })
    }

    pub fn for_mime(&self, mime: &str) -> Option<Arc<Vec<u8>>> {
        match mime {
            MIME_GNOME_COPIED_FILES => Some(Arc::clone(&self.gnome)),
            MIME_URI_LIST => Some(Arc::clone(&self.uri_list)),
            _ => None,
        }
    }
}

/// Encode an absolute Unix filesystem path as an RFC 3986 `file://` URI.
///
/// Preserves `/` and unreserved characters (`A-Z`, `a-z`, `0-9`, `-`, `.`, `_`, `~`);
/// percent-encodes all other UTF-8 / raw path bytes as uppercase `%XX`.
pub fn encode_file_uri(abs_path_bytes: &[u8]) -> Result<String, String> {
    if abs_path_bytes.is_empty() || abs_path_bytes[0] != b'/' {
        return Err("Clipboard file URI path must be absolute.".to_string());
    }
    let mut out = String::with_capacity("file://".len() + abs_path_bytes.len());
    out.push_str("file://");
    for &b in abs_path_bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    Ok(out)
}

/// Build the `x-special/gnome-copied-files` payload:
/// `copy\nfile:///abs/path1\nfile:///abs/path2`
pub fn build_gnome_copied_files_payload(paths: &[PathBuf]) -> Result<Vec<u8>, String> {
    if paths.is_empty() {
        return Err("No paths provided for gnome-copied-files payload.".to_string());
    }
    let mut out = String::from("copy");
    for path in paths {
        let uri = encode_file_uri(path.as_os_str().as_bytes())?;
        out.push('\n');
        out.push_str(&uri);
    }
    Ok(out.into_bytes())
}

/// Build the `text/uri-list` payload:
/// `file:///abs/path1\r\nfile:///abs/path2\r\n`
pub fn build_uri_list_payload(paths: &[PathBuf]) -> Result<Vec<u8>, String> {
    if paths.is_empty() {
        return Err("No paths provided for text/uri-list payload.".to_string());
    }
    let mut out = String::new();
    for path in paths {
        let uri = encode_file_uri(path.as_os_str().as_bytes())?;
        out.push_str(&uri);
        out.push_str("\r\n");
    }
    Ok(out.into_bytes())
}

fn non_empty_env(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
}

fn make_wake_pipe() -> Result<(OwnedFd, OwnedFd), String> {
    pipe_with(PipeFlags::NONBLOCK | PipeFlags::CLOEXEC)
        .map_err(|e| format!("Failed to create clipboard wakeup pipe: {e}"))
}

fn wake_signaled(fd: BorrowedFd<'_>) -> bool {
    let mut buf = [0u8; 64];
    match rustix_read(fd, &mut buf) {
        Ok(0) => true, // Writer closed
        Ok(_) => true, // Byte received
        Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => false,
        Err(_) => true,
    }
}

fn to_timespec(duration: Duration) -> Timespec {
    Timespec {
        tv_sec: duration.as_secs() as i64,
        tv_nsec: duration.subsec_nanos() as i64,
    }
}

/// Poll `target` and `wake_rx` simultaneously.
/// Returns `Ok((target_ready, wake_ready))`.
fn poll_with_wake(
    target: BorrowedFd<'_>,
    wake_rx: BorrowedFd<'_>,
    timeout: Option<Duration>,
) -> io::Result<(bool, bool)> {
    let mut fds = [
        PollFd::new(&target, PollFlags::IN),
        PollFd::new(&wake_rx, PollFlags::IN),
    ];
    let ts = timeout.map(to_timespec);
    loop {
        match poll(&mut fds, ts.as_ref()) {
            Ok(_) => {
                let target_rev = fds[0].revents();
                let wake_rev = fds[1].revents();
                let target_ready = target_rev
                    .intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL);
                let wake_ready = wake_rev
                    .intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL);
                return Ok((target_ready, wake_ready));
            }
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => return Err(io::Error::from_raw_os_error(err.raw_os_error())),
        }
    }
}

fn write_payload_to_fd(fd: OwnedFd, data: Arc<Vec<u8>>) {
    // Switch pipe fd to non-blocking so a stalled receiver cannot hang forever.
    if let Ok(flags) = fcntl_getfl(fd.as_fd()) {
        let _ = fcntl_setfl(fd.as_fd(), flags | OFlags::NONBLOCK);
    }
    let mut file = File::from(fd);
    let mut written = 0usize;
    let mut last_progress = Instant::now();

    while written < data.len() {
        match file.write(&data[written..]) {
            Ok(0) => break,
            Ok(n) => {
                written += n;
                last_progress = Instant::now();
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => break,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if last_progress.elapsed() >= SEND_TOTAL_STALL_TIMEOUT {
                    break;
                }
                let fd_ref = file.as_fd();
                let mut fds = [PollFd::new(&fd_ref, PollFlags::OUT)];
                let ts = to_timespec(SEND_POLL_TIMEOUT);
                match poll(&mut fds, Some(&ts)) {
                    Ok(_) => {
                        if fds[0]
                            .revents()
                            .intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL)
                        {
                            break;
                        }
                    }
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(_) => break,
                }
            }
            Err(_) => break,
        }
    }
    let _ = file.flush();
}

struct SendThreadGuard;
impl Drop for SendThreadGuard {
    fn drop(&mut self) {
        ACTIVE_SEND_THREADS.fetch_sub(1, Ordering::Relaxed);
    }
}

fn spawn_pipe_writer(fd: OwnedFd, data: Arc<Vec<u8>>) {
    let cur = ACTIVE_SEND_THREADS.fetch_add(1, Ordering::Relaxed);
    if cur >= MAX_CONCURRENT_SEND_THREADS {
        ACTIVE_SEND_THREADS.fetch_sub(1, Ordering::Relaxed);
        // Drop `fd` cleanly so receiver sees EOF rather than hanging.
        drop(fd);
        return;
    }
    let res = thread::Builder::new()
        .name("ziplyn-clip-tx".to_string())
        .spawn(move || {
            let _guard = SendThreadGuard;
            write_payload_to_fd(fd, data);
        });
    if res.is_err() {
        ACTIVE_SEND_THREADS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Publish `staged` to the system clipboard using the 3-layer Linux backend.
///
/// On success, the backend holds `staged` until replaced, overwritten by
/// another application, or cleared via [`clear_file_clipboard`].
/// On failure, no active selection is replaced and `staged` is dropped by caller.
pub fn copy_files_to_clipboard(staged: Arc<StagedClipboardDir>) -> Result<(), String> {
    let _op_guard = CLIPBOARD_OP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let payload = ClipboardPayload::from_paths(staged.files())?;

    let has_wayland = non_empty_env("WAYLAND_DISPLAY");
    let has_x11 = non_empty_env("DISPLAY");
    let mut errors = Vec::new();

    // Layer 1: Native Wayland data-control (ext / zwlr)
    if has_wayland {
        match start_layer1_data_control(Arc::clone(&staged), payload.clone()) {
            Ok(active) => {
                replace_active(active);
                return Ok(());
            }
            Err(err) => errors.push(format!("wayland data-control: {err}")),
        }
    }

    // Layer 2: In-process x11rb CLIPBOARD selection owner (XWayland bridge + X11)
    if has_x11 {
        match start_layer2_x11(Arc::clone(&staged), payload.clone()) {
            Ok(active) => {
                replace_active(active);
                return Ok(());
            }
            Err(err) => errors.push(format!("x11 clipboard: {err}")),
        }
    }

    // Layer 3: Pure Wayland wl_data_device fallback (no data-control, no XWayland)
    if has_wayland {
        match start_layer3_wl_data_device(staged, payload) {
            Ok(active) => {
                replace_active(active);
                return Ok(());
            }
            Err(err) => errors.push(format!("wayland wl_data_device: {err}")),
        }
    }

    if errors.is_empty() {
        Err(
            "No Wayland or X11 display session detected (WAYLAND_DISPLAY and DISPLAY are unset)."
                .to_string(),
        )
    } else {
        Err(errors.join("; "))
    }
}

fn replace_active(new_active: ActiveClipboard) {
    let old = ACTIVE_CLIPBOARD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(new_active);
    if let Some(prev) = old {
        prev.stop();
    }
}

/// Immediately release any active file clipboard selection and delete its
/// temporary staging directory synchronously.
pub fn clear_file_clipboard() {
    let _op_guard = CLIPBOARD_OP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let old = ACTIVE_CLIPBOARD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(prev) = old {
        prev.stop();
    }
}

// ============================================================================
// Layer 1: Native Wayland ext_data_control_v1 / zwlr_data_control_v1
// ============================================================================

struct DataControlState {
    payload: ClipboardPayload,
    seat: Option<wl_seat::WlSeat>,
    ext_mgr: Option<ext_data_control_manager_v1::ExtDataControlManagerV1>,
    wlr_mgr: Option<zwlr_data_control_manager_v1::ZwlrDataControlManagerV1>,
    ext_pending_offers: Vec<ext_data_control_offer_v1::ExtDataControlOfferV1>,
    wlr_pending_offers: Vec<zwlr_data_control_offer_v1::ZwlrDataControlOfferV1>,
    cancelled: bool,
}

impl Drop for DataControlState {
    fn drop(&mut self) {
        for offer in self.ext_pending_offers.drain(..) {
            offer.destroy();
        }
        for offer in self.wlr_pending_offers.drain(..) {
            offer.destroy();
        }
    }
}

impl DataControlState {
    fn handle_send(&self, mime_type: &str, fd: OwnedFd) {
        if let Some(data) = self.payload.for_mime(mime_type) {
            spawn_pipe_writer(fd, data);
        } else {
            drop(fd);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for DataControlState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "ext_data_control_manager_v1" if state.ext_mgr.is_none() => {
                    state.ext_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwlr_data_control_manager_v1" if state.wlr_mgr.is_none() => {
                    state.wlr_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for DataControlState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_data_control_manager_v1::ExtDataControlManagerV1, ()> for DataControlState {
    fn event(
        _: &mut Self,
        _: &ext_data_control_manager_v1::ExtDataControlManagerV1,
        _: ext_data_control_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_data_control_device_v1::ExtDataControlDeviceV1, ()> for DataControlState {
    fn event(
        state: &mut Self,
        _: &ext_data_control_device_v1::ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::DataOffer { id } => {
                state.ext_pending_offers.push(id);
            }
            ext_data_control_device_v1::Event::Selection { id: Some(offer) }
            | ext_data_control_device_v1::Event::PrimarySelection { id: Some(offer) } => {
                state.ext_pending_offers.retain(|p| p != &offer);
                offer.destroy();
            }
            ext_data_control_device_v1::Event::Finished => {
                state.cancelled = true;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(DataControlState, ext_data_control_device_v1::ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ext_data_control_offer_v1::ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ext_data_control_offer_v1::ExtDataControlOfferV1, ()> for DataControlState {
    fn event(
        _: &mut Self,
        _: &ext_data_control_offer_v1::ExtDataControlOfferV1,
        _: ext_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_data_control_source_v1::ExtDataControlSourceV1, ()> for DataControlState {
    fn event(
        state: &mut Self,
        _: &ext_data_control_source_v1::ExtDataControlSourceV1,
        event: ext_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                state.handle_send(&mime_type, fd);
            }
            ext_data_control_source_v1::Event::Cancelled => {
                state.cancelled = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<zwlr_data_control_manager_v1::ZwlrDataControlManagerV1, ()> for DataControlState {
    fn event(
        _: &mut Self,
        _: &zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
        _: zwlr_data_control_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_data_control_device_v1::ZwlrDataControlDeviceV1, ()> for DataControlState {
    fn event(
        state: &mut Self,
        _: &zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::DataOffer { id } => {
                state.wlr_pending_offers.push(id);
            }
            zwlr_data_control_device_v1::Event::Selection { id: Some(offer) }
            | zwlr_data_control_device_v1::Event::PrimarySelection { id: Some(offer) } => {
                state.wlr_pending_offers.retain(|p| p != &offer);
                offer.destroy();
            }
            zwlr_data_control_device_v1::Event::Finished => {
                state.cancelled = true;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(DataControlState, zwlr_data_control_device_v1::ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, ()),
    ]);
}

impl Dispatch<zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, ()> for DataControlState {
    fn event(
        _: &mut Self,
        _: &zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
        _: zwlr_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_data_control_source_v1::ZwlrDataControlSourceV1, ()> for DataControlState {
    fn event(
        state: &mut Self,
        _: &zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
        event: zwlr_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_source_v1::Event::Send { mime_type, fd } => {
                state.handle_send(&mime_type, fd);
            }
            zwlr_data_control_source_v1::Event::Cancelled => {
                state.cancelled = true;
            }
            _ => {}
        }
    }
}

fn start_layer1_data_control(
    staged: Arc<StagedClipboardDir>,
    payload: ClipboardPayload,
) -> Result<ActiveClipboard, String> {
    let (wake_rx, wake_tx) = make_wake_pipe()?;
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);

    let handle = thread::Builder::new()
        .name("ziplyn-clip-wl-dc".to_string())
        .spawn(move || {
            let conn = match Connection::connect_to_env() {
                Ok(c) => c,
                Err(e) => {
                    let _ = ready_tx.send(Err(e.to_string()));
                    return;
                }
            };
            let mut eq = conn.new_event_queue::<DataControlState>();
            let qh = eq.handle();
            let _registry = conn.display().get_registry(&qh, ());

            let mut state = DataControlState {
                payload,
                seat: None,
                ext_mgr: None,
                wlr_mgr: None,
                ext_pending_offers: Vec::new(),
                wlr_pending_offers: Vec::new(),
                cancelled: false,
            };

            if let Err(e) = eq.roundtrip(&mut state) {
                let _ = ready_tx.send(Err(e.to_string()));
                return;
            }

            let Some(seat) = state.seat.clone() else {
                let _ = ready_tx.send(Err("no wl_seat global advertised".to_string()));
                return;
            };

            // Keep protocol proxies alive for the duration of ownership.
            let _ext_keep;
            let _wlr_keep;
            if let Some(ext_mgr) = state.ext_mgr.clone() {
                let dev = ext_mgr.get_data_device(&seat, &qh, ());
                let src = ext_mgr.create_data_source(&qh, ());
                src.offer(MIME_GNOME_COPIED_FILES.to_string());
                src.offer(MIME_URI_LIST.to_string());
                dev.set_selection(Some(&src));
                _ext_keep = Some((dev, src));
                _wlr_keep = None;
            } else if let Some(wlr_mgr) = state.wlr_mgr.clone() {
                let dev = wlr_mgr.get_data_device(&seat, &qh, ());
                let src = wlr_mgr.create_data_source(&qh, ());
                src.offer(MIME_GNOME_COPIED_FILES.to_string());
                src.offer(MIME_URI_LIST.to_string());
                dev.set_selection(Some(&src));
                _ext_keep = None;
                _wlr_keep = Some((dev, src));
            } else {
                let _ = ready_tx.send(Err(
                    "neither ext_data_control_manager_v1 nor zwlr_data_control_manager_v1 available"
                        .to_string(),
                ));
                return;
            }

            if let Err(e) = eq.roundtrip(&mut state) {
                let _ = ready_tx.send(Err(e.to_string()));
                return;
            }
            if state.cancelled {
                let _ = ready_tx.send(Err(
                    "data-control selection was immediately cancelled".to_string()
                ));
                return;
            }

            let _ = ready_tx.send(Ok(()));

            loop {
                if eq.dispatch_pending(&mut state).is_err() || state.cancelled {
                    break;
                }
                if conn.flush().is_err() {
                    break;
                }
                if let Some(guard) = eq.prepare_read() {
                    let fd = guard.connection_fd();
                    match poll_with_wake(fd, wake_rx.as_fd(), None) {
                        Ok((target_ready, wake_ready)) => {
                            if wake_ready && wake_signaled(wake_rx.as_fd()) {
                                drop(guard);
                                break;
                            }
                            if target_ready {
                                match guard.read() {
                                    Ok(_) => {}
                                    Err(wayland_client::backend::WaylandError::Io(e))
                                        if e.kind() == io::ErrorKind::WouldBlock => {}
                                    Err(_) => break,
                                }
                            } else {
                                drop(guard);
                            }
                        }
                        Err(_) => {
                            drop(guard);
                            break;
                        }
                    }
                }
            }

            drop(staged);
        })
        .map_err(|e| format!("Failed to spawn Wayland data-control thread: {e}"))?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(ActiveClipboard {
            wake_tx: Some(wake_tx),
            thread: Some(handle),
        }),
        Ok(Err(err)) => {
            let _ = handle.join();
            Err(err)
        }
        Err(_) => {
            let _ = handle.join();
            Err("Wayland data-control thread exited unexpectedly".to_string())
        }
    }
}

// ============================================================================
// Layer 2: In-process x11rb X11 CLIPBOARD Selection Owner (with ICCCM INCR)
// ============================================================================

struct IncrTransfer {
    target: u32,
    payload: Arc<Vec<u8>>,
    offset: usize,
    chunk_size: usize,
    last_activity: Instant,
}

fn x11_intern(conn: &RustConnection, name: &str) -> Result<u32, String> {
    conn.intern_atom(false, name.as_bytes())
        .map_err(|e| e.to_string())?
        .reply()
        .map(|r| r.atom)
        .map_err(|e| e.to_string())
}

fn x11_acquire_timestamp(conn: &RustConnection, window: u32, timestamp_atom: u32) -> u32 {
    if conn
        .change_property8(
            x11rb::protocol::xproto::PropMode::APPEND,
            window,
            timestamp_atom,
            AtomEnum::STRING,
            &[],
        )
        .is_err()
        || conn.flush().is_err()
    {
        return x11rb::CURRENT_TIME;
    }

    let deadline = Instant::now() + X11_TIMESTAMP_TIMEOUT;
    loop {
        while let Ok(Some(ev)) = conn.poll_for_event() {
            if let X11Event::PropertyNotify(pn) = ev {
                if pn.window == window && pn.atom == timestamp_atom {
                    return pn.time;
                }
            }
        }
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return x11rb::CURRENT_TIME;
        };
        let Ok(stream_fd) = std::result::Result::<_, ()>::Ok(conn.stream().as_fd()) else {
            return x11rb::CURRENT_TIME;
        };
        let mut fds = [PollFd::new(&stream_fd, PollFlags::IN)];
        let ts = to_timespec(rem);
        match poll(&mut fds, Some(&ts)) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return x11rb::CURRENT_TIME,
        }
    }
}

fn start_layer2_x11(
    staged: Arc<StagedClipboardDir>,
    payload: ClipboardPayload,
) -> Result<ActiveClipboard, String> {
    let (wake_rx, wake_tx) = make_wake_pipe()?;
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);

    let handle = thread::Builder::new()
        .name("ziplyn-clip-x11".to_string())
        .spawn(move || {
            let (conn, screen_num) = match RustConnection::connect(None) {
                Ok(c) => c,
                Err(e) => {
                    let _ = ready_tx.send(Err(e.to_string()));
                    return;
                }
            };
            let screen = &conn.setup().roots[screen_num];
            let root = screen.root;

            let (clipboard_atom, targets_atom, timestamp_atom, incr_atom, gnome_atom, uri_atom) =
                match (
                    x11_intern(&conn, "CLIPBOARD"),
                    x11_intern(&conn, "TARGETS"),
                    x11_intern(&conn, "TIMESTAMP"),
                    x11_intern(&conn, "INCR"),
                    x11_intern(&conn, MIME_GNOME_COPIED_FILES),
                    x11_intern(&conn, MIME_URI_LIST),
                ) {
                    (Ok(a), Ok(b), Ok(c), Ok(d), Ok(e), Ok(f)) => (a, b, c, d, e, f),
                    _ => {
                        let _ =
                            ready_tx.send(Err("failed to intern X11 clipboard atoms".to_string()));
                        return;
                    }
                };

            let window = match conn.generate_id() {
                Ok(id) => id,
                Err(e) => {
                    let _ = ready_tx.send(Err(e.to_string()));
                    return;
                }
            };

            let win_aux = x11rb::protocol::xproto::CreateWindowAux::new()
                .event_mask(EventMask::PROPERTY_CHANGE);
            if let Err(e) = conn
                .create_window(
                    x11rb::COPY_DEPTH_FROM_PARENT,
                    window,
                    root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::INPUT_ONLY,
                    x11rb::COPY_FROM_PARENT,
                    &win_aux,
                )
                .map_err(|e| e.to_string())
                .and_then(|c| c.check().map_err(|e| e.to_string()))
            {
                let _ = ready_tx.send(Err(format!("failed to create hidden X11 window: {e}")));
                return;
            }

            let acquisition_time = x11_acquire_timestamp(&conn, window, timestamp_atom);

            if let Err(e) = conn
                .set_selection_owner(window, clipboard_atom, acquisition_time)
                .and_then(|_| conn.flush())
            {
                let _ = conn.destroy_window(window);
                let _ = ready_tx.send(Err(format!("set_selection_owner failed: {e}")));
                return;
            }

            let owner = conn
                .get_selection_owner(clipboard_atom)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| r.owner);
            if owner != Some(window) {
                let _ = conn.destroy_window(window);
                let _ = ready_tx.send(Err("failed to acquire X11 CLIPBOARD ownership".to_string()));
                return;
            }

            let max_req = conn.maximum_request_bytes();
            let chunk_size = max_req
                .saturating_sub(1024)
                .clamp(X11_INCR_MIN_CHUNK, X11_INCR_MAX_CHUNK);

            let _ = ready_tx.send(Ok(()));

            let mut incrs: HashMap<(u32, u32), IncrTransfer> = HashMap::new();
            let mut keep_running = true;

            while keep_running {
                loop {
                    let event = match conn.poll_for_event() {
                        Ok(Some(ev)) => ev,
                        Ok(None) => break,
                        Err(_) => {
                            keep_running = false;
                            break;
                        }
                    };
                    match event {
                        X11Event::SelectionClear(sc) => {
                            if sc.selection == clipboard_atom {
                                keep_running = false;
                                break;
                            }
                        }
                        X11Event::SelectionRequest(req) => {
                            if req.selection != clipboard_atom {
                                continue;
                            }
                            let prop = if req.property == x11rb::NONE {
                                req.target
                            } else {
                                req.property
                            };
                            let mut notify_prop = prop;

                            if req.target == targets_atom {
                                let offered = [targets_atom, timestamp_atom, gnome_atom, uri_atom];
                                let _ = conn.change_property32(
                                    x11rb::protocol::xproto::PropMode::REPLACE,
                                    req.requestor,
                                    prop,
                                    AtomEnum::ATOM,
                                    &offered,
                                );
                            } else if req.target == timestamp_atom {
                                let _ = conn.change_property32(
                                    x11rb::protocol::xproto::PropMode::REPLACE,
                                    req.requestor,
                                    prop,
                                    AtomEnum::INTEGER,
                                    &[acquisition_time],
                                );
                            } else if req.target == gnome_atom || req.target == uri_atom {
                                let data = if req.target == gnome_atom {
                                    Arc::clone(&payload.gnome)
                                } else {
                                    Arc::clone(&payload.uri_list)
                                };
                                if data.len() <= chunk_size {
                                    let _ = conn.change_property8(
                                        x11rb::protocol::xproto::PropMode::REPLACE,
                                        req.requestor,
                                        prop,
                                        req.target,
                                        &data,
                                    );
                                } else {
                                    let _ = conn.change_window_attributes(
                                        req.requestor,
                                        &ChangeWindowAttributesAux::new()
                                            .event_mask(EventMask::PROPERTY_CHANGE),
                                    );
                                    let size_hint = data.len().min(u32::MAX as usize) as u32;
                                    let _ = conn.change_property32(
                                        x11rb::protocol::xproto::PropMode::REPLACE,
                                        req.requestor,
                                        prop,
                                        incr_atom,
                                        &[size_hint],
                                    );
                                    incrs.insert(
                                        (req.requestor, prop),
                                        IncrTransfer {
                                            target: req.target,
                                            payload: data,
                                            offset: 0,
                                            chunk_size,
                                            last_activity: Instant::now(),
                                        },
                                    );
                                }
                            } else {
                                // Explicitly reject unsupported targets (including text/plain & UTF8_STRING).
                                notify_prop = x11rb::NONE;
                            }

                            let notify = SelectionNotifyEvent {
                                response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
                                sequence: 0,
                                time: req.time,
                                requestor: req.requestor,
                                selection: req.selection,
                                target: req.target,
                                property: notify_prop,
                            };
                            let _ =
                                conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
                            let _ = conn.flush();
                        }
                        X11Event::PropertyNotify(pn) => {
                            if pn.state != Property::DELETE {
                                continue;
                            }
                            let key = (pn.window, pn.atom);
                            if let Some(tx) = incrs.get_mut(&key) {
                                tx.last_activity = Instant::now();
                                if tx.offset < tx.payload.len() {
                                    let end = (tx.offset + tx.chunk_size).min(tx.payload.len());
                                    let _ = conn.change_property8(
                                        x11rb::protocol::xproto::PropMode::REPLACE,
                                        pn.window,
                                        pn.atom,
                                        tx.target,
                                        &tx.payload[tx.offset..end],
                                    );
                                    tx.offset = end;
                                    let _ = conn.flush();
                                } else {
                                    let _ = conn.change_property8(
                                        x11rb::protocol::xproto::PropMode::REPLACE,
                                        pn.window,
                                        pn.atom,
                                        tx.target,
                                        &[],
                                    );
                                    let _ = conn.flush();
                                    incrs.remove(&key);
                                }
                            }
                        }
                        _ => {}
                    }
                }

                if !keep_running {
                    break;
                }

                if !incrs.is_empty() {
                    incrs.retain(|_, tx| tx.last_activity.elapsed() < X11_INCR_IDLE_TIMEOUT);
                }
                if conn.flush().is_err() {
                    break;
                }

                let timeout = if incrs.is_empty() {
                    None
                } else {
                    Some(X11_INCR_POLL_INTERVAL)
                };
                match poll_with_wake(conn.stream().as_fd(), wake_rx.as_fd(), timeout) {
                    Ok((_, wake_ready)) => {
                        if wake_ready && wake_signaled(wake_rx.as_fd()) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }

            incrs.clear();
            drop(staged);
            let _ = conn.destroy_window(window);
            let _ = conn.flush();
        })
        .map_err(|e| format!("Failed to spawn X11 clipboard thread: {e}"))?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(ActiveClipboard {
            wake_tx: Some(wake_tx),
            thread: Some(handle),
        }),
        Ok(Err(err)) => {
            let _ = handle.join();
            Err(err)
        }
        Err(_) => {
            let _ = handle.join();
            Err("X11 clipboard thread exited unexpectedly".to_string())
        }
    }
}

// ============================================================================
// Layer 3: Pure Wayland wl_data_device fallback (no data-control, no XWayland)
// ============================================================================

struct WlCoreState {
    payload: ClipboardPayload,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    data_mgr: Option<wl_data_device_manager::WlDataDeviceManager>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    buffer: Option<wl_buffer::WlBuffer>,
    surface: Option<wl_surface::WlSurface>,
    pending_offers: Vec<wl_data_offer::WlDataOffer>,
    keyboard_enter_serial: Option<u32>,
    cancelled: bool,
}

impl Drop for WlCoreState {
    fn drop(&mut self) {
        for offer in self.pending_offers.drain(..) {
            offer.destroy();
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for WlCoreState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_shm" if state.shm.is_none() => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" if state.wm_base.is_none() => {
                    state.wm_base = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "wl_data_device_manager" if state.data_mgr.is_none() => {
                    state.data_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for WlCoreState {
    fn event(
        _: &mut Self,
        _: &wl_compositor::WlCompositor,
        _: wl_compositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm::WlShm, ()> for WlCoreState {
    fn event(
        _: &mut Self,
        _: &wl_shm::WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, ()> for WlCoreState {
    fn event(
        _: &mut Self,
        _: &wl_shm_pool::WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for WlCoreState {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for WlCoreState {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        _: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for WlCoreState {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for WlCoreState {
    fn event(
        state: &mut Self,
        xdg_surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            if let (Some(surface), Some(buffer)) = (&state.surface, &state.buffer) {
                surface.attach(Some(buffer), 0, 0);
                surface.damage(0, 0, 1, 1);
                surface.commit();
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for WlCoreState {
    fn event(
        _: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        _: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WlCoreState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WlCoreState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Enter { serial, .. } = event {
            if state.keyboard_enter_serial.is_none() {
                state.keyboard_enter_serial = Some(serial);
            }
        }
    }
}

impl Dispatch<wl_data_device_manager::WlDataDeviceManager, ()> for WlCoreState {
    fn event(
        _: &mut Self,
        _: &wl_data_device_manager::WlDataDeviceManager,
        _: wl_data_device_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for WlCoreState {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { id } => {
                state.pending_offers.push(id);
            }
            wl_data_device::Event::Selection { id: Some(offer) }
            | wl_data_device::Event::Enter {
                id: Some(offer), ..
            } => {
                state.pending_offers.retain(|p| p != &offer);
                offer.destroy();
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(WlCoreState, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, ()> for WlCoreState {
    fn event(
        _: &mut Self,
        _: &wl_data_offer::WlDataOffer,
        _: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_data_source::WlDataSource, ()> for WlCoreState {
    fn event(
        state: &mut Self,
        _: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                if let Some(data) = state.payload.for_mime(&mime_type) {
                    spawn_pipe_writer(fd, data);
                } else {
                    drop(fd);
                }
            }
            wl_data_source::Event::Cancelled => {
                state.cancelled = true;
            }
            _ => {}
        }
    }
}

fn start_layer3_wl_data_device(
    staged: Arc<StagedClipboardDir>,
    payload: ClipboardPayload,
) -> Result<ActiveClipboard, String> {
    let (wake_rx, wake_tx) = make_wake_pipe()?;
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);

    let handle = thread::Builder::new()
        .name("ziplyn-clip-wl-core".to_string())
        .spawn(move || {
            let conn = match Connection::connect_to_env() {
                Ok(c) => c,
                Err(e) => {
                    let _ = ready_tx.send(Err(e.to_string()));
                    return;
                }
            };
            let mut eq = conn.new_event_queue::<WlCoreState>();
            let qh = eq.handle();
            let _registry = conn.display().get_registry(&qh, ());

            let mut state = WlCoreState {
                payload,
                compositor: None,
                shm: None,
                wm_base: None,
                seat: None,
                data_mgr: None,
                keyboard: None,
                buffer: None,
                surface: None,
                pending_offers: Vec::new(),
                keyboard_enter_serial: None,
                cancelled: false,
            };

            if let Err(e) = eq.roundtrip(&mut state) {
                let _ = ready_tx.send(Err(e.to_string()));
                return;
            }

            let (Some(compositor), Some(shm), Some(wm_base), Some(seat), Some(data_mgr)) = (
                state.compositor.clone(),
                state.shm.clone(),
                state.wm_base.clone(),
                state.seat.clone(),
                state.data_mgr.clone(),
            ) else {
                let _ = ready_tx.send(Err(
                    "missing required core Wayland globals for wl_data_device".to_string(),
                ));
                return;
            };

            // Pre-bind wl_data_device and roundtrip so wl_seat::Capabilities (and thus
            // wl_keyboard) are processed before mapping the transient xdg_toplevel.
            let device = data_mgr.get_data_device(&seat, &qh, ());
            if let Err(e) = eq.roundtrip(&mut state) {
                let _ = ready_tx.send(Err(e.to_string()));
                return;
            }

            // Create a 1x1 transparent ARGB8888 wl_shm buffer via tempfile (zero unsafe).
            let mut shm_file = match tempfile::tempfile() {
                Ok(f) => f,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("wl_shm tempfile failed: {e}")));
                    return;
                }
            };
            if let Err(e) = shm_file.write_all(&[0u8; 4]).and_then(|_| shm_file.flush()) {
                let _ = ready_tx.send(Err(format!("wl_shm write failed: {e}")));
                return;
            }
            let pool = shm.create_pool(shm_file.as_fd(), 4, &qh, ());
            let buffer = pool.create_buffer(0, 1, 1, 4, wl_shm::Format::Argb8888, &qh, ());
            let surface = compositor.create_surface(&qh, ());
            let xdg_surf = wm_base.get_xdg_surface(&surface, &qh, ());
            let toplevel = xdg_surf.get_toplevel(&qh, ());
            toplevel.set_title("ziplyn-clipboard".to_string());
            state.buffer = Some(buffer.clone());
            state.surface = Some(surface.clone());
            surface.commit();

            let deadline = Instant::now() + LAYER3_FOCUS_TIMEOUT;
            while state.keyboard_enter_serial.is_none() {
                if eq.dispatch_pending(&mut state).is_err() || conn.flush().is_err() {
                    let _ =
                        ready_tx.send(Err("Wayland connection closed before focus".to_string()));
                    return;
                }
                if state.keyboard_enter_serial.is_some() {
                    break;
                }
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    toplevel.destroy();
                    xdg_surf.destroy();
                    surface.destroy();
                    buffer.destroy();
                    pool.destroy();
                    if let Some(kb) = state.keyboard.take() {
                        if wayland_client::Proxy::version(&kb) >= 3 {
                            kb.release();
                        }
                    }
                    let _ = conn.flush();
                    let _ = ready_tx.send(Err(
                        "timed out waiting for Wayland keyboard focus to set clipboard selection"
                            .to_string(),
                    ));
                    return;
                };
                if let Some(guard) = eq.prepare_read() {
                    match poll_with_wake(guard.connection_fd(), wake_rx.as_fd(), Some(rem)) {
                        Ok((target_ready, wake_ready)) => {
                            if wake_ready && wake_signaled(wake_rx.as_fd()) {
                                drop(guard);
                                let _ =
                                    ready_tx.send(Err("clipboard operation cancelled".to_string()));
                                return;
                            }
                            if target_ready {
                                match guard.read() {
                                    Ok(_) => {}
                                    Err(wayland_client::backend::WaylandError::Io(e))
                                        if e.kind() == io::ErrorKind::WouldBlock => {}
                                    Err(e) => {
                                        let _ = ready_tx.send(Err(e.to_string()));
                                        return;
                                    }
                                }
                            } else {
                                drop(guard);
                            }
                        }
                        Err(e) => {
                            drop(guard);
                            let _ = ready_tx.send(Err(e.to_string()));
                            return;
                        }
                    }
                }
            }

            let serial = state.keyboard_enter_serial.unwrap();
            let source = data_mgr.create_data_source(&qh, ());
            source.offer(MIME_GNOME_COPIED_FILES.to_string());
            source.offer(MIME_URI_LIST.to_string());
            device.set_selection(Some(&source), serial);

            if let Err(e) = eq.roundtrip(&mut state) {
                let _ = ready_tx.send(Err(e.to_string()));
                return;
            }
            if state.cancelled {
                let _ = ready_tx.send(Err(
                    "wl_data_device selection was immediately cancelled".to_string()
                ));
                return;
            }

            // Immediately tear down the transient surface while keeping the data source alive.
            state.surface = None;
            state.buffer = None;
            toplevel.destroy();
            xdg_surf.destroy();
            surface.destroy();
            buffer.destroy();
            pool.destroy();
            if let Some(kb) = state.keyboard.take() {
                if wayland_client::Proxy::version(&kb) >= 3 {
                    kb.release();
                }
            }
            drop(shm_file);
            let _ = conn.flush();

            let _ = ready_tx.send(Ok(()));

            loop {
                if eq.dispatch_pending(&mut state).is_err() || state.cancelled {
                    break;
                }
                if conn.flush().is_err() {
                    break;
                }
                if let Some(guard) = eq.prepare_read() {
                    let fd = guard.connection_fd();
                    match poll_with_wake(fd, wake_rx.as_fd(), None) {
                        Ok((target_ready, wake_ready)) => {
                            if wake_ready && wake_signaled(wake_rx.as_fd()) {
                                drop(guard);
                                break;
                            }
                            if target_ready {
                                match guard.read() {
                                    Ok(_) => {}
                                    Err(wayland_client::backend::WaylandError::Io(e))
                                        if e.kind() == io::ErrorKind::WouldBlock => {}
                                    Err(_) => break,
                                }
                            } else {
                                drop(guard);
                            }
                        }
                        Err(_) => {
                            drop(guard);
                            break;
                        }
                    }
                }
            }

            drop(source);
            drop(device);
            drop(staged);
        })
        .map_err(|e| format!("Failed to spawn Wayland wl_data_device thread: {e}"))?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(ActiveClipboard {
            wake_tx: Some(wake_tx),
            thread: Some(handle),
        }),
        Ok(Err(err)) => {
            let _ = handle.join();
            Err(err)
        }
        Err(_) => {
            let _ = handle.join();
            Err("Wayland wl_data_device thread exited unexpectedly".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn file_uri_percent_encoding_handles_ascii_utf8_and_reserved_chars() {
        assert_eq!(encode_file_uri(b"/tmp/a.txt").unwrap(), "file:///tmp/a.txt");
        assert_eq!(
            encode_file_uri(b"/tmp/unreserved-_.~AZ09/file").unwrap(),
            "file:///tmp/unreserved-_.~AZ09/file"
        );
        assert_eq!(
            encode_file_uri("/tmp/中文 文件#1%&?(a)[b].txt".as_bytes()).unwrap(),
            "file:///tmp/%E4%B8%AD%E6%96%87%20%E6%96%87%E4%BB%B6%231%25%26%3F%28a%29%5Bb%5D.txt"
        );
        assert!(encode_file_uri(b"relative/path.txt").is_err());
        assert!(encode_file_uri(b"").is_err());
    }

    #[test]
    fn gnome_copied_files_and_uri_list_payloads_match_spec() {
        let paths = vec![
            PathBuf::from("/tmp/ziplyn-copy-1/hello world.txt"),
            PathBuf::from("/tmp/ziplyn-copy-1/中文#1.txt"),
        ];
        let gnome = build_gnome_copied_files_payload(&paths).unwrap();
        assert_eq!(
            String::from_utf8(gnome).unwrap(),
            "copy\nfile:///tmp/ziplyn-copy-1/hello%20world.txt\nfile:///tmp/ziplyn-copy-1/%E4%B8%AD%E6%96%87%231.txt"
        );

        let uri_list = build_uri_list_payload(&paths).unwrap();
        assert_eq!(
            String::from_utf8(uri_list).unwrap(),
            "file:///tmp/ziplyn-copy-1/hello%20world.txt\r\nfile:///tmp/ziplyn-copy-1/%E4%B8%AD%E6%96%87%231.txt\r\n"
        );

        let payload = ClipboardPayload::from_paths(&paths).unwrap();
        assert!(payload.for_mime(MIME_GNOME_COPIED_FILES).is_some());
        assert!(payload.for_mime(MIME_URI_LIST).is_some());
        assert!(payload.for_mime("text/plain").is_none());
        assert!(payload.for_mime("UTF8_STRING").is_none());
        assert!(payload.for_mime("STRING").is_none());
    }

    #[test]
    fn pipe_writer_supports_large_repeated_sends_and_broken_pipe() {
        let big = Arc::new(vec![b'Z'; 200 * 1024]);
        for _ in 0..3 {
            let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).unwrap();
            spawn_pipe_writer(write_fd, Arc::clone(&big));
            let mut reader = File::from(read_fd);
            let mut received = Vec::new();
            reader.read_to_end(&mut received).unwrap();
            assert_eq!(received.len(), big.len());
            assert_eq!(received[0], b'Z');
        }

        // Closed reader must not panic or trigger SIGPIPE.
        let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).unwrap();
        drop(read_fd);
        write_payload_to_fd(write_fd, Arc::clone(&big));
    }

    #[test]
    fn replace_and_clear_file_clipboard_delete_previous_temp_dirs_synchronously() {
        use std::io::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("life.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            w.start_file("a.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"first").unwrap();
            w.start_file("b.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"second").unwrap();
            w.finish().unwrap();
        }

        let spawn_holder = |staged: Arc<StagedClipboardDir>| -> ActiveClipboard {
            let (wake_rx, wake_tx) = make_wake_pipe().unwrap();
            let handle = thread::spawn(move || {
                loop {
                    let mut fds = [PollFd::new(&wake_rx, PollFlags::IN)];
                    if poll(&mut fds, None).is_ok() && wake_signaled(wake_rx.as_fd()) {
                        break;
                    }
                }
                drop(staged);
            });
            ActiveClipboard {
                wake_tx: Some(wake_tx),
                thread: Some(handle),
            }
        };

        let s1 = Arc::new(
            StagedClipboardDir::extract_entries(&archive, &["a.txt".into()], None, None, None)
                .unwrap(),
        );
        let p1 = s1.temp_dir().to_path_buf();
        assert!(p1.exists());
        replace_active(spawn_holder(s1));
        assert!(p1.exists(), "first staging dir stays alive while active");

        // Replacing clipboard deletes the first staging dir immediately.
        let s2 = Arc::new(
            StagedClipboardDir::extract_entries(&archive, &["b.txt".into()], None, None, None)
                .unwrap(),
        );
        let p2 = s2.temp_dir().to_path_buf();
        replace_active(spawn_holder(s2));
        assert!(!p1.exists(), "old staging dir must be removed on replace");
        assert!(p2.exists(), "new staging dir stays alive while active");

        // Clearing clipboard deletes the active staging dir immediately.
        clear_file_clipboard();
        assert!(!p2.exists(), "active staging dir must be removed on clear");
    }
}
