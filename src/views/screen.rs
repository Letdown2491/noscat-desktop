//! A member's screen, in its own window. A thread of its own takes the
//! pictures and decodes them, and the window draws the newest. With control,
//! the pointer and the keys pressed here act on the member. Closing the
//! window ends the session.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::gpui::prelude::FluentBuilder as _;
use gpui_kit::gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Corners, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, KeyUpEvent, Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, NavigationDirection, ParentElement as _, Pixels, Point, Render, RenderImage,
    ScrollDelta, ScrollEvent, Size, Styled as _, TitlebarOptions, Window, WindowBounds, WindowOptions, black, canvas,
    div, point, px, size,
};
use noscat_client::screen::{Button as Press, EndReason, InputEvent, Limits, ScreenFrame, ScreenInput, ScreenView};

use crate::app::Dismiss;
use crate::screen::Decoder;
use crate::state::Session;

const FPS: u8 = 30;
const BAR: f32 = 40.;
/// The size the window asks for, before it knows the picture's shape.
const FIRST: (f32, f32) = (1000., 640.);
/// The window takes the picture's shape once, up to this size.
const LARGEST: (f32, f32) = (1280., 820.);
/// The member hears of a new window size once it has stopped changing.
const SETTLED: Duration = Duration::from_millis(400);
/// How often the route is looked up: it can change at any time.
const ROUTE_EVERY: Duration = Duration::from_secs(5);
/// The pointer's place is sent this often at most.
const MOVE_EVERY: Duration = Duration::from_millis(8);

/// Show `peer`'s screen; the member may ask its user first.
pub fn open(session: Entity<Session>, peer: String, name: String, cx: &mut App) {
    if let Some(window) = session.read(cx).screen_window(&peer)
        && window.update(cx, |_, window, _| window.activate_window()).is_ok()
    {
        return;
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(FIRST.0), px(FIRST.1)), cx)),
        window_min_size: Some(size(px(320.), px(240.))),
        titlebar: Some(TitlebarOptions { title: Some(format!("{name}: screen").into()), ..Default::default() }),
        app_id: Some(crate::APP_ID.into()),
        // Still watched while another window has the keyboard.
        inactive_frame_interval: None,
        ..Default::default()
    };
    let _ = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| ScreenWindow::new(session, peer, name, window, cx))
    });
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    Opening,
    Waiting,
    Open,
    Ended(String),
}

enum Control {
    Off,
    Asking,
    On(ScreenInput),
}

/// What the decoding thread has for the window: only the newest picture.
#[derive(Default)]
struct News {
    size: Option<(u16, u16)>,
    picture: Option<image::RgbaImage>,
    ended: Option<String>,
}

pub struct ScreenWindow {
    session: Entity<Session>,
    peer: String,
    name: String,
    phase: Phase,
    requested: bool,
    view: Option<Arc<ScreenView>>,
    picture: Option<Arc<RenderImage>>,
    shaped: bool,
    /// Where the picture is in the window, from the last paint.
    place: Rc<Cell<Bounds<Pixels>>>,
    /// The size asked for, and how often it changed.
    asked: (u16, u16),
    asks: u64,
    control: Control,
    note: Option<String>,
    /// The device that relays the session now (npub).
    through: Option<String>,
    focus: FocusHandle,
    hands: Hands,
    /// The pointer's newest place, not sent yet.
    moved: Option<(u16, u16)>,
    move_waits: bool,
    scrolled: Point<f32>,
}

impl Drop for ScreenWindow {
    fn drop(&mut self) {
        // The decoding thread has the view too.
        if let Some(v) = &self.view {
            v.close();
        }
    }
}

impl ScreenWindow {
    fn new(session: Entity<Session>, peer: String, name: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // Nothing stays held on the member when the keyboard goes elsewhere.
        cx.observe_window_activation(window, |this, window, _| {
            if !window.is_window_active() {
                this.act(Hands::let_go);
            }
        })
        .detach();
        Self {
            session,
            peer,
            name,
            phase: Phase::Opening,
            requested: false,
            view: None,
            picture: None,
            shaped: false,
            place: Rc::default(),
            asked: (0, 0),
            asks: 0,
            control: Control::Off,
            note: None,
            through: None,
            focus,
            hands: Hands::default(),
            moved: None,
            move_waits: false,
            scrolled: Point::default(),
        }
    }

