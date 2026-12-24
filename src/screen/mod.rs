//! Sharing this computer's screen (0.12.0): the capture (the desktop
//! portal's screen cast, over PipeWire) and the encoder behind the
//! client's [`ScreenHost`]. Linux only so far; elsewhere `screen_none.rs`.
//!
//! The desktop asks which screen to share when the user turns sharing on,
//! and its answer is kept as the portal's restore token, so a device that
//! may watch without asking can do so with nobody at the computer. A token
//! works once: each session brings the next.
//!
//! Control, for a viewer allowed it: `input.rs`.

mod decode;
pub mod input;
mod uinput;
mod video;

use std::os::fd::{IntoRawFd as _, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, ResponseError, Session};
use futures_util::StreamExt as _;
use noscat_client::screen::{Codec, Limits, Plan, ScreenHost, ScreenHostEvent, ScreenRequest, ScreenStream};

pub use decode::Decoder;
use video::{Encoder, Yuv, fit};

/// The user has this long at the desktop's prompt, when turning sharing on.
const CHOOSE: Duration = Duration::from_secs(120);
/// And a session this long to start: the client gives up at 60 s.
const OPEN: Duration = Duration::from_secs(50);
const FIRST_PICTURE: Duration = Duration::from_secs(5);
/// After the last change, the same picture again a few times, this far
/// apart: each makes a blurry one sharper.
const SHARPEN: (u32, Duration) = (5, Duration::from_millis(150));

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether this computer can show another device's screen.
pub const CAN_VIEW: bool = true;

/// Whether this computer can share its screen at all.
pub fn available() -> bool {
    // SAFETY: no arguments; loads the library once.
    unsafe { ffi::noscat_capture_available() != 0 }
}

/// Whether another device could control it, too.
pub fn takes_input() -> bool {
    input::available()
}

/// A screen the portal opened.
struct Cast {
    session: Session<Screencast>,
    fd: OwnedFd,
    node: u32,
    place: input::Place,
    /// Opens the same screen next time, without asking.
    token: Option<String>,
}

async fn open(token: Option<&str>) -> Result<Cast, ashpd::Error> {
    // Not ashpd's shared connection: that one stops answering with the
    // runtime it was first used on, which may be another part of the app's.
    let portal = Screencast::with_connection(ashpd::zbus::Connection::session().await?).await?;
    let session = portal.create_session(Default::default()).await?;
    let sources = SelectSourcesOptions::default()
        .set_cursor_mode(CursorMode::Embedded)
        .set_sources(ashpd::enumflags2::BitFlags::from(SourceType::Monitor))
        .set_multiple(false)
        .set_restore_token(token)
        .set_persist_mode(PersistMode::ExplicitlyRevoked);
    portal.select_sources(&session, sources).await?;
    let streams = portal.start(&session, None, Default::default()).await?.response()?;
    let stream = streams.streams().first().ok_or(ashpd::Error::NoResponse)?;
    let node = stream.pipe_wire_node_id();
    let place = input::Place { position: stream.position(), size: stream.size() };
    let fd = portal.open_pipe_wire_remote(&session, Default::default()).await?;
    Ok(Cast { session, fd, node, place, token: streams.restore_token().map(String::from) })
}

/// What talks to the portal, for as long as the app runs: a cast ends when
/// its connection does.
fn runtime() -> Result<&'static tokio::runtime::Runtime, String> {
    static RUNTIME: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            let mut b = tokio::runtime::Builder::new_multi_thread();
            b.worker_threads(1).thread_name("noscat-portal").enable_all().build().ok()
        })
        .as_ref()
        .ok_or_else(|| "no thread for the desktop portal".into())
}

/// Have the user pick the screen to share, at the desktop's own prompt.
/// The token that opens it from then on, if this desktop gives one (else it
/// asks at every session). Blocks.
pub fn choose() -> Result<Option<String>, String> {
    if !available() {
        return Err("This computer has no PipeWire, which sharing the screen needs.".into());
    }
    let rt = runtime()?;
    let _in = rt.enter();
    rt.block_on(async {
        match tokio::time::timeout(CHOOSE, open(None)).await {
            Ok(Ok(cast)) => {
                let _ = cast.session.close().await;
                Ok(cast.token)
            }
            Ok(Err(ashpd::Error::Response(ResponseError::Cancelled))) => Err("No screen was chosen.".into()),
            Ok(Err(e)) => Err(format!("This desktop can't share its screen: {e}")),
            Err(_) => Err("No screen was chosen in time.".into()),
        }
    })
}

mod ffi {
    use std::ffi::c_void;

