//! Acting on this computer's screen for the member that controls it: a
//! virtual mouse and keyboard, through the protocols niri, Sway, Hyprland
//! and others of their kind offer to ordinary programs. GNOME and KDE do
//! not have them (they want the RemoteDesktop portal, not done yet), so
//! there the screen can only be seen.
//!
//! The desktop asks nobody about this: the client's rule for control is the
//! only gate, and only its [`ScreenHostEvent::Input`] gets here.

use std::collections::HashMap;
use std::io::{Seek as _, SeekFrom, Write as _};
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::fs::FileExt as _;
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Instant;

use noscat_client::screen::{Button, InputEvent, ScreenHostEvent};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy as _, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1, zxdg_output_v1::ZxdgOutputV1,
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};
use xkbcommon::xkb;

use super::uinput;

/// An xkb key code is the kernel's plus this.
const XKB: u32 = 8;
const ENTER: u32 = 28;
const TAB: u32 = 15;

/// Where the shared screen is among the desktop's, as the portal says.
#[derive(Debug, Clone, Copy, Default)]
pub struct Place {
    pub position: Option<(i32, i32)>,
    pub size: Option<(i32, i32)>,
}

/// Whether this desktop lets a program act as mouse and keyboard. Asked
/// once.
pub fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let Ok(conn) = Connection::connect_to_env() else { return false };
        let Ok((globals, _queue)) = registry_queue_init::<Desktop>(&conn) else { return false };
        globals.contents().with_list(|l| {
            let has = |name: &str| l.iter().any(|g| g.interface == name);
            has("zwlr_virtual_pointer_manager_v1") && has("zwp_virtual_keyboard_manager_v1") && has("wl_seat")
        })
    })
}

/// Act on the input among a session's events and pass the others on, until
/// the session ends. Input has this thread to itself: the one that encodes
/// would hold each event up for a picture.
pub fn run(events: &Receiver<ScreenHostEvent>, others: &Sender<ScreenHostEvent>, place: Place) {
    // Opened by the first event: most sessions only watch.
    let mut hands: Option<Result<Hands, ()>> = None;
    while let Ok(ev) = events.recv() {
        match ev {
            ScreenHostEvent::Input(ev) => {
                let h = hands
                    .get_or_insert_with(|| Hands::open(place).map_err(|e| eprintln!("# controlling the screen: {e}")));
                if let Ok(open) = h
                    && let Err(e) = open.act(&ev)
                {
                    eprintln!("# controlling the screen: {e}");
                    *h = Err(());
                }
            }
            ev => {
                let last = ev == ScreenHostEvent::Ended;
                if others.send(ev).is_err() || last {
                    break;
                }
            }
        }
    }
}

/// The kernel's code for a USB HID usage of the keyboard page.
fn key_code(usage: u16) -> Option<u32> {
    const A_TO_Z: [u8; 26] =
        [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44];
    // Enter (0x28) to the keypad's equals sign (0x67).
    const REST: [u8; 64] = [
        28, 1, 14, 15, 57, 12, 13, 26, 27, 43, 43, 39, 40, 41, 51, 52, 53, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68,
        87, 88, 99, 70, 119, 110, 102, 104, 111, 107, 109, 106, 105, 108, 103, 69, 98, 55, 74, 78, 96, 79, 80, 81, 75,
        76, 77, 71, 72, 73, 82, 83, 86, 127, 0, 117,
    ];
    const MODIFIERS: [u8; 8] = [29, 42, 56, 125, 97, 54, 100, 126];
    let code = match usage {
        0x04..=0x1d => A_TO_Z[usize::from(usage - 0x04)],
        // 1 to 9, then 0.
        0x1e..=0x27 => (usage - 0x1e) as u8 + 2,
        0x28..=0x67 => REST[usize::from(usage - 0x28)],
        // F13 to F24.
        0x68..=0x73 => (usage - 0x68) as u8 + 183,
        0xe0..=0xe7 => MODIFIERS[usize::from(usage - 0xe0)],
        _ => 0,
    };
    (code != 0).then_some(code.into())
}

