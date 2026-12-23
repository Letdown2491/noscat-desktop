//! System tray over StatusNotifierItem (ksni), on Linux and the BSDs: the
//! node keeps running when the window closes, like the Android foreground
//! service. A click on the icon reopens the window, and its menu reopens
//! it or quits the app. Elsewhere
//! (`tray_none.rs`) there is no tray yet, and closing the window quits.

use std::sync::OnceLock;

use gpui_kit::gpui::{App, AsyncApp};
use ksni::menu::StandardItem;
use ksni::{Icon, MenuItem};

use crate::views;

/// Commands the tray sends into the GPUI app thread.
pub enum Command {
    Show,
    StopScreen,
    Quit,
}

pub struct NoscatTray {
    tx: async_channel::Sender<Command>,
    /// A member has a terminal open on this computer: the icon turns
    /// amber, so it shows even with the window closed.
    hosting: bool,
    /// A member is watching this screen: amber too, and the menu stops it.
    watched: bool,
}

static HANDLE: OnceLock<ksni::blocking::Handle<NoscatTray>> = OnceLock::new();

/// Whether the tray came up (a StatusNotifierWatcher answered). Without
/// it nothing could bring a closed window back, so closing it quits.
pub fn available() -> bool {
    HANDLE.get().is_some()
}

/// Say whether a member has a terminal open here, or watches the screen. Off the main thread:
/// the tray update waits on its D-Bus service.
pub fn set_hosting(terminal: bool, screen: bool) {
    if let Some(h) = HANDLE.get().cloned() {
        std::thread::spawn(move || {
            h.update(|t| (t.hosting, t.watched) = (terminal, screen));
        });
    }
}

impl ksni::Tray for NoscatTray {
    fn id(&self) -> String {
        crate::APP_ID.into()
    }

    fn title(&self) -> String {
        if self.watched {
            format!("{}: another device is watching this screen", crate::APP_NAME)
        } else if self.hosting {
            format!("{}: a terminal is open on this computer", crate::APP_NAME)
        } else {
            crate::APP_NAME.into()
        }
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: self.title(), ..Default::default() }
    }

    /// A left click on the icon brings the window back, as in most
    /// trays; the right click opens the menu (Show, Quit).
    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send_blocking(Command::Show);
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        // 32x32 solid noscat green (amber while hosting a terminal
        // or being watched),
        // ARGB32 network byte order.
        let pixel = if self.hosting || self.watched { [0xff, 0xf5, 0x9e, 0x0b] } else { [0xff, 0x22, 0xc5, 0x5e] };
        let mut data = Vec::with_capacity(32 * 32 * 4);
        for _ in 0..32 * 32 {
            data.extend_from_slice(&pixel);
        }
        vec![Icon { width: 32, height: 32, data }]
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut menu = Vec::new();
        if self.watched {
            menu.push(MenuItem::Standard(StandardItem {
                label: "Stop sharing this screen now".into(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.tx.send_blocking(Command::StopScreen);
                }),
                ..Default::default()
            }));
        }
        menu.extend([
            MenuItem::Standard(StandardItem {
                label: format!("Show {}", crate::APP_NAME),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.tx.send_blocking(Command::Show);
                }),
                ..Default::default()
            }),
            MenuItem::Separator,
            MenuItem::Standard(StandardItem {
                label: "Quit".into(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.tx.send_blocking(Command::Quit);
                }),
                ..Default::default()
            }),
        ]);
        menu
    }
}

/// Spawn the tray service on its own thread and the pump that applies its
/// commands on the app thread. Closing the window leaves the node running;
/// the tray is the way back in.
pub fn init(cx: &mut App) {
    let (tx, rx) = async_channel::unbounded::<Command>();
    let _ = std::thread::Builder::new().name("noscat-tray".into()).spawn(move || {
        use ksni::blocking::TrayMethods as _;
        // A missing StatusNotifierWatcher (headless, i3 without a tray,
        // ...) must not kill the app.
        match (NoscatTray { tx, hosting: false, watched: false }).spawn() {
            Ok(h) => {
                let _ = HANDLE.set(h);
            }
            Err(e) => eprintln!("tray unavailable: {e}"),
        }
    });

    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Ok(cmd) = rx.recv().await {
            match cmd {
                Command::Show => show_window(cx),
                Command::StopScreen => cx.update(views::stop_watching),
                Command::Quit => {
                    cx.update(|cx| cx.quit());
                    break;
                }
            }
        }
    })
    .detach();
}

/// Activate the main window, or reopen it.
fn show_window(cx: &mut AsyncApp) {
    cx.update(views::show_main_window);
}
