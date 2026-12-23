//! No tray on this platform yet (macOS and Windows: the StatusNotifierItem
//! tray is freedesktop only). Closing the main window quits the app.

use gpui_kit::gpui::App;

pub fn init(_cx: &mut App) {}

pub fn set_hosting(_terminal: bool, _screen: bool) {}

pub fn available() -> bool {
    false
}