    #[repr(C)]
    pub struct Capture {
        _private: [u8; 0],
    }
    pub type OnFrame = unsafe extern "C" fn(*mut c_void, *const u8, usize, u32, u32, u32, i32, i32);
    pub type OnEnded = unsafe extern "C" fn(*mut c_void);
    unsafe extern "C" {
        pub fn noscat_capture_available() -> i32;
        pub fn noscat_capture_start(
            fd: i32,
            node: u32,
            fps: u32,
            on_frame: OnFrame,
            on_ended: OnEnded,
            user: *mut c_void,
        ) -> *mut Capture;
        pub fn noscat_capture_stop(c: *mut Capture);
        pub fn noscat_copy(dst: *mut u8, src: *const u8, n: usize, uncached: i32);
    }
}

/// A picture as the desktop gives it, in whole rows of `stride` bytes.
#[derive(Default)]
struct Raw {
    pixels: Vec<u8>,
    stride: u32,
    width: u32,
    height: u32,
    red_first: bool,
    at: Option<Instant>,
}

/// The newest picture, from the capture's thread to the session's.
#[derive(Default)]
struct Latest {
    raw: Mutex<Raw>,
    arrived: Condvar,
    ended: AtomicBool,
}

impl Latest {
    /// Wait for a new picture and swap it with `into`'s buffer. `false`:
    /// none came in time.
    fn take(&self, into: &mut Raw, wait: Duration) -> bool {
        let raw = lock(&self.raw);
        let (mut raw, _) =
            self.arrived.wait_timeout_while(raw, wait, |r| r.at.is_none()).unwrap_or_else(PoisonError::into_inner);
        if raw.at.is_none() {
            return false;
        }
        std::mem::swap(&mut *raw, into);
        raw.at = None;
        true
    }

    fn waiting(&self) -> bool {
        lock(&self.raw).at.is_some()
    }
}

unsafe extern "C" fn on_frame(
    user: *mut std::ffi::c_void,
    pixels: *const u8,
    len: usize,
    stride: u32,
    width: u32,
    height: u32,
    red_first: i32,
    uncached: i32,
) {
    // SAFETY: `user` is the Latest that Capture keeps alive past the last
    // call; `pixels` has `len` readable bytes during this one (capture.c
    // checks it against the memory's real size).
    let latest = unsafe { &*user.cast::<Latest>() };
    let mut raw = lock(&latest.raw);
    // Whole rows: the memory may end where the last row's pixels do, and the
    // conversion leaves out a row without its padding.
    raw.pixels.resize(len.max(stride as usize * height as usize), 0);
    unsafe { ffi::noscat_copy(raw.pixels.as_mut_ptr(), pixels, len, uncached) };
    (raw.stride, raw.width, raw.height, raw.red_first) = (stride, width, height, red_first != 0);
    raw.at = Some(Instant::now());
    latest.arrived.notify_one();
}

unsafe extern "C" fn on_ended(user: *mut std::ffi::c_void) {
    // SAFETY: as in on_frame.
    let latest = unsafe { &*user.cast::<Latest>() };
    latest.ended.store(true, Ordering::Relaxed);
}

/// A running capture. Dropping it stops it.
struct Capture {
    raw: *mut ffi::Capture,
    latest: Arc<Latest>,
}

impl Capture {
    fn start(fd: OwnedFd, node: u32, fps: u32) -> Option<Self> {
        let latest = Arc::new(Latest::default());
        let user = Arc::as_ptr(&latest).cast_mut().cast();
        // SAFETY: it takes the fd over; `latest` outlives the capture,
        // whose stop waits for the last callback.
        let raw = unsafe { ffi::noscat_capture_start(fd.into_raw_fd(), node, fps, on_frame, on_ended, user) };
        (!raw.is_null()).then_some(Self { raw, latest })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // SAFETY: made by noscat_capture_start, stopped once.
        unsafe { ffi::noscat_capture_stop(self.raw) };
    }
}

/// This computer's screen, for the client to share.
pub struct Host {
    token: Arc<Mutex<Option<String>>>,
    /// Each new token, to be saved.
    save: async_channel::Sender<Option<String>>,
}

impl Host {
    pub fn new(token: Option<String>, save: async_channel::Sender<Option<String>>) -> Self {
        Self { token: Arc::new(Mutex::new(token)), save }
    }
}

impl ScreenHost for Host {
    fn takes_input(&self) -> bool {
        takes_input()
    }