    pub fn waiting(&mut self, input: bool, cx: &mut Context<Self>) {
        if input {
            self.note = Some(format!("Waiting for {} to approve", self.name));
        } else if self.phase == Phase::Opening {
            self.phase = Phase::Waiting;
        }
        cx.notify();
    }

    pub fn ended(&mut self, text: String, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Ended(_)) {
            return;
        }
        if let Some(v) = self.view.take() {
            v.close();
        }
        self.control = Control::Off;
        self.hands = Hands::default();
        self.phase = Phase::Ended(text);
        cx.notify();
    }

    /// The member said yes.
    pub fn started(&mut self, view: ScreenView, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Ended(_)) {
            return; // dropping the view ends the late session
        }
        let Some(decoder) = Decoder::new() else {
            return self.ended("This computer can't show video.".into(), cx);
        };
        let view = Arc::new(view);
        view.set_limits(limits(self.asked));
        let news = Arc::new(Mutex::new(News::default()));
        let (wake, woken) = async_channel::bounded(1);
        let (v, n, name) = (view.clone(), news.clone(), self.name.clone());
        let thread = std::thread::Builder::new()
            .name("noscat-screen-view".into())
            .spawn(move || read(&v, decoder, &n, &wake, &name));
        if thread.is_err() {
            return self.ended("This computer can't show video.".into(), cx);
        }
        self.follow_route(Arc::downgrade(&view), cx);
        self.view = Some(view);
        self.phase = Phase::Open;
        cx.spawn(async move |this, cx| {
            while woken.recv().await.is_ok() {
                let news = std::mem::take(&mut *news.lock().unwrap_or_else(PoisonError::into_inner));
                if this.update(cx, |this, cx| this.take(news, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Keep [`Self::through`] up to date until the session ends.
    fn follow_route(&mut self, view: Weak<ScreenView>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Some(v) = view.upgrade() {
                let through = cx.background_executor().spawn(async move { v.through() }).await;
                let open = this.update(cx, |this, cx| {
                    if this.through != through {
                        this.through = through;
                        cx.notify();
                    }
                    this.view.is_some()
                });
                if !open.unwrap_or(false) {
                    break;
                }
                cx.background_executor().timer(ROUTE_EVERY).await;
            }
        })
        .detach();
    }

    fn take(&mut self, news: News, cx: &mut Context<Self>) {
        if let Some(size) = news.size.filter(|_| !self.shaped) {
            self.shaped = true;
            if let Some(window) = self.session.read(cx).screen_window(&self.peer) {
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, _| {
                        if ours(window.viewport_size()) {
                            window.resize(shape(size, window.scale_factor()));
                        }
                    });
                });
            }
        }
        if let Some(picture) = news.picture {
            let new = Arc::new(RenderImage::new(vec![image::Frame::new(picture)]));
            if let Some(old) = self.picture.replace(new) {
                // Or every picture would stay in the graphics memory.
                cx.drop_image(old, None);
            }
            cx.notify();
        }
        if let Some(why) = news.ended {
            self.ended(why, cx);
        }
    }

    /// Ask for pictures the size of this window, once it stays that size.
    fn fit(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (area, scale) = (window.viewport_size(), window.scale_factor());
        let side = |p: Pixels| (f32::from(p) * scale).round().clamp(16., f32::from(u16::MAX)) as u16;
        let want = (side(area.width), side(area.height - px(BAR)));
        if want == self.asked {
            return;
        }
        self.asked = want;
        self.asks += 1;
        let ask = self.asks;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLED).await;
            let _ = this.update(cx, |this, _| {
                if this.asks == ask
                    && let Some(v) = &this.view
                {
                    v.set_limits(limits(want));
                }
            });
        })
        .detach();
    }

    // ---- control ---------------------------------------------------------

    fn take_control(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.view.clone().filter(|_| matches!(self.control, Control::Off)) else { return };
        self.control = Control::Asking;
        self.note = None;
        window.focus(&self.focus, cx);
        cx.spawn(async move |this, cx| {
            // Waits while the member asks its user.
            let got = cx.background_executor().spawn(async move { view.open_input() }).await;
            let _ = this.update(cx, |this, cx| {
                // Not wanted any more: dropping the input gives it back.
                if !matches!(this.control, Control::Asking) {
                    return;
                }
                this.note = None;
                this.control = match got {
                    Ok(input) => Control::On(input),
                    Err(e) => {
                        let e = e.to_string();
                        this.note = Some(if e.contains("not permitted") {
                            format!("{} did not let this computer control it.", this.name)
                        } else if e.contains("does not offer") {
                            format!("{} can't be controlled right now.", this.name)
                        } else {
                            "Could not take control.".into()
                        });
                        Control::Off
                    }
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn drop_control(&mut self, cx: &mut Context<Self>) {
        self.act(Hands::let_go);
        self.control = Control::Off;
        self.note = None;
        cx.notify();
    }

    /// The member took control back.
    pub fn control_ended(&mut self, cx: &mut Context<Self>) {
        if matches!(self.control, Control::On(_)) {
            self.control = Control::Off;
            self.hands = Hands::default();
            if self.phase == Phase::Open {
                self.note = Some(format!("{} took control back.", self.name));
            }
            cx.notify();
        }
    }

    /// Whether this window has control; `f` adds what to send.
    fn act(&mut self, f: impl FnOnce(&mut Hands, &mut Vec<InputEvent>)) -> bool {
        let Control::On(input) = &self.control else { return false };
        let mut out = Vec::new();
        // Where the pointer is, before what it does there.
        if let Some((x, y)) = self.moved.take() {
            out.push(InputEvent::MoveTo { x, y });
        }
        f(&mut self.hands, &mut out);
        for ev in out {
            input.send(ev);
        }
        true
    }

    fn on_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !matches!(self.control, Control::On(_)) {
            return;
        }
        let Some(at) = spot(self.place.get(), ev.position, !self.hands.buttons.is_empty()) else { return };
        self.moved = Some(at);
        if self.move_waits {
            return;
        }
        self.move_waits = true;
        self.act(|_, _| ());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MOVE_EVERY).await;
            let _ = this.update(cx, |this, _| {
                this.move_waits = false;
                this.act(|_, _| ());
            });
        })
        .detach();
    }

    fn on_press(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let Some(at) = spot(self.place.get(), ev.position, false) else { return };
        if matches!(self.control, Control::On(_)) {
            self.moved = Some(at);
        }
        self.act(|h, out| h.button(press(ev.button), true, ev.modifiers, out));
    }

    fn on_release(&mut self, ev: &MouseUpEvent) {
        if matches!(self.control, Control::On(_)) {
            self.moved = spot(self.place.get(), ev.position, true);
        }
        self.act(|h, out| h.button(press(ev.button), false, ev.modifiers, out));
    }

    fn on_scroll(&mut self, ev: &ScrollEvent) {
        if spot(self.place.get(), ev.position, false).is_none() {
            return;
        }
        // In 1/120 of a wheel step, which is 3 lines or 15 pixels (45 here:
        // GPUI makes them three times as many). Scrolling down moves the
        // content up.
        let by = match ev.delta {
            ScrollDelta::Lines(l) => point(l.x * -40., l.y * -40.),
            ScrollDelta::Pixels(p) => point(f32::from(p.x) * -8. / 3., f32::from(p.y) * -8. / 3.),
        };
        let sum = point(self.scrolled.x + by.x, self.scrolled.y + by.y);
        let (dx, dy) = (sum.x as i16, sum.y as i16);
        self.scrolled = point(sum.x.fract(), sum.y.fract());
        if (dx, dy) != (0, 0) {
            self.act(|h, out| {
                h.hold(ev.modifiers, out);
                out.push(InputEvent::Scroll { dx, dy });
            });
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let (k, m) = (&ev.keystroke, ev.keystroke.modifiers);
        // Escape alone comes as the app's Dismiss action.
        if k.key == "escape" && !m.modified() {
            return;
        }
        if self.act(|h, out| h.key(&k.key, k.key_char.as_deref(), m, ev.is_held, out)) {
            cx.stop_propagation();
        }
    }
}

fn limits((max_width, max_height): (u16, u16)) -> Limits {
    Limits { max_width, max_height, max_fps: FPS }
}

fn press(b: MouseButton) -> Press {
    match b {
        MouseButton::Left => Press::Left,
        MouseButton::Right => Press::Right,
        MouseButton::Middle => Press::Middle,
        MouseButton::Navigate(NavigationDirection::Back) => Press::Back,
        MouseButton::Navigate(NavigationDirection::Forward) => Press::Forward,
    }
}

/// The decoding thread: until the session ends or the window is closed.
fn read(view: &ScreenView, mut decoder: Decoder, news: &Mutex<News>, wake: &async_channel::Sender<()>, name: &str) {
    let tell = |f: &dyn Fn(&mut News)| {
        f(&mut news.lock().unwrap_or_else(PoisonError::into_inner));
        let _ = wake.try_send(());
    };
    let mut why = "The connection was lost.".to_string();
    // Nothing decodes until a keyframe comes.
    let mut lost = true;
    let mut wanted: Option<Instant> = None;
    while let Some(frame) = view.next() {
        match frame {
            ScreenFrame::Format { width, height } => tell(&|n| n.size = Some((width, height))),
            ScreenFrame::Picture(p) => {
                if !lost || p.keyframe {
                    match decoder.decode(&p.data) {
                        Ok(picture) => {
                            lost = false;
                            if let Some(picture) = picture {
                                let picture = Cell::new(Some(picture));
                                tell(&|n| n.picture = picture.take());
                            }
                        }
                        Err(()) => lost = true,
                    }
                }
                if lost && wanted.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
                    wanted = Some(Instant::now());
                    view.want_keyframe();
                }
                view.shown(p.number);
            }
            ScreenFrame::End(reason) => {
                why = match reason {
                    EndReason::Stopped => format!("{name} stopped sharing its screen."),
                    EndReason::CaptureEnded => format!("{name} can't share its screen any more."),
                    EndReason::NotPermitted => format!("{name} no longer allows this computer to see its screen."),
                };
                break;
            }
        }
    }
    tell(&|n| n.ended = Some(why.clone()));
}

/// Whether the window still has the size it asked for. Any other is the
/// desktop's or the user's choice, and stays: a tiling desktop ignores the
/// window resizing itself, which then draws past its edges.
fn ours(now: Size<Pixels>) -> bool {
    let same = |a: Pixels, b: f32| (f32::from(a) - b).abs() < 2.;
    same(now.width, FIRST.0) && same(now.height, FIRST.1)
}

/// The window for a picture of `size`: its shape, no larger than it or than
/// [`LARGEST`].
fn shape((w, h): (u16, u16), scale: f32) -> Size<Pixels> {
    let (w, h) = (f32::from(w.max(1)) / scale, f32::from(h.max(1)) / scale);
    let by = (LARGEST.0 / w).min(LARGEST.1 / h).min(1.);
    size(px((w * by).max(320.)), px((h * by).max(200.) + BAR))
}

/// The largest place for a picture of `w` by `h` in the middle of `area`.
fn inside(area: Bounds<Pixels>, w: f32, h: f32) -> Bounds<Pixels> {
    let by = (f32::from(area.size.width) / w).min(f32::from(area.size.height) / h);
    let fitted = size(px(w * by), px(h * by));
    let left = area.size - fitted;
    Bounds::new(area.origin + point(left.width / 2., left.height / 2.), fitted)
}

/// Where on the picture that is, 0 to 65535 across and down. Outside it,
/// nothing, or the nearest edge while something is dragged.
fn spot(place: Bounds<Pixels>, at: Point<Pixels>, dragging: bool) -> Option<(u16, u16)> {
    if place.size.width <= px(0.) || place.size.height <= px(0.) || !(dragging || place.contains(&at)) {
        return None;
    }
    let part = |v: Pixels, of: Pixels| ((v / of).clamp(0., 1.) * f32::from(u16::MAX)) as u16;
    let from = at - place.origin;
    Some((part(from.x, place.size.width), part(from.y, place.size.height)))
}

const CONTROL: u16 = 0xe0;
const SHIFT: u16 = 0xe1;
const ALT: u16 = 0xe2;
const SUPER: u16 = 0xe3;

/// What is held on the member. Characters go as text, right whatever the
/// two keyboards' layouts; other keys go as keys, and modifiers just before
/// what they change.
#[derive(Default)]
struct Hands {
    modifiers: Vec<u16>,
    keys: BTreeMap<String, u16>,
    buttons: Vec<Press>,
    /// A modifier pressed with nothing since: let go now, it was a key of
    /// its own (Super opens a menu on many desktops).
    alone: Option<u16>,
    now: Vec<u16>,
}

impl Hands {
    fn set(&mut self, want: &[u16], out: &mut Vec<InputEvent>) {
        self.modifiers.retain(|&usage| {
            let keep = want.contains(&usage);
            if !keep {
                out.push(InputEvent::Key { usage, down: false });
            }
            keep
        });
        for &usage in want {
            if !self.modifiers.contains(&usage) {
                self.modifiers.push(usage);
                out.push(InputEvent::Key { usage, down: true });
            }
        }
    }

    fn hold(&mut self, m: Modifiers, out: &mut Vec<InputEvent>) {
        self.alone = None;
        self.set(&usages(m), out);
    }

    fn modifiers(&mut self, m: Modifiers, out: &mut Vec<InputEvent>) {
        let now = usages(m);
        match (now.as_slice(), self.now.is_empty()) {
            (&[one], true) if self.keys.is_empty() && self.buttons.is_empty() => self.alone = Some(one),
            ([], _) => {
                if let Some(usage) = self.alone.take().filter(|u| matches!(*u, SUPER | ALT)) {
                    out.extend([true, false].map(|down| InputEvent::Key { usage, down }));
                }
            }
            _ => self.alone = None,
        }
        // Let go of; what is newly held waits for what it changes.
        let still: Vec<u16> = self.modifiers.iter().copied().filter(|u| now.contains(u)).collect();
        self.set(&still, out);
        self.now = now;
    }

    fn key(&mut self, key: &str, typed: Option<&str>, m: Modifiers, held: bool, out: &mut Vec<InputEvent>) {
        let shortcut = m.control || m.alt || m.platform;
        if !shortcut && let Some(text) = typed.filter(|t| !t.is_empty() && !t.chars().any(char::is_control)) {
            self.hold(Modifiers::default(), out);
            out.push(InputEvent::Text(text.into()));
        } else if let Some(usage) = usage(key) {
            // Held down, it repeats on the member by itself.
            if !held && !self.keys.contains_key(key) {
                self.hold(m, out);
                self.keys.insert(key.into(), usage);
                out.push(InputEvent::Key { usage, down: true });
            }
        } else if key.chars().count() == 1 {
            self.hold(m, out);
            out.push(InputEvent::Text(key.into()));
        }
    }

    fn key_up(&mut self, key: &str, out: &mut Vec<InputEvent>) {
        if let Some(usage) = self.keys.remove(key) {
            out.push(InputEvent::Key { usage, down: false });
        }
    }

    fn button(&mut self, button: Press, down: bool, m: Modifiers, out: &mut Vec<InputEvent>) {
        if down {
            self.hold(m, out);
            self.buttons.push(button);
        } else {
            let before = self.buttons.len();
            self.buttons.retain(|b| *b != button);
            if self.buttons.len() == before {
                return; // pressed outside the picture
            }
        }
        out.push(InputEvent::Button { button, down });
    }

    fn let_go(&mut self, out: &mut Vec<InputEvent>) {
        let this = std::mem::take(self);
        out.extend(this.buttons.into_iter().map(|button| InputEvent::Button { button, down: false }));
        let keys = this.keys.into_values().chain(this.modifiers);
        out.extend(keys.map(|usage| InputEvent::Key { usage, down: false }));
    }
}

fn usages(m: Modifiers) -> Vec<u16> {
    [(m.control, CONTROL), (m.shift, SHIFT), (m.alt, ALT), (m.platform, SUPER)]
        .into_iter()
        .filter_map(|(on, usage)| on.then_some(usage))
        .collect()
}

/// Keys as USB numbers them (the keyboard page), for what types nothing.
fn usage(key: &str) -> Option<u16> {
    Some(match key {
        "enter" => 0x28,
        "escape" => 0x29,
        "backspace" => 0x2a,
        "tab" => 0x2b,
        "space" => 0x2c,
        "printscreen" => 0x46,
        "insert" => 0x49,
        "home" => 0x4a,
        "pageup" => 0x4b,
        "delete" => 0x4c,
        "end" => 0x4d,
        "pagedown" => 0x4e,
        "right" => 0x4f,
        "left" => 0x50,
        "down" => 0x51,
        "up" => 0x52,
        "menu" => 0x65,
        _ => match key.strip_prefix('f')?.parse::<u16>().ok()? {
            n @ 1..=12 => 0x39 + n,
            _ => return None,
        },
    })
}

impl Render for ScreenWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.fit(window, cx);
        // Start once the size is known (deferred: it updates the session).
        if !self.requested {
            self.requested = true;
            let (peer, limits) = (self.peer.clone(), limits(self.asked));
            cx.defer_in(window, move |this, window, cx| {
                let (me, window) = (cx.weak_entity(), window.window_handle());
                this.session.update(cx, |s, cx| s.start_screen(me, window, peer, limits, cx));
            });
        }
        let theme = cx.theme().clone();
        let offered = self.session.read(cx).roster.iter().any(|d| d.npub == self.peer && d.screen_control);

        let (picture, place) = (self.picture.clone(), self.place.clone());
        let video = canvas(
            |_, _, _| (),
            move |area, _, window, _| {
                let Some(picture) = picture else { return };
                let size = picture.size(0);
                let at = inside(area, i32::from(size.width) as f32, i32::from(size.height) as f32);
                place.set(at);
                let _ = window.paint_image(at, at, Corners::default(), picture, 0, false);
            },
        )
        .size_full();

        let button = match (&self.phase, &self.control) {
            (Phase::Open, Control::Off) if offered => Some(
                Button::new("take-control")
                    .label("Take control")
                    .on_click(cx.listener(|this, _, window, cx| this.take_control(window, cx))),
            ),
            (Phase::Open, Control::Asking) => Some(
                Button::new("stop-asking")
                    .label("Cancel")
                    .on_click(cx.listener(|this, _, _, cx| this.drop_control(cx))),
            ),
            (Phase::Open, Control::On(_)) => Some(
                Button::new("just-watch")
                    .label("Just watch")
                    .on_click(cx.listener(|this, _, _, cx| this.drop_control(cx))),
            ),
            _ => None,
        };
        let says = match (&self.note, &self.control) {
            (Some(note), _) => note.clone(),
            (None, Control::On(_)) => format!("You control {}", self.name),
            (None, Control::Asking) => "Asking for control".into(),
            (None, Control::Off) => String::new(),
        };

        let through = self
            .through
            .as_ref()
            .filter(|_| self.phase == Phase::Open)
            .map(|p| format!("Through {}", self.session.read(cx).peer_name(p)));

        let card = || div().flex().flex_col().items_center().gap_3().p_6().rounded_lg().bg(theme.background);
        let overlay = match &self.phase {
            Phase::Open if self.picture.is_some() => None,
            Phase::Ended(text) => Some(card().child(Label::new(text.clone())).child(
                Button::new("close-screen").label("Close").primary().on_click(|_, window, _| window.remove_window()),
            )),
            phase => Some(card().child(Spinner::new()).child(Label::new(if *phase == Phase::Waiting {
                format!("Waiting for {} to approve", self.name)
            } else {
                format!("Opening {}'s screen", self.name)
            }))),
        };

        let mut area = div().id("screen").relative().flex_1().min_h_0().w_full().bg(black());
        for b in [
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Middle,
            MouseButton::Navigate(NavigationDirection::Back),
            MouseButton::Navigate(NavigationDirection::Forward),
        ] {
            area = area
                .on_mouse_down(b, cx.listener(Self::on_press))
                .on_mouse_up(b, cx.listener(|this, ev, _, _| this.on_release(ev)))
                .on_mouse_up_out(b, cx.listener(|this, ev, _, _| this.on_release(ev)));
        }
        div()
            .key_context("Screen")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, ev, _, cx| this.on_key(ev, cx)))
            .on_key_up(cx.listener(|this, ev: &KeyUpEvent, _, _| {
                this.act(|h, out| h.key_up(&ev.keystroke.key, out));
            }))
            .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, _, _| {
                this.act(|h, out| h.modifiers(ev.modifiers, out));
            }))
            .on_action(cx.listener(|this, _: &Dismiss, _, _| {
                this.act(|h, out| {
                    h.key("escape", None, Modifiers::default(), false, out);
                    h.key_up("escape", out);
                });
            }))
            .child(
                div()
                    .h(px(BAR))
                    .flex_shrink_0()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .bg(theme.background)
                    .child(Label::new(says).text_sm().text_color(theme.muted_foreground))
                    .child(div().flex_1())
                    .children(through.map(|t| Label::new(t).text_sm().text_color(theme.muted_foreground)))
                    .children(button),
            )
            .child(
                area.on_mouse_move(cx.listener(|this, ev, _, cx| this.on_move(ev, cx)))
                    .on_scroll(cx.listener(|this, ev, _, _| this.on_scroll(ev)))
                    .child(video)
                    .when_some(overlay, |d, o| {
                        d.child(div().absolute().inset_0().flex().items_center().justify_center().child(o))
                    }),
            )
    }
}

