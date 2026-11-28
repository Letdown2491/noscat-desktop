//! Files tab, like the Android Files tab: Received (the inbox folder, with
//! who sent each file) and Sent (the send history), each with its live
//! transfers on top.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::gpui::prelude::FluentBuilder as _;
use gpui_kit::gpui::{
    div, px, AnyElement, Context, Div, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_kit_assets::IconName;

use crate::palette;
use crate::paths;
use crate::state::{Session, Transfer, TransferState};

/// Bytes as a human reads them: "856 B", "3.4 MB", "1.2 GB".
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// An icon for the file's kind, from its extension.
fn file_icon(name: &str) -> IconName {
    let ext = Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "heic" | "bmp" | "svg" | "tif" | "tiff" => IconName::FileImage,
        "mp4" | "mkv" | "mov" | "webm" | "avi" | "m4v" => IconName::FilePlay,
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" => IconName::FileMusic,
        "zip" | "tar" | "gz" | "tgz" | "xz" | "zst" | "7z" | "rar" | "bz2" => IconName::FileArchive,
        "rs" | "py" | "js" | "ts" | "go" | "c" | "h" | "cpp" | "java" | "kt" | "sh" | "json" | "toml"
        | "yaml" | "yml" | "html" | "css" => IconName::FileCode,
        "txt" | "md" | "pdf" | "doc" | "docx" | "odt" | "rtf" | "csv" => IconName::FileText,
        _ => IconName::File,
    }
}

/// "12 s", "3 min", "1 h 5 min".
fn duration_text(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} s")
    } else if secs < 3600 {
        format!("{} min", secs.div_ceil(60))
    } else {
        format!("{} h {} min", secs / 3600, (secs % 3600) / 60)
    }
}

/// A transfer's measured speed, smoothed so the figure does not jitter.
struct Rate {
    bytes: u64,
    at: Instant,
    /// Bytes per second; 0 until two samples exist.
    speed: f64,
}

/// A file in the inbox folder.
#[derive(Clone)]
struct InboxFile {
    path: PathBuf,
    size: u64,
    at_ms: u64,
}

/// The inbox's finished files, newest first. Partials and the resume
/// sidecars are not files yet.
fn list_inbox(dir: &Path) -> Vec<InboxFile> {
    let mut files: Vec<InboxFile> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name.ends_with(".noscat-part") || name.ends_with(".noscat-sha") {
                return None;
            }
            let meta = e.metadata().ok().filter(|m| m.is_file())?;
            let at_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            Some(InboxFile { path: e.path(), size: meta.len(), at_ms })
        })
        .collect();
    files.sort_by(|a, b| b.at_ms.cmp(&a.at_ms));
    files
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Received,
    Sent,
}

pub struct FilesView {
    session: Entity<Session>,
    side: Side,
    /// The inbox listing, re-read at most once a second and whenever a
    /// receive finishes or a file is deleted here.
    inbox: Vec<InboxFile>,
    listed_at: Option<Instant>,
    listed_done: usize,
    /// A listing is being read on the background executor.
    listing: bool,
    /// Sent files still on disk (Send again needs the file), read with
    /// the inbox listing.
    sent_present: std::collections::HashSet<PathBuf>,
    /// The inbox file waiting for its delete confirmation.
    confirm_delete: Option<PathBuf>,
    /// Speed samples of active transfers, by (outbound, client id).
    rates: HashMap<(bool, u64), Rate>,
}

impl FilesView {
    pub fn new(session: Entity<Session>, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self {
            session,
            side: Side::Received,
            inbox: Vec::new(),
            listed_at: None,
            listed_done: 0,
            listing: false,
            sent_present: std::collections::HashSet::new(),
            confirm_delete: None,
            rates: HashMap::new(),
        }
    }