/// Every key code [`key_code`] gives.
fn all_keys() -> impl Iterator<Item = u32> {
    (0..=0xe7).filter_map(key_code)
}

/// The desktop's keyboard layout, and what the virtual keyboard holds.
struct Layout {
    keymap: xkb::Keymap,
    state: xkb::State,
    /// The key and modifiers that type a character.
    typed: HashMap<char, (u32, u32)>,
    /// The bits of Shift and AltGr.
    shift: u32,
    third: u32,
}

impl Layout {
    /// `None`: the desktop has none to give (no keyboard), so a US one.
    fn new(keymap: Option<String>) -> Option<Self> {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = match keymap {
            Some(text) => {
                xkb::Keymap::new_from_string(&context, text, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS)
            }
            None => xkb::Keymap::new_from_names(&context, "", "", "us", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS),
        }?;
        let bit = |name: &str| match keymap.mod_get_index(name) {
            xkb::MOD_INVALID => 0,
            i => 1u32 << i,
        };
        let (shift, third) = (bit("Shift"), bit("Mod5"));
        let mut typed = HashMap::new();
        let mut probe = xkb::State::new(&keymap);
        for mods in [0, shift, third, shift | third] {
            probe.update_mask(mods, 0, 0, 0, 0, 0);
            // The keys that write, without the keypad's: those depend on
            // Num Lock.
            for code in (2..=13).chain(16..=27).chain(30..=41).chain(43..=53).chain([57, 86]) {
                let text = probe.key_get_utf8((code + XKB).into());
                let mut chars = text.chars();
                if let (Some(c), None) = (chars.next(), chars.next())
                    && !c.is_control()
                {
                    typed.entry(c).or_insert((code, mods));
                }
            }
        }
        typed.insert('\n', (ENTER, 0));
        typed.insert('\t', (TAB, 0));
        let state = xkb::State::new(&keymap);
        Some(Self { keymap, state, typed, shift, third })
    }

    /// The keys that make these modifiers.
    fn keys_for(&self, mods: u32) -> Vec<u32> {
        [(self.shift, 42), (self.third, 100)].into_iter().filter(|(m, _)| mods & m != 0).map(|(_, k)| k).collect()
    }

    fn text(&self) -> String {
        self.keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
    }

    /// Follow a key; the modifiers in effect after it: held, latched,
    /// locked, and the group.
    fn key(&mut self, code: u32, down: bool) -> [u32; 4] {
        let way = if down { xkb::KeyDirection::Down } else { xkb::KeyDirection::Up };
        self.state.update_key((code + XKB).into(), way);
        self.modifiers()
    }

    fn modifiers(&self) -> [u32; 4] {
        [
            self.state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            self.state.serialize_mods(xkb::STATE_MODS_LATCHED),
            self.state.serialize_mods(xkb::STATE_MODS_LOCKED),
            self.state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
        ]
    }
}

/// The keys that stand for characters the layout lacks: letter keys, since
/// some programs look at the key as well as at what it types.
const SPARE: std::ops::Range<u32> = 16..26;

/// A keymap whose [`SPARE`] keys type `chars`, for what the layout cannot.
fn keymap_for(chars: &[char]) -> Option<String> {
    use std::fmt::Write as _;
    let (mut codes, mut symbols) = (String::new(), String::new());
    for (code, c) in SPARE.zip(chars) {
        let _ = write!(codes, "<N{code}> = {};", code + XKB);
        let _ = write!(symbols, "key <N{code}> {{ [ U{:04X} ] }};", u32::from(*c));
    }
    let text = format!(
        "xkb_keymap {{\
         xkb_keycodes \"noscat\" {{ minimum = 8; maximum = 255; {codes} }};\
         xkb_types \"noscat\" {{ include \"complete\" }};\
         xkb_compatibility \"noscat\" {{ include \"complete\" }};\
         xkb_symbols \"noscat\" {{ {symbols} }};\
         }};"
    );
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    // Compiled here first, so that what is sent stands on its own.
    xkb::Keymap::new_from_string(&context, text, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS)
        .map(|k| k.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1))
}

