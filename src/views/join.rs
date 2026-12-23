//! What a computer in no mesh shows: a choice between starting a new mesh
//! (name it, and this computer is its first device) and joining one, then
//! only the steps of the one picked.
//!
//! Joining is the desktop counterpart of the Android app's QR join. The
//! desktop has no camera, so the flow is paste: paste a mesh member's
//! pairing code, which sends that member a join request, then wait while
//! the member approves it.
//!
//! The join screen walks the steps in the order they happen: paste the code,
//! then a waiting card (countdown, what to do on the other device, and this
//! device's ID to compare), then the node starts by itself. Joining from a
//! CLI member (`noscat mesh invite`) needs this device's ID, which sits in
//! a collapsed section. A device that already belongs to a mesh sees a
//! Reconnect screen instead.

use std::time::{Duration, Instant};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::gpui::prelude::FluentBuilder as _;
use gpui_kit::gpui::{
    AppContext as _, ClipboardItem, Context, Div, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, RenderImage, StatefulInteractiveElement as _, Styled as _, Window, div, img, px,
};
use gpui_kit_assets::IconName;

use crate::mesh as mesh_helpers;
use crate::paths;
use crate::state::Session;

/// How long a join request waits for the member's approval.
const JOIN_TIMEOUT_SECS: u64 = 120;

/// The name a new mesh starts with; people can type their own.
const DEFAULT_MESH_NAME: &str = "Home";

/// Which part shows on a computer in no mesh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Choose,
    Create,
    Join,
}

/// How far through the join flow we are; drives which card shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    /// The join request is out; the member has until the deadline.
    Waiting {
        since: Instant,
    },
    /// The wait ran out without an approval: not an error, the member may
    /// just not have seen the request yet.
    TimedOut,
}

/// Render `text` as a QR code image (white background, quiet zone included).
/// The device ID as a scannable QR. Shared by the join screen and the
/// Settings device ID card.
///
/// Cached by text: GPUI keeps each image in its GPU atlas until it is
/// dropped from a window by hand, so a new image per render (the join
/// countdown re-renders every second) grew it without end. The same code
/// gets the same image back.
pub fn qr_image(text: &str) -> Option<std::sync::Arc<RenderImage>> {
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<(String, std::sync::Arc<RenderImage>)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    if let Some(hit) = CACHE.with_borrow(|c| c.iter().find(|(t, _)| t == text).map(|(_, i)| i.clone())) {
        return Some(hit);
    }
    let image = render_qr(text)?;
    CACHE.with_borrow_mut(|c| {
        // The device ID and the pairing code: a couple at most.
        if c.len() >= 4 {
            c.remove(0);
        }
        c.push((text.to_string(), image.clone()));
    });
    Some(image)
}

fn render_qr(text: &str) -> Option<std::sync::Arc<RenderImage>> {
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    let colors = code.to_colors();
    let modules = code.width();
    let quiet: u32 = 4;
    let scale: u32 = 8;
    let dim = (modules as u32 + quiet * 2) * scale;
    let mut buf = image::RgbaImage::from_pixel(dim, dim, image::Rgba([255, 255, 255, 255]));
    for (y, row) in colors.chunks(modules).enumerate() {
        for (x, color) in row.iter().enumerate() {
            if *color == qrcode::Color::Dark {
                for dy in 0..scale {
                    for dx in 0..scale {
                        buf.put_pixel(
                            (x as u32 + quiet) * scale + dx,
                            (y as u32 + quiet) * scale + dy,
                            image::Rgba([0, 0, 0, 255]),
                        );
                    }
                }
            }
        }
    }
    Some(std::sync::Arc::new(RenderImage::new([image::Frame::new(buf)])))
}

/// Normalize what the user pasted into the join target: a pairing code that
/// names relays (a private mesh's) stays whole, since the join goes through
/// those relays; any other pairing code becomes the member's bare ID.
/// `None` when it is not a pairing code at all.
fn join_target(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let pk = noscat_client::parse_pairing_target(raw).ok()?;
    if !noscat_client::parse_pairing_relays(raw).is_empty() {
        return Some(raw.to_string());
    }
    use nostr::nips::nip19::ToBech32 as _;
    Some(pk.to_bech32().unwrap_or_else(|_| raw.to_string()))
}