    /// Re-read the inbox (and which sent files remain) when stale, off the
    /// UI thread: the inbox is often a big folder, and render runs up to
    /// every frame during a transfer. The result re-renders.
    fn relist(&mut self, done: usize, sent: Vec<PathBuf>, cx: &mut Context<Self>) {
        let stale = self.listed_at.is_none_or(|t| t.elapsed() > Duration::from_secs(1));
        if self.listing || !(stale || done != self.listed_done) {
            return;
        }
        self.listing = true;
        self.listed_at = Some(Instant::now());
        self.listed_done = done;
        cx.spawn(async move |this, cx| {
            let (inbox, present) = cx
                .background_executor()
                .spawn(async move {
                    let present = sent.into_iter().filter(|p| p.exists()).collect();
                    (list_inbox(&paths::inbox_dir()), present)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.listing = false;
                this.inbox = inbox;
                this.sent_present = present;
                cx.notify();
            });
        })
        .detach();
    }
}

/// A transfer's state at the right of its row: an icon carrying the
/// colour and a quiet word beside it, so a list of finished transfers
/// reads calm and only problems stand out. Active transfers show their
/// percentage (the bar under the row shows the rest).
fn state_badge(t: &Transfer, muted: Hsla) -> Div {
    let pct = if t.total > 0 { t.sent * 100 / t.total } else { 0 };
    let (icon, color, word): (Option<IconName>, Hsla, String) = match t.state {
        TransferState::Active if t.sent == 0 => (None, muted, "Connecting".into()),
        TransferState::Active => (None, muted, format!("{pct}%")),
        TransferState::Done if t.outbound => (Some(IconName::CircleCheck), palette::success(), "Delivered".into()),
        TransferState::Done => (Some(IconName::CircleCheck), palette::success(), "Received".into()),
        // Incomplete is not a failure: sending the same file again resumes.
        TransferState::Partial => (Some(IconName::CirclePause), palette::warning(), "Incomplete".into()),
        TransferState::Cancelled => (Some(IconName::CircleX), muted, "Stopped".into()),
        TransferState::Failed => (Some(IconName::CircleAlert), palette::danger(), "Failed".into()),
    };
    let text = if t.state == TransferState::Failed { palette::danger() } else { muted };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .flex_shrink_0()
        .children(icon.map(|i| Icon::new(i).with_size(px(15.)).text_color(color)))
        .child(Label::new(word).text_sm().text_color(text))
}

impl Render for FilesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.read(cx);
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let transfers = session.transfers.clone();
        let name_of = |npub: &str| session.peer_name(npub);
        let done = transfers.iter().filter(|t| !t.outbound && t.state == TransferState::Done).count();
        let names: Vec<String> = transfers.iter().map(|t| name_of(&t.peer)).collect();
        let _ = session;
        let sent: Vec<PathBuf> = transfers.iter().filter(|t| t.outbound).filter_map(|t| t.path.clone()).collect();
        self.relist(done, sent, cx);
        self.sample_rates(&transfers);

        let me = cx.entity().downgrade();
        let tabs = TabBar::new("files-side")
            .underline()
            .selected_index(if self.side == Side::Received { 0 } else { 1 })
            .child(Tab::new().label("Received"))
            .child(Tab::new().label("Sent"))
            .on_click(move |i, _, cx| {
                let side = if *i == 0 { Side::Received } else { Side::Sent };
                let _ = me.update(cx, |this, cx| {
                    this.side = side;
                    this.confirm_delete = None;
                    cx.notify();
                });
            });

        let has_history = transfers.iter().any(|t| t.outbound && t.state != TransferState::Active);
        let mut list = div().id("files-list").flex().flex_col().flex_1().min_h_0().overflow_y_scroll();
        let mut rows = 0;

        // Live transfers of this side first, newest on top.
        let outbound = self.side == Side::Sent;
        for (index, t) in transfers.iter().enumerate().rev() {
            if t.outbound != outbound {
                continue;
            }
            let live_receive = !t.outbound && t.live && t.state != TransferState::Done;
            if !t.outbound && !live_receive {
                // Finished receives show as inbox files below.
                continue;
            }
            rows += 1;
            list = list.child(self.transfer_row(index, t, &names[index], cx));
        }

        if self.side == Side::Received {
            // The sender of each file this app received (the newest
            // receive of a path wins), looked up once, not per file.
            let senders: HashMap<&Path, &String> = transfers
                .iter()
                .zip(&names)
                .filter(|(t, _)| !t.outbound && t.state == TransferState::Done)
                .filter_map(|(t, n)| Some((t.path.as_deref()?, n)))
                .collect();
            for f in self.inbox.clone() {
                let from = senders.get(f.path.as_path()).map(|n| (*n).clone());
                rows += 1;
                list = list.child(self.inbox_row(rows, f, from, cx));
            }
        }

        if rows == 0 {
            let (title, hint) = match self.side {
                Side::Received => ("Nothing received yet", "Files your devices send land in your inbox folder."),
                Side::Sent => ("Nothing sent yet", "Drop a file on a device in Devices, or on a conversation."),
            };
            list = list.child(crate::ui::empty_state(IconName::FolderOpen, title, hint, muted));
        }

        div()
            .flex()
            .flex_col()
            .size_full()
            // The switch, with Clear history right-aligned on its row
            // while Sent is showing.
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .px_4()
                    .pt_2()
                    .child(tabs)
                    // The page's action for each side, at the right of the
                    // switch: the inbox folder, or clearing the history.
                    .when(self.side == Side::Received, |row| {
                        row.child(
                            Button::new("open-inbox")
                                .icon(IconName::FolderOpen)
                                .label("Open folder")
                                .compact()
                                .ml_auto()
                                .tooltip(paths::inbox_dir().display().to_string())
                                .on_click(cx.listener(|_, _, _, cx| cx.open_with_system(&paths::inbox_dir()))),
                        )
                    })
                    .when(self.side == Side::Sent, |row| {
                        row.child(
                            Button::new("clear-sent")
                                .label("Clear history")
                                .compact()
                                .ml_auto()
                                .disabled(!has_history)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.session.update(cx, |s, cx| s.clear_sent(cx));
                                })),
                        )
                    }),
            )
            .child(list)
    }
}