/// What the desktop tells while the devices are made.
#[derive(Default)]
struct Desktop {
    /// The seat has a keyboard.
    keyboard: bool,
    keymap: Option<(OwnedFd, u32)>,
    /// Each output's place and size in the layout.
    outputs: Vec<Place>,
}

/// Which output is shared: the only one, else the one at the same place,
/// else the only one of its size. `None`: nobody can tell, and a click must
/// not land on another screen.
fn pick(outputs: &[Place], place: Place) -> Option<usize> {
    if outputs.len() == 1 {
        return Some(0);
    }
    if place.position.is_some()
        && let Some(i) = outputs.iter().position(|o| o.position == place.position)
    {
        return Some(i);
    }
    let mut same = outputs.iter().enumerate().filter(|(_, o)| o.size.is_some() && o.size == place.size);
    match (same.next(), same.next()) {
        (Some((i, _)), None) => Some(i),
        _ => None,
    }
}

/// The virtual mouse and keyboard.
struct Hands {
    conn: Connection,
    queue: EventQueue<Desktop>,
    desktop: Desktop,
    pointer: ZwlrVirtualPointerV1,
    keyboard: ZwpVirtualKeyboardV1,
    layout: Layout,
    /// Presses keys that may be the desktop's own shortcuts, where it can
    /// be had; `keyboard` does otherwise.
    plugged: Option<uinput::Keyboard>,
    /// Types what the layout lacks, with a keymap made for it.
    other: ZwpVirtualKeyboardV1,
    began: Instant,
}

