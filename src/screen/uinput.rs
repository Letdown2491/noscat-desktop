//! A keyboard made in the kernel, which the desktop takes for one that was
//! plugged in. niri checks its own shortcuts (Super and a key) only for
//! those: keys of a virtual keyboard go straight to the focused window.
//!
//! Needs write access to `/dev/uinput`, which some systems give the user at
//! the screen (a udev `uaccess` rule, often there for game controllers).
//! Without it the virtual keyboard has to do.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::time::{Duration, Instant};

// From linux/uinput.h: _IOW and _IO of 'U', the same on every architecture
// this is built for (x86_64, aarch64).
const UI_DEV_CREATE: u32 = 0x5501;
const UI_DEV_SETUP: u32 = 0x405c_5503;
const UI_SET_EVBIT: u32 = 0x4004_5564;
const UI_SET_KEYBIT: u32 = 0x4004_5565;
const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const BUS_VIRTUAL: u16 = 6;
/// The desktop takes a moment to notice a new keyboard; keys before that
/// are lost.
const NOTICED: Duration = Duration::from_millis(600);

/// `struct uinput_setup`.
#[repr(C)]
struct Setup {
    bus: u16,
    vendor: u16,
    product: u16,
    version: u16,
    name: [u8; 80],
    ff_effects_max: u32,
}

/// The keyboard; it is gone when dropped.
pub struct Keyboard {
    file: File,
    made: Instant,
}

impl Keyboard {
    /// `None`: not allowed here.
    pub fn new(keys: impl Iterator<Item = u32>) -> Option<Self> {
        let file = OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open("/dev/uinput").ok()?;
        let fd = file.as_raw_fd();
        // SAFETY: `fd` is open; these take an int by value.
        let set = |what: u32, value: u32| unsafe { libc::ioctl(fd, what as _, value as libc::c_int) == 0 };
        if !set(UI_SET_EVBIT, EV_KEY.into()) {
            return None;
        }
        for k in keys {
            set(UI_SET_KEYBIT, k);
        }
        let mut setup = Setup { bus: BUS_VIRTUAL, vendor: 0, product: 0, version: 1, name: [0; 80], ff_effects_max: 0 };
        let name = b"Noscat remote keyboard";
        setup.name[..name.len()].copy_from_slice(name);
        // SAFETY: `setup` is the struct the first reads, and lives past it;
        // the second takes nothing.
        let made = unsafe {
            libc::ioctl(fd, UI_DEV_SETUP as _, &raw const setup) == 0 && libc::ioctl(fd, UI_DEV_CREATE as _) == 0
        };
        made.then(|| Self { file, made: Instant::now() })
    }

    /// Press or let go of a key, by the kernel's code.
    pub fn key(&mut self, code: u32, down: bool) -> std::io::Result<()> {
        std::thread::sleep(NOTICED.saturating_sub(self.made.elapsed()));
        let code = u16::try_from(code).unwrap_or_default();
        let mut out = Vec::new();
        for (kind, code, value) in [(EV_KEY, code, i32::from(down)), (EV_SYN, 0, 0)] {
            // `struct input_event`: the time, which the kernel fills in.
            out.resize(out.len() + size_of::<libc::timeval>(), 0);
            out.extend(kind.to_ne_bytes());
            out.extend(code.to_ne_bytes());
            out.extend(value.to_ne_bytes());
        }
        self.file.write_all(&out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_structs_are_the_kernels() {
        // The ioctl's number has the size in it.
        assert_eq!(size_of::<Setup>(), (UI_DEV_SETUP as usize >> 16) & 0x3fff);
        assert_eq!(size_of::<libc::input_event>(), size_of::<libc::timeval>() + 8);
    }

    /// Makes the keyboard on this computer and taps Shift, which does
    /// nothing by itself.
    #[test]
    #[ignore = "adds a keyboard to the computer it runs on"]
    fn the_desktop_gets_a_keyboard() {
        let mut k = Keyboard::new([42].into_iter()).expect("no access to /dev/uinput");
        k.key(42, true).unwrap();
        k.key(42, false).unwrap();
        let devices = std::fs::read_to_string("/proc/bus/input/devices").unwrap();
        assert!(devices.contains("Noscat remote keyboard"));
    }
}