impl FilesView {
    /// A row's frame: file icon, then the given body.
    fn row(&self, name: &str, body: impl IntoElement, cx: &Context<Self>) -> gpui_kit::gpui::Div {
        let theme = cx.theme();
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                Icon::new(file_icon(name))
                    .with_size(px(20.))
                    .flex_shrink_0()
                    .text_color(theme.muted_foreground),
            )
            .child(body)
    }

    /// A send (any state) or a live receive, with its progress bar while
    /// active.
    fn transfer_row(&self, index: usize, t: &Transfer, peer: &str, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let state = state_badge(t, muted);
        let direction = if t.outbound { "to" } else { "from" };
        let active = t.state == TransferState::Active;
        let size = if active && t.total > 0 {
            format!("{} of {}", human_size(t.sent), human_size(t.total))
        } else {
            human_size(t.total)
        };
        let detail = match self.rate_text(t).filter(|_| active) {
            Some(rate) => format!("{direction} {peer} · {size} · {rate}"),
            None => format!("{direction} {peer} · {size} · {}", crate::timefmt::clock_with_day(t.at_ms)),
        };
        let id = t.id;
        let resendable = t.outbound && !active && t.path.as_ref().is_some_and(|p| self.sent_present.contains(p));

        let body = div()
            .flex()
            .flex_col()
            .gap_1()
            .min_w_0()
            .flex_1()
            .child(crate::ui::name(t.name.clone()).truncate())
            .child(Label::new(detail).text_sm().truncate().text_color(muted))
            // Determinate once bytes move; a sweeping bar while it connects.
            .when(active, |s| {
                let pct = if t.total > 0 { t.sent as f32 * 100.0 / t.total as f32 } else { 0.0 };
                s.child(
                    Progress::new(SharedString::from(format!("progress-{index}")))
                        .value(pct)
                        .loading(t.sent == 0),
                )
            });

        let actions = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .child(div().mr_1().child(state))
            .when(active && t.outbound, |s| {
                s.child(
                    Button::new(SharedString::from(format!("stop-{index}")))
                        .icon(IconName::Square)
                        .ghost()
                        .compact()
                        .tooltip("Stop sending")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.session.update(cx, |s, cx| s.cancel_send(id, cx));
                        })),
                )
            })
            .when(resendable && t.state != TransferState::Done, |s| {
                s.child(
                    Button::new(SharedString::from(format!("resend-{index}")))
                        .icon(IconName::RotateCw)
                        .ghost()
                        .compact()
                        .tooltip(if t.state == TransferState::Partial {
                            "Send again (resumes where it stopped)"
                        } else {
                            "Send again"
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.session.update(cx, |s, cx| s.resend(index, cx));
                        })),
                )
            });

        self.row(&t.name, div().flex().flex_row().items_center().gap_3().flex_1().min_w_0().child(body).child(actions), cx)
            .into_any_element()
    }

    /// A file in the inbox: open it, or delete it (asks first).
    fn inbox_row(&self, n: usize, f: InboxFile, from: Option<String>, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut detail = Vec::new();
        if let Some(from) = from {
            detail.push(format!("from {from}"));
        }
        detail.push(human_size(f.size));
        detail.push(crate::timefmt::clock_with_day(f.at_ms));
        let confirming = self.confirm_delete.as_deref() == Some(f.path.as_path());
        let open_path = f.path.clone();
        let show_path = f.path.clone();
        let delete_path = f.path.clone();

        // Clicking the file opens it; the name says so on hover.
        let body = div()
            .id(SharedString::from(format!("open-{n}")))
            .flex()
            .flex_col()
            .gap_1()
            .min_w_0()
            .flex_1()
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| cx.open_with_system(&open_path)))
            .child(div().hover(|s| s.underline()).child(crate::ui::name(name.clone()).truncate()))
            .child(Label::new(detail.join(" · ")).text_sm().truncate().text_color(muted));

        let actions = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .child(
                Button::new(SharedString::from(format!("show-{n}")))
                    .icon(IconName::FolderSearch)
                    .ghost()
                    .compact()
                    .tooltip("Show in folder")
                    .on_click(cx.listener(move |_, _, _, cx| cx.reveal_path(&show_path))),
            )
            .child(if confirming {
                // The second click confirms; the label says what it does.
                Button::new(SharedString::from(format!("delete-{n}")))
                    .label("Delete file")
                    .danger()
                    .compact()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm_delete = None;
                        // Gone from the list now; the disk catches up off
                        // the UI thread, then the listing is read again.
                        this.inbox.retain(|f| f.path != delete_path);
                        let path = delete_path.clone();
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().spawn(async move { std::fs::remove_file(&path) }).await.ok();
                            let _ = this.update(cx, |this, cx| {
                                this.listed_at = None;
                                cx.notify();
                            });
                        })
                        .detach();
                        cx.notify();
                    }))
            } else {
                Button::new(SharedString::from(format!("delete-{n}")))
                    .icon(IconName::Trash)
                    .ghost()
                    .compact()
                    .tooltip("Delete")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm_delete = Some(delete_path.clone());
                        cx.notify();
                    }))
            });

        self.row(&name, div().flex().flex_row().items_center().gap_3().flex_1().min_w_0().child(body).child(actions), cx)
            .into_any_element()
    }

    /// Record a speed sample for every active transfer and forget the
    /// finished ones.
    fn sample_rates(&mut self, transfers: &[Transfer]) {
        let now = Instant::now();
        let active: Vec<&Transfer> = transfers
            .iter()
            .filter(|t| t.live && t.state == TransferState::Active)
            .collect();
        self.rates.retain(|key, _| active.iter().any(|t| (t.outbound, t.id) == *key));
        for t in active {
            let rate = self.rates.entry((t.outbound, t.id)).or_insert(Rate { bytes: t.sent, at: now, speed: 0.0 });
            let dt = now.duration_since(rate.at).as_secs_f64();
            if t.sent > rate.bytes && dt >= 0.5 {
                let instant = (t.sent - rate.bytes) as f64 / dt;
                rate.speed = if rate.speed == 0.0 { instant } else { rate.speed * 0.7 + instant * 0.3 };
                rate.bytes = t.sent;
                rate.at = now;
            }
        }
    }

    /// "4.2 MB/s · 12 s left" for an active transfer, once measured.
    fn rate_text(&self, t: &Transfer) -> Option<String> {
        let rate = self.rates.get(&(t.outbound, t.id))?;
        if rate.speed <= 0.0 {
            return None;
        }
        let speed = format!("{}/s", human_size(rate.speed as u64));
        if t.total > t.sent {
            let left = ((t.total - t.sent) as f64 / rate.speed).ceil() as u64;
            Some(format!("{speed} · {} left", duration_text(left)))
        } else {
            Some(speed)
        }
    }
}