/// An open window on a member's screen.
pub struct Shown {
    pub view: gpui_kit::gpui::WeakEntity<ScreenWindow>,
    pub window: AnyWindowHandle,
    pub peer: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn did(f: impl FnOnce(&mut Hands, &mut Vec<InputEvent>), h: &mut Hands) -> Vec<InputEvent> {
        let mut out = Vec::new();
        f(h, &mut out);
        out
    }
    fn key(usage: u16, down: bool) -> InputEvent {
        InputEvent::Key { usage, down }
    }
    fn text(t: &str) -> InputEvent {
        InputEvent::Text(t.into())
    }

    #[test]
    fn characters_are_text_and_the_rest_are_keys() {
        let (h, none) = (&mut Hands::default(), Modifiers::default());
        let shift = Modifiers { shift: true, ..none };
        let ctrl = Modifiers { control: true, ..none };
        assert_eq!(did(|h, o| h.modifiers(shift, o), h), []);
        assert_eq!(did(|h, o| h.key("a", Some("A"), shift, false, o), h), [text("A")]);
        assert_eq!(did(|h, o| h.key("a", Some("A"), shift, true, o), h), [text("A")], "it repeats");
        assert_eq!(did(|h, o| h.key("left", None, shift, false, o), h), [key(SHIFT, true), key(0x50, true)]);
        assert_eq!(did(|h, o| h.key("left", None, shift, true, o), h), [], "it repeats over there");
        assert_eq!(did(|h, o| h.key_up("left", o), h), [key(0x50, false)]);
        assert_eq!(did(|h, o| h.modifiers(none, o), h), [key(SHIFT, false)]);

        did(|h, o| h.modifiers(ctrl, o), h);
        assert_eq!(did(|h, o| h.key("c", None, ctrl, false, o), h), [key(CONTROL, true), text("c")]);
        assert_eq!(did(|h, o| h.modifiers(none, o), h), [key(CONTROL, false)]);
        assert_eq!(did(|h, o| h.key("enter", Some("\n"), none, false, o), h), [key(0x28, true)]);
        assert_eq!(did(Hands::let_go, h), [key(0x28, false)]);
        assert_eq!(usage("f12"), Some(0x45));
        assert_eq!(usage("f13"), None);
    }