    fn view(&self, request: ScreenRequest) {
        let (token, save) = (self.token.clone(), self.save.clone());
        // A thread of its own: it lasts as long as the session, and the
        // client's shutdown waits for the one it calls this on.
        let _ = std::thread::Builder::new().name("noscat-screen".into()).spawn(move || {
            if let Err(e) = share(request, &token, &save) {
                eprintln!("# sharing the screen: {e}");
            }
        });
    }
}

/// One session, from the portal to the last picture. Returning before
/// `request.start` tells the viewer the screen is unavailable.
fn share(
    request: ScreenRequest,
    token: &Mutex<Option<String>>,
    save: &async_channel::Sender<Option<String>>,
) -> Result<(), String> {
    if !request.codecs.contains(&Codec::Vp8) {
        return Err("the viewer has no VP8".into());
    }
    let limits = request.limits;
    let rt = runtime()?;
    // The portal's objects need it when dropped, too.
    let _in = rt.enter();
    let old = lock(token).clone();
    let cast = rt
        .block_on(async { tokio::time::timeout(OPEN, open(old.as_deref())).await })
        .map_err(|_| "the desktop did not answer")?
        .map_err(|e| e.to_string())?;
    lock(token).clone_from(&cast.token);
    let _ = save.send_blocking(cast.token);

    let session = Arc::new(cast.session);
    let out = (|| {
        // A quarter more than is sent: a desktop held to the exact rate
        // misses every other refresh, and gives 22 a second for 30.
        let fps = u32::from(limits.max_fps.clamp(30, 60)) * 5 / 4;
        let capture = Capture::start(cast.fd, cast.node, fps).ok_or("the capture did not start")?;
        // Stopped from the desktop's own indicator.
        let (closed, latest) = (session.clone(), capture.latest.clone());
        let watch = rt.spawn(async move {
            if let Ok(signals) = closed.receive_closed().await
                && std::pin::pin!(signals).next().await.is_some()
            {
                latest.ended.store(true, Ordering::Relaxed);
            }
        });
        let mut raw = Raw::default();
        let out = if capture.latest.take(&mut raw, FIRST_PICTURE) {
            send(request.start(Codec::Vp8), limits, &capture.latest, raw, cast.place)
        } else {
            Err("no picture came from the desktop".to_string())
        };
        watch.abort();
        out
    })();
    let _ = rt.block_on(async { tokio::time::timeout(Duration::from_secs(2), session.close()).await });
    out
}

/// Encode and send until either side ends it.
fn send(
    mut stream: ScreenStream,
    mut limits: Limits,
    latest: &Latest,
    mut raw: Raw,
    place: input::Place,
) -> Result<(), String> {
    let all = stream.events().ok_or("no events")?;
    let (others, events) = std::sync::mpsc::channel();
    // Ends with the session, whose last event is its end.
    std::thread::Builder::new()
        .name("noscat-input".into())
        .spawn(move || input::run(&all, &others, place))
        .map_err(|e| e.to_string())?;
    let began = Instant::now();
    let (mut full, mut small) = (Yuv::default(), Yuv::default());
    let mut encoder: Option<(Encoder, u32)> = None;
    let mut keyframe = false;
    let mut fresh = true;
    let mut sharpen = 0;
    let mut last = began.checked_sub(Duration::from_secs(1)).unwrap_or(began);
    loop {
        while let Ok(ev) = events.try_recv() {
            match ev {
                ScreenHostEvent::Ended => return Ok(()),
                ScreenHostEvent::KeyframeWanted => keyframe = true,
                ScreenHostEvent::Limits(l) => {
                    keyframe |= limits.max_fps == 0;
                    // Another size, perhaps: from the picture there is.
                    fresh |= raw.width > 0;
                    limits = l;
                }
                ScreenHostEvent::Input(_) => {}
            }
        }
        if stream.is_over() {
            return Ok(());
        }
        if latest.ended.load(Ordering::Relaxed) {
            return Err("the desktop ended the capture".into());
        }
        if limits.max_fps == 0 {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }

        // Hold back: too soon after the last picture, or the viewer is
        // behind. The newest picture waits; those between are skipped.
        let due = last + Duration::from_secs(1) / u32::from(limits.max_fps.min(60));
        let early = due.saturating_duration_since(Instant::now());
        // A little early is on time: captures come at the same pace.
        if early > Duration::from_millis(4) {
            std::thread::sleep(early.min(Duration::from_millis(20)));
            continue;
        }
        let ready = stream.ready();
        if !ready {
            let held = fresh || latest.waiting();
            if full.width > 0 {
                let _ = plan(&mut stream, held, &full, limits);
            }
            std::thread::sleep(Duration::from_millis(3));
            continue;
        }

        let pending = fresh || keyframe;
        if latest.take(&mut raw, if pending { Duration::ZERO } else { Duration::from_millis(20) }) {
            fresh = true;
        }
        if fresh {
            full.convert(&raw.pixels, raw.stride, raw.width, raw.height, raw.red_first)
                .ok_or("a picture could not be converted")?;
        }
        let Plan { width: w, height: h, kbps } = plan(&mut stream, false, &full, limits);
        let resized = encoder.as_ref().is_none_or(|(e, _)| (e.width, e.height) != (w, h));
        let again = sharpen > 0 && last.elapsed() >= SHARPEN.1;
        if !(fresh || keyframe || resized || again) {
            continue;
        }

        last = Instant::now();
        let scaled = (w, h) != (full.width, full.height);
        if scaled && (fresh || resized) {
            full.scaled_into(&mut small, w, h);
        }
        if resized {
            encoder = Some((Encoder::new(w, h, kbps).ok_or("the encoder did not start")?, kbps));
            stream.format(w as u16, h as u16);
        }
        let Some((enc, rate)) = &mut encoder else { continue };
        if *rate != kbps {
            *rate = kbps;
            enc.set_rate(kbps);
        }
        let at = i64::try_from(began.elapsed().as_millis()).unwrap_or(i64::MAX);
        let picture = if scaled { &small } else { &full };
        let (data, key) = enc.encode(picture, at, keyframe).ok_or("a picture could not be encoded")?;
        // A sharper copy counts as captured now, or it would look late.
        let captured = if fresh { raw_time(&raw) } else { last };
        if !stream.send(key, captured, data) {
            return Ok(());
        }
        sharpen = if fresh || resized { SHARPEN.0 } else { sharpen.saturating_sub(1) };
        (fresh, keyframe) = (false, false);
    }
}