pub struct JoinView {
    session: Entity<Session>,
    screen: Screen,
    name_input: Entity<InputState>,
    /// The new mesh is being created.
    creating: bool,
    code_input: Entity<InputState>,
    phase: Phase,
    /// The code both screens show for this request, once worked out.
    code: Option<String>,
    /// A real failure (not a timeout), shown under the form.
    error: Option<String>,
    /// The "Joining from a CLI device?" section is open.
    show_cli: bool,
    /// The device ID was copied to the clipboard.
    copied: bool,
}

impl JoinView {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let code_input = cx.new(|cx| InputState::new(window, cx).placeholder("Paste the pairing code here"));
        // Re-render as the code is typed (the button enables once it
        // parses), and Enter submits.
        cx.subscribe_in(&code_input, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::Change => {
                this.error = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.request_join(cx),
            _ => {}
        })
        .detach();
        let name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Mesh name").default_value(DEFAULT_MESH_NAME));
        cx.subscribe_in(&name_input, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::Change => {
                this.error = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.create_mesh(cx),
            _ => {}
        })
        .detach();
        Self {
            session,
            screen: Screen::Choose,
            name_input,
            creating: false,
            code_input,
            phase: Phase::Idle,
            code: None,
            error: None,
            show_cli: false,
            copied: false,
        }
    }

    fn show(&mut self, screen: Screen, cx: &mut Context<Self>) {
        self.screen = screen;
        self.error = None;
        // A request that ran out belongs to the visit that sent it.
        self.phase = Phase::Idle;
        self.code = None;
        cx.notify();
    }

    /// Start a new mesh in the background; then the node starts and the
    /// root view flips to the tabs, where Devices offers Invite a device.
    fn create_mesh(&mut self, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().trim().to_string();
        if self.creating || name.is_empty() {
            return;
        }
        self.error = None;
        self.creating = true;
        cx.notify();
        let session = self.session.clone();
        let dir = paths::mesh_dir();
        cx.spawn(async move |this, cx| {
            let mesh = name.clone();
            let outcome = cx.background_executor().spawn(async move { mesh_helpers::create(&dir, &mesh) }).await;
            let _ = this.update(cx, |t, cx| {
                t.creating = false;
                match outcome {
                    Ok(()) => {
                        t.show(Screen::Choose, cx);
                        session.update(cx, |s, cx| s.mesh_created(name, cx));
                    }
                    Err(e) => t.error = Some(format!("Could not create the mesh: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Send the join request to the pasted member and wait for its
    /// approval in the background; on success the node starts and the
    /// root view flips to the tabs.
    fn request_join(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Waiting { .. }) {
            return;
        }
        let Some(owner) = join_target(&self.code_input.read(cx).value()) else {
            self.error = Some(
                "That is not a pairing code. Copy it from Invite a device on a \
                 device in the mesh."
                    .into(),
            );
            cx.notify();
            return;
        };
        self.error = None;
        // Never the code of an earlier attempt, with another device.
        self.code = None;
        self.phase = Phase::Waiting { since: Instant::now() };
        cx.notify();

        // The other screen shows the same code. Slow on purpose, so not here.
        let me = self.session.read(cx).my_npub.clone();
        let target = owner.clone();
        cx.spawn(async move |this, cx| {
            let code = cx
                .background_executor()
                .spawn(async move {
                    let me = match me {
                        Some(me) => me,
                        None => mesh_helpers::device_npub(&paths::mesh_dir()).ok()?,
                    };
                    noscat_client::pairing_code(&me, &target).ok()
                })
                .await;
            let _ = this.update(cx, |t, cx| {
                t.code = code;
                cx.notify();
            });
        })
        .detach();

        // Tick once a second for the countdown while waiting.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let waiting = this
                    .update(cx, |t, cx| {
                        cx.notify();
                        matches!(t.phase, Phase::Waiting { .. })
                    })
                    .unwrap_or(false);
                if !waiting {
                    break;
                }
            }
        })
        .detach();

        let session = self.session.clone();
        let dir = paths::mesh_dir();
        cx.spawn(async move |this, cx| {
            let joined = cx.background_executor().spawn(async move {
                mesh_helpers::prepare(&dir, Some(&owner))?;
                mesh_helpers::join(&dir, JOIN_TIMEOUT_SECS, &owner)
            });
            let outcome = joined.await;
            let _ = this.update(cx, |t, cx| {
                match outcome {
                    Ok(_) => {
                        t.show(Screen::Choose, cx);
                        session.update(cx, |s, cx| s.start_node(cx));
                    }
                    Err(e) if e.to_string().contains("no invitation arrived in time") => {
                        t.phase = Phase::TimedOut;
                    }
                    Err(e) => {
                        t.phase = Phase::Idle;
                        t.error = Some(format!("Could not join: {e}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// A numbered step's card frame.
fn card(cx: &Context<JoinView>) -> Div {
    let theme = cx.theme();
    crate::ui::card_frame(theme.border, Some(theme.secondary)).gap_3().w_full().p_5()
}

fn step_title(n: usize, text: &str, cx: &Context<JoinView>) -> Div {
    let theme = cx.theme();
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .size(px(22.))
                .rounded_full()
                .bg(theme.primary)
                .child(Label::new(n.to_string()).text_xs().text_color(theme.primary_foreground)),
        )
        .child(Label::new(text.to_string()).text_size(px(15.)))
}

impl JoinView {
    /// One of the two ways in: what it is for, and its button.
    fn render_option(
        &self,
        icon: IconName,
        title: &'static str,
        text: &'static str,
        button: Button,
        cx: &mut Context<Self>,
    ) -> Div {
        let muted = cx.theme().muted_foreground;
        card(cx)
            .flex_1()
            .min_w_0()
            .child(Icon::new(icon).with_size(px(24.)).text_color(cx.theme().primary))
            .child(Label::new(title).text_size(px(15.)).font_weight(gpui_kit::gpui::FontWeight::SEMIBOLD))
            .child(div().flex_1().child(Label::new(text).text_sm().text_color(muted)))
            .child(div().flex().child(button))
    }

    fn render_choose(&self, cx: &mut Context<Self>) -> Div {
        let create = Button::new("choose-create")
            .label("Create a mesh")
            .primary()
            .on_click(cx.listener(|this, _, _, cx| this.show(Screen::Create, cx)));
        let join = Button::new("choose-join")
            .label("Join a mesh")
            .primary()
            .on_click(cx.listener(|this, _, _, cx| this.show(Screen::Join, cx)));
        let first = self.render_option(
            IconName::Plus,
            "This is my first device",
            "Start a new mesh here, then add your phone and other computers to it.",
            create,
            cx,
        );
        let another = self.render_option(
            IconName::QrCode,
            "I already have a mesh",
            "Add this computer to it with a pairing code from one of your devices.",
            join,
            cx,
        );
        div().flex().flex_row().gap_4().w_full().child(first).child(another)
    }

    fn render_create(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let empty = self.name_input.read(cx).value().trim().is_empty();
        card(cx)
            .child(Label::new("Name your mesh").text_size(px(15.)))
            .child(Label::new("Every device you add shows this name.").text_sm().text_color(muted))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.name_input).disabled(self.creating)))
                    .child(
                        Button::new("create")
                            .label(if self.creating { "Creating..." } else { "Create" })
                            .primary()
                            .disabled(empty || self.creating)
                            .on_click(cx.listener(|this, _, _, cx| this.create_mesh(cx))),
                    ),
            )
            .children(self.error.clone().map(|e| {
                let e = self.session.read(cx).scrub_npubs(&e);
                Label::new(e).text_sm().text_color(crate::palette::danger())
            }))
    }

    /// Back to the choice, not while something is under way.
    fn render_back(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.creating || matches!(self.phase, Phase::Waiting { .. });
        div().w_full().flex().child(
            Button::new("back")
                .icon(IconName::ArrowLeft)
                .label("Back")
                .ghost()
                .compact()
                .disabled(busy)
                .on_click(cx.listener(|this, _, _, cx| this.show(Screen::Choose, cx))),
        )
    }

    /// Step 1: paste the code (the form), or what was sent while waiting.
    fn render_paste(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let valid = join_target(&self.code_input.read(cx).value()).is_some();
        let waiting = matches!(self.phase, Phase::Waiting { .. });
        card(cx)
            .child(step_title(1, "Paste a pairing code from a device in the mesh", cx))
            .child(
                Label::new(
                    "On that device, press Invite a device and copy its pairing code. On a \
                     computer running the Noscat CLI, run noscat mesh qr.",
                )
                .text_sm()
                .text_color(theme.muted_foreground),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.code_input).disabled(waiting)))
                    .child(
                        Button::new("join")
                            .label("Request to join")
                            .primary()
                            .disabled(!valid || waiting)
                            .on_click(cx.listener(|this, _, _, cx| this.request_join(cx))),
                    ),
            )
            .children(self.error.clone().map(|e| {
                let e = self.session.read(cx).scrub_npubs(&e);
                Label::new(e).text_sm().text_color(crate::palette::danger())
            }))
    }

    /// Step 2: approve on the other device. Live while waiting, with the
    /// countdown; after a timeout it offers to keep waiting.
    fn render_approve(&self, short: &str, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let active = !matches!(self.phase, Phase::Idle);
        let mut c = card(cx)
            .when(!active, |c| c.opacity(0.55))
            .child(step_title(2, "Approve it on that device", cx))
            .child(
                Label::new(
                    "Its Devices page shows a request. Press Approve there only if it shows \
                     the same code as here."
                        .to_string(),
                )
                .text_sm()
                .text_color(theme.muted_foreground),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(Label::new("Code").text_sm().text_color(theme.muted_foreground))
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded(px(6.))
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                Label::new(self.code.clone().unwrap_or_else(|| "---- ----".into()))
                                    .text_size(px(20.))
                                    .font_weight(gpui_kit::gpui::FontWeight::SEMIBOLD),
                            ),
                    ),
            )
            // A code that names devices comes from one with a relay of its
            // own, so never from an older Noscat.
            .when(!self.code_input.read(cx).value().contains(".noscat"), |c| {
                c.child(
                    Label::new(format!("A device with an older Noscat shows this ID instead: {short}"))
                        .text_xs()
                        .text_color(theme.muted_foreground),
                )
            });

        match self.phase {
            Phase::Waiting { since } => {
                let left = JOIN_TIMEOUT_SECS.saturating_sub(since.elapsed().as_secs());
                let elapsed_pct = since.elapsed().as_secs_f32() * 100.0 / JOIN_TIMEOUT_SECS as f32;
                c = c.child(Progress::new("join-wait").value(elapsed_pct.min(100.0))).child(
                    Label::new(format!(
                        "Waiting for approval, {}:{:02} left. This computer connects \
                             by itself once approved.",
                        left / 60,
                        left % 60
                    ))
                    .text_sm()
                    .text_color(theme.muted_foreground),
                );
            }
            Phase::TimedOut => {
                c = c.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .child(Label::new("No approval yet. The request may not have been seen.").text_sm().flex_1())
                        .child(
                            Button::new("keep-waiting")
                                .label("Keep waiting")
                                .primary()
                                .compact()
                                .on_click(cx.listener(|this, _, _, cx| this.request_join(cx))),
                        ),
                );
            }
            Phase::Idle => {}
        }
        c
    }

    /// Collapsed help for inviting from a CLI member: this device's QR and
    /// a copy action, plus the command that uses it.
    fn render_cli(&self, id: &str, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let mut section = div().flex().flex_col().gap_3().w_full().child(
            div()
                .id("toggle-cli")
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .text_color(theme.muted_foreground)
                .hover(|s| s.text_color(theme.foreground))
                .child(
                    Icon::new(if self.show_cli { IconName::ChevronDown } else { IconName::ChevronRight })
                        .with_size(px(14.)),
                )
                .child(Label::new("Inviting from the Noscat CLI instead?").text_sm())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_cli = !this.show_cli;
                    cx.notify();
                })),
        );
        if !self.show_cli {
            return section;
        }
        let qr = qr_image(id);
        section = section.child(
            card(cx)
                .flex_row()
                .items_center()
                .gap_5()
                .children(
                    qr.map(|qr| div().flex_shrink_0().rounded(px(6.)).overflow_hidden().child(img(qr).size(px(148.)))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .min_w_0()
                        .child(
                            Label::new(
                                "Request to join above first, so this computer is \
                                 waiting. Then, on the CLI device, run:",
                            )
                            .text_sm()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded(px(6.))
                                .bg(theme.background)
                                .border_1()
                                .border_color(theme.border)
                                .child(Label::new("noscat mesh invite <device ID>").text_sm()),
                        )
                        .child(
                            div().child(
                                Button::new("copy-id")
                                    .icon(if self.copied { IconName::Check } else { IconName::Copy })
                                    .label(if self.copied { "Copied" } else { "Copy device ID" })
                                    .compact()
                                    .on_click(cx.listener({
                                        let id = id.to_string();
                                        move |this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(id.clone()));
                                            this.copied = true;
                                            cx.notify();
                                        }
                                    })),
                            ),
                        ),
                ),
        );
        section
    }

    /// A device already in a mesh, offline: one button back in. While it
    /// connects (on its own at launch, or after Connect), it says so.
    fn render_reconnect(&self, starting: bool, mesh: Option<String>, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        if starting {
            let target = mesh.map(|m| format!("Connecting to {m}...")).unwrap_or_else(|| "Connecting...".into());
            return div()
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .pt_16()
                .child(Spinner::new().with_size(px(28.)).color(theme.muted_foreground))
                .child(crate::ui::page_title(target))
                .child(
                    Label::new("Reaching the mesh's relays and your devices.")
                        .text_sm()
                        .text_color(theme.muted_foreground),
                );
        }
        div()
            .pt_16()
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .child(Icon::new(IconName::WifiOff).with_size(px(32.)).text_color(theme.muted_foreground))
            .child(crate::ui::page_title("Offline"))
            .child(
                Label::new("This computer is still in its mesh. Connect to reach your devices again.")
                    .text_sm()
                    .text_color(theme.muted_foreground),
            )
            .child(
                Button::new("connect")
                    .label(if starting { "Connecting..." } else { "Connect" })
                    .primary()
                    .disabled(starting)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.session.update(cx, |s, cx| s.start_node(cx));
                    })),
            )
    }
}

