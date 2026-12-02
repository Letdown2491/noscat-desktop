//! Putting a member's shared clipboard on this computer's. A share arrives
//! whenever the member sends it, often while the window is unfocused or
//! hidden in the tray, and Wayland lets only the focused window set the
//! clipboard through the toolkit (the compositor ignores it otherwise).
//! On Wayland it goes through the data-control protocol instead, as
//! `wl-copy` does, which needs no focus (wlroots compositors, niri, KDE,
//! COSMIC). Without it (GNOME, X11, other platforms) the toolkit's
//! clipboard is used.

use gpui_kit::gpui::{App, ClipboardItem};

pub fn put(text: String, cx: &mut App) {
    #[cfg(freedesktop)]
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        use wl_clipboard_rs::copy::{MimeType, Options, Source};
        // Serves the text from its own thread until something else takes
        // the clipboard.
        let source = Source::Bytes(text.clone().into_bytes().into_boxed_slice());
        if Options::new().copy(source, MimeType::Text).is_ok() {
            return;
        }
    }
    cx.write_to_clipboard(ClipboardItem::new_string(text));
}