/// How to encode `full` now, inside the viewer's limits.
fn plan(stream: &mut ScreenStream, held: bool, full: &Yuv, limits: Limits) -> Plan {
    let (w, h) = fit(full.width, full.height, limits.max_width.into(), limits.max_height.into());
    stream.plan(held, w, h, limits.max_fps.min(60).into())
}

fn raw_time(raw: &Raw) -> Instant {
    raw.at.unwrap_or_else(Instant::now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_picture_wins() {
        let latest = Latest::default();
        let user = std::ptr::from_ref(&latest).cast_mut().cast();
        let mut raw = Raw::default();
        assert!(!latest.take(&mut raw, Duration::ZERO));
        // Sizes that leave a head and a tail around the 64 byte blocks.
        for (shade, n) in [(1u8, 400usize), (2, 1000)] {
            let pixels = vec![shade; n + 3];
            // SAFETY: as capture.c calls it.
            unsafe { on_frame(user, pixels[3..].as_ptr(), n, 40, 10, (n / 40) as u32, 1, 1) };
        }
        assert!(latest.waiting());
        assert!(latest.take(&mut raw, Duration::ZERO));
        assert_eq!((raw.width, raw.height, raw.red_first), (10, 25, true));
        assert_eq!(raw.pixels, vec![2; 1000]);
        assert!(!latest.take(&mut raw, Duration::ZERO), "once");
        assert_eq!(raw.pixels.len(), 1000, "and what was taken stays");
    }

    /// Rows are padded on most screens that are not 1920 or 2560 wide, and
    /// the last one's padding is not there. Its colour went missing: a green
    /// line at the bottom.
    #[test]
    fn the_last_row_keeps_its_colour() {
        for (w, h, stride) in [(1400u32, 900u32, 5632u32), (1366, 768, 5632), (64, 34, 256), (62, 34, 256)] {
            let latest = Latest::default();
            let user = std::ptr::from_ref(&latest).cast_mut().cast();
            let pixels = vec![229u8; (stride * (h - 1) + w * 4) as usize];
            // SAFETY: as capture.c calls it.
            unsafe { on_frame(user, pixels.as_ptr(), pixels.len(), stride, w, h, 0, 0) };
            let (mut raw, mut yuv) = (Raw::default(), Yuv::default());
            assert!(latest.take(&mut raw, Duration::ZERO));
            yuv.convert(&raw.pixels, raw.stride, raw.width, raw.height, raw.red_first).unwrap();
            let (y, u, v) = yuv.planes();
            assert!(y.iter().all(|p| p.abs_diff(y[0]) < 2), "{w}x{h}: brightness");
            assert!(u.iter().chain(v).all(|c| c.abs_diff(128) < 3), "{w}x{h}: colour");
        }
    }
}