impl Render for JoinView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.read(cx);
        let has_mesh = session.in_mesh || !session.roster.is_empty();
        let starting = session.starting;
        let id = session.my_npub.clone().unwrap_or_default();
        let short = crate::state::short_id(&id);
        let mesh_name = session.settings.mesh_name.clone();
        let theme = cx.theme().clone();

        let column = div().flex().flex_col().items_center().gap_4().w_full().max_w(px(560.)).mx_auto().px_4().py_10();

        let column = if has_mesh {
            column.child(self.render_reconnect(starting, mesh_name, cx))
        } else {
            let head = |title: &'static str, text: &'static str| {
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .pb_2()
                    .child(crate::ui::page_title(title))
                    .child(Label::new(text).text_sm().text_color(theme.muted_foreground))
            };
            match self.screen {
                Screen::Choose => column
                    .child(head("Welcome to Noscat", "Your devices, joined in one private mesh."))
                    .child(self.render_choose(cx)),
                Screen::Create => column
                    .child(self.render_back(cx))
                    .child(head("Create a mesh", "This computer becomes its first device."))
                    .child(self.render_create(cx)),
                Screen::Join => column
                    .child(self.render_back(cx))
                    .child(head("Join a mesh", "A device already in the mesh lets this one in."))
                    .child(self.render_paste(cx))
                    .child(self.render_approve(&short, cx))
                    .child(self.render_cli(&id, cx)),
            }
        };

        div().id("join-flow").size_full().overflow_y_scroll().child(column)
    }
}