    #[test]
    fn super_alone_is_a_key_and_with_a_click_it_is_not() {
        let (h, none) = (&mut Hands::default(), Modifiers::default());
        let sup = Modifiers { platform: true, ..none };
        did(|h, o| h.modifiers(sup, o), h);
        assert_eq!(did(|h, o| h.modifiers(none, o), h), [key(SUPER, true), key(SUPER, false)]);
        did(|h, o| h.modifiers(sup, o), h);
        let down = InputEvent::Button { button: Press::Left, down: true };
        assert_eq!(did(|h, o| h.button(Press::Left, true, sup, o), h), [key(SUPER, true), down]);
        assert_eq!(did(|h, o| h.modifiers(none, o), h), [key(SUPER, false)]);
        let up = InputEvent::Button { button: Press::Left, down: false };
        assert_eq!(did(|h, o| h.button(Press::Left, false, none, o), h), [up]);
        assert_eq!(did(|h, o| h.button(Press::Left, false, none, o), h), [], "never pressed");
    }

    #[test]
    fn places_on_the_picture() {
        let area = Bounds::new(point(px(0.), px(40.)), size(px(1000.), px(500.)));
        let at = inside(area, 500., 1000.);
        assert_eq!(at, Bounds::new(point(px(375.), px(40.)), size(px(250.), px(500.))));
        assert_eq!(spot(at, point(px(375.), px(40.)), false), Some((0, 0)));
        assert_eq!(spot(at, point(px(500.), px(290.)), false), Some((32767, 32767)));
        assert_eq!(spot(at, point(px(10.), px(290.)), false), None);
        assert_eq!(spot(at, point(px(10.), px(290.)), true), Some((0, 32767)));
        let window = shape((1080, 2424), 1.);
        assert!(
            (f32::from(window.width) - 365.3).abs() < 0.1 && (f32::from(window.height) - 860.).abs() < 0.1,
            "{window:?}"
        );
    }

    #[test]
    fn only_a_window_of_its_own_size_takes_the_pictures_shape() {
        assert!(ours(size(px(1000.), px(640.))));
        assert!(ours(size(px(999.5), px(640.4))));
        // Tiled, maximized, or resized by the user.
        assert!(!ours(size(px(700.), px(900.))));
        assert!(!ours(size(px(1000.), px(900.))));
    }
}