impl Hands {
    fn open(place: Place) -> Result<Self, String> {
        let say = |e: &dyn std::fmt::Display| e.to_string();
        let conn = Connection::connect_to_env().map_err(|e| say(&e))?;
        let (globals, mut queue) = registry_queue_init::<Desktop>(&conn).map_err(|e| say(&e))?;
        let qh = queue.handle();
        let mut desktop = Desktop::default();

        let pointers: ZwlrVirtualPointerManagerV1 = globals.bind(&qh, 1..=2, ()).map_err(|e| say(&e))?;
        let keyboards: ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ()).map_err(|e| say(&e))?;
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=5, ()).map_err(|e| say(&e))?;
        let outputs = Self::outputs(&globals, &qh, &mut desktop);
        queue.roundtrip(&mut desktop).map_err(|e| say(&e))?;
        // Asking a seat without a keyboard for one is an error.
        if desktop.keyboard {
            let real = seat.get_keyboard(&qh, ());
            queue.roundtrip(&mut desktop).map_err(|e| say(&e))?;
            if real.version() >= 3 {
                real.release();
            }
        }

        let output = pick(&desktop.outputs, place).ok_or("which of the screens is shared is unclear")?;
        let pointer = if pointers.version() >= 2 {
            pointers.create_virtual_pointer_with_output(Some(&seat), outputs.get(output), &qh, ())
        } else if outputs.len() == 1 {
            pointers.create_virtual_pointer(Some(&seat), &qh, ())
        } else {
            return Err("this desktop can't aim at one of several screens".into());
        };

        let keymap = desktop.keymap.take().and_then(|(fd, size)| {
            let mut text = vec![0; size as usize];
            std::fs::File::from(fd).read_exact_at(&mut text, 0).ok()?;
            text.truncate(text.iter().position(|b| *b == 0).unwrap_or(text.len()));
            String::from_utf8(text).ok()
        });
        let layout = Layout::new(keymap).ok_or("the keyboard layout could not be read")?;
        let keyboard = keyboards.create_virtual_keyboard(&seat, &qh, ());
        let other = keyboards.create_virtual_keyboard(&seat, &qh, ());
        set_keymap(&keyboard, &layout.text())?;
        let plugged = uinput::Keyboard::new(all_keys());
        let mut hands = Self { conn, queue, desktop, pointer, keyboard, layout, plugged, other, began: Instant::now() };
        hands.flush()?;
        Ok(hands)
    }

    fn outputs(globals: &GlobalList, qh: &QueueHandle<Desktop>, desktop: &mut Desktop) -> Vec<wl_output::WlOutput> {
        let names: Vec<u32> =
            globals.contents().with_list(|l| l.iter().filter(|g| g.interface == "wl_output").map(|g| g.name).collect());
        let outputs: Vec<wl_output::WlOutput> =
            names.into_iter().map(|n| globals.registry().bind(n, 1, qh, ())).collect();
        desktop.outputs = vec![Place::default(); outputs.len()];
        if let Ok(m) = globals.bind::<ZxdgOutputManagerV1, _, _>(qh, 1..=3, ()) {
            for (i, o) in outputs.iter().enumerate() {
                m.get_xdg_output(o, qh, i);
            }
        }
        outputs
    }

    fn now(&self) -> u32 {
        // Wraps after 49 days, as the protocol's times do.
        self.began.elapsed().as_millis() as u32
    }

    /// Send what was asked for, and take in what the desktop said, which
    /// also tells when it is gone.
    fn flush(&mut self) -> Result<(), String> {
        self.conn.flush().map_err(|e| e.to_string())?;
        if let Some(guard) = self.queue.prepare_read() {
            // Does not wait.
            match guard.read() {
                Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                r => {
                    r.map_err(|e| e.to_string())?;
                }
            }
        }
        self.queue.dispatch_pending(&mut self.desktop).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn act(&mut self, ev: &InputEvent) -> Result<(), String> {
        let now = self.now();
        match ev {
            InputEvent::MoveTo { x, y } => {
                self.pointer.motion_absolute(now, (*x).into(), (*y).into(), 1 << 16, 1 << 16);
                self.pointer.frame();
            }
            InputEvent::MoveBy { dx, dy } => {
                self.pointer.motion(now, (*dx).into(), (*dy).into());
                self.pointer.frame();
            }
            InputEvent::Button { button, down } => {
                let code = match button {
                    Button::Left => 0x110,
                    Button::Right => 0x111,
                    Button::Middle => 0x112,
                    Button::Back => 0x113,
                    Button::Forward => 0x114,
                };
                let state = if *down { wl_pointer::ButtonState::Pressed } else { wl_pointer::ButtonState::Released };
                self.pointer.button(now, code, state);
                self.pointer.frame();
            }
            InputEvent::Scroll { dx, dy } => {
                self.pointer.axis_source(wl_pointer::AxisSource::Continuous);
                for (axis, by) in [(wl_pointer::Axis::HorizontalScroll, *dx), (wl_pointer::Axis::VerticalScroll, *dy)] {
                    if by != 0 {
                        // A wheel step, 120 here, is 15 there.
                        self.pointer.axis(now, axis, f64::from(by) / 8.0);
                    }
                }
                self.pointer.frame();
            }
            InputEvent::Key { usage, down } => {
                let Some(code) = key_code(*usage) else { return Ok(()) };
                self.key(code, *down)?;
            }
            InputEvent::Text(text) => self.type_text(text)?,
            InputEvent::StillHere => {}
        }
        self.flush()
    }

    /// A key as if on a keyboard.
    fn key(&mut self, code: u32, down: bool) -> Result<(), String> {
        let before = self.layout.modifiers();
        let after = self.layout.key(code, down);
        if let Some(k) = &mut self.plugged {
            return k.key(code, down).map_err(|e| e.to_string());
        }
        self.keyboard.key(self.now(), code, u32::from(down));
        if before != after {
            self.modifiers(after);
        }
        Ok(())
    }

    fn modifiers(&self, m: [u32; 4]) {
        self.keyboard.modifiers(m[0], m[1], m[2], m[3]);
    }

    /// Characters the layout has are typed with its keys, so that programs
    /// see an ordinary keyboard, and Ctrl held with `c` is a copy. The rest
    /// come from a keymap made for them.
    fn type_text(&mut self, text: &str) -> Result<(), String> {
        let current = self.layout.modifiers();
        let mut rest = text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).peekable();
        while let Some(c) = rest.peek().copied() {
            if let Some((code, mods)) = self.layout.typed.get(&c).copied() {
                rest.next();
                if self.plugged.is_some() && current[0] & !self.layout.shift != 0 {
                    // With Ctrl, Alt or Super it may be a shortcut of the
                    // desktop's.
                    let with = self.layout.keys_for(mods & !current[0]);
                    for k in with.iter().copied().chain([code]) {
                        self.key(k, true)?;
                    }
                    for k in [code].into_iter().chain(with.iter().rev().copied()) {
                        self.key(k, false)?;
                    }
                    continue;
                }
                // Without the locks: Caps Lock must not change it.
                self.modifiers([current[0] | mods, 0, 0, 0]);
                let now = self.now();
                self.keyboard.key(now, code, 1);
                self.keyboard.key(now, code, 0);
                self.modifiers(current);
                continue;
            }
            // As many as fit one keymap, up to the next the layout has.
            let (mut run, mut distinct) = (Vec::new(), Vec::new());
            while let Some(c) = rest.peek().copied() {
                let known = distinct.contains(&c);
                if self.layout.typed.contains_key(&c) || (!known && distinct.len() == SPARE.len()) {
                    break;
                }
                if !known {
                    distinct.push(c);
                }
                run.push(c);
                rest.next();
            }
            let Some(keymap) = keymap_for(&distinct) else { continue };
            set_keymap(&self.other, &keymap)?;
            self.other.modifiers(0, 0, 0, 0);
            for c in run {
                if let Some(code) = SPARE.zip(&distinct).find(|(_, d)| **d == c).map(|(code, _)| code) {
                    let now = self.now();
                    self.other.key(now, code, 1);
                    self.other.key(now, code, 0);
                }
            }
        }
        Ok(())
    }
}

fn set_keymap(keyboard: &ZwpVirtualKeyboardV1, text: &str) -> Result<(), String> {
    let write = || {
        let mut f = std::fs::File::from(rustix::fs::memfd_create("noscat-keymap", rustix::fs::MemfdFlags::CLOEXEC)?);
        f.write_all(text.as_bytes())?;
        f.write_all(&[0])?;
        f.seek(SeekFrom::Start(0))?;
        std::io::Result::Ok(f)
    };
    let f = write().map_err(|e| format!("a keymap could not be passed on: {e}"))?;
    let size = u32::try_from(text.len() + 1).map_err(|e| e.to_string())?;
    keyboard.keymap(wl_keyboard::KeymapFormat::XkbV1.into(), f.as_fd(), size);
    Ok(())
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Desktop {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Desktop {
    fn event(d: &mut Self, _: &wl_seat::WlSeat, ev: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = ev {
            d.keyboard = c.contains(wl_seat::Capability::Keyboard);
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Desktop {
    fn event(
        d: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        ev: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Keymap { format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1), fd, size } = ev {
            d.keymap = Some((fd, size));
        }
    }
}

impl Dispatch<ZxdgOutputV1, usize> for Desktop {
    fn event(
        d: &mut Self,
        _: &ZxdgOutputV1,
        ev: zxdg_output_v1::Event,
        i: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(o) = d.outputs.get_mut(*i) else { return };
        match ev {
            zxdg_output_v1::Event::LogicalPosition { x, y } => o.position = Some((x, y)),
            zxdg_output_v1::Event::LogicalSize { width, height } => o.size = Some((width, height)),
            _ => {}
        }
    }
}

delegate_noop!(Desktop: ignore wl_output::WlOutput);
delegate_noop!(Desktop: ZxdgOutputManagerV1);
delegate_noop!(Desktop: ZwlrVirtualPointerManagerV1);
delegate_noop!(Desktop: ZwlrVirtualPointerV1);
delegate_noop!(Desktop: ZwpVirtualKeyboardManagerV1);
delegate_noop!(Desktop: ZwpVirtualKeyboardV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_their_place() {
        // A, Z, 1, 0, Enter, /, F1, F12, Up, keypad 0 and =, F13, Ctrl.
        for (usage, code) in [
            (0x04, 30),
            (0x1d, 44),
            (0x1e, 2),
            (0x27, 11),
            (0x28, 28),
            (0x38, 53),
            (0x3a, 59),
            (0x45, 88),
            (0x52, 103),
            (0x62, 82),
            (0x67, 117),
            (0x68, 183),
            (0xe0, 29),
        ] {
            assert_eq!(key_code(usage), Some(code), "{usage:#x}");
        }
        for usage in [0, 3, 0x66, 0x74, 0xe8, u16::MAX] {
            assert_eq!(key_code(usage), None, "{usage:#x}");
        }
    }

    #[test]
    fn text_uses_the_layouts_keys() {
        let Some(mut l) = Layout::new(None) else {
            eprintln!("skipped: no keyboard layouts installed");
            return;
        };
        assert_eq!(l.typed[&'a'], (30, 0));
        assert_eq!(l.typed[&'A'], (30, 1), "with Shift");
        assert_eq!(l.typed[&'*'], (9, 1), "not the keypad's");
        assert_eq!(l.typed[&'\n'], (ENTER, 0));
        assert!(!l.typed.contains_key(&'é'));
        assert_eq!(l.key(29, true)[0], 4, "Ctrl held");
        assert_eq!(l.key(29, false), [0; 4]);
        assert_eq!(l.keys_for(l.typed[&'A'].1), [42]);
        assert!(l.keys_for(0).is_empty());

        let k = keymap_for(&['é', '😀']).unwrap();
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let k = xkb::Keymap::new_from_string(&context, k, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS)
            .unwrap();
        let s = xkb::State::new(&k);
        assert_eq!(s.key_get_utf8((SPARE.start + XKB).into()), "é");
        assert_eq!(s.key_get_utf8((SPARE.start + 1 + XKB).into()), "😀");
    }

    /// Moves, clicks, scrolls and types for real, into whatever is there:
    /// for a desktop made for it (Sway without a display, say), with a
    /// program that shows what it gets.
    #[test]
    #[ignore = "acts on the desktop it runs in"]
    fn acts_on_a_test_desktop() {
        assert!(available());
        let mut h = Hands::open(Place::default()).unwrap();
        let key = |usage, down| InputEvent::Key { usage, down };
        let text = |t: &str| InputEvent::Text(t.into());
        let left = |down| InputEvent::Button { button: Button::Left, down };
        for ev in [
            InputEvent::MoveTo { x: 1 << 15, y: 1 << 15 },
            left(true),
            left(false),
            InputEvent::Scroll { dx: 0, dy: 240 },
            text("Hello, h\u{e9}llo \u{1f600} z\u{142}oty (~1*2)\n"),
            key(0x04, true),
            key(0x04, false),
            key(0xe1, true),
            key(0x04, true),
            key(0x04, false),
            key(0xe1, false),
            key(0x28, true),
            key(0x28, false),
            key(0xe0, true),
            text("d"),
            key(0xe0, false),
        ] {
            h.act(&ev).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
    }

    #[test]
    fn a_click_lands_on_the_shared_screen() {
        let at = |position, size| Place { position, size };
        let left = at(Some((0, 0)), Some((1920, 1080)));
        let right = at(Some((1920, 0)), Some((2560, 1440)));
        assert_eq!(pick(&[left], Place::default()), Some(0));
        assert_eq!(pick(&[left, right], at(Some((1920, 0)), None)), Some(1));
        assert_eq!(pick(&[left, right], at(None, Some((1920, 1080)))), Some(0));
        assert_eq!(pick(&[left, left], at(None, Some((1920, 1080)))), None);
        assert_eq!(pick(&[left, right], Place::default()), None);
        assert_eq!(pick(&[], Place::default()), None);
    }
}
