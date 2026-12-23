//! Settings tab, grouped into cards: This computer (name, pairing code),
//! Network (relays, reachability, port, the mesh's STUN servers, how the keys are
//! kept), Access (who may do what to this computer), Appearance,
//! Storage (folders, openable), and the danger zone: Disconnect
//! (reversible, so immediate) and Forget mesh (behind a confirm dialog).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::gpui::prelude::FluentBuilder as _;
use gpui_kit::gpui::{
    AnyElement, AppContext as _, Context, Div, Entity, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_kit_assets::IconName;

use crate::app::Tab;
use crate::palette;
use crate::paths;
use crate::state::relays::{fallback_text, reach_text, relay_text, setup_text, stun_text};
use crate::state::{RunMode, Session};

/// How long "Saved" shows after a rename.
const SAVED_FOR: Duration = Duration::from_secs(2);

/// Longest path shown whole; longer ones lose their middle.
const PATH_CHARS: usize = 44;

pub struct SettingsView {
    session: Entity<Session>,
    name_input: Entity<InputState>,
    /// The reachability setup steps are open.
    show_reach_help: bool,
    /// When the name was last saved, for the "Saved" confirmation.
    saved_at: Option<Instant>,
    stun_input: Entity<InputState>,
    /// The STUN list the input was last filled from.
    stun_seen: Option<Vec<String>>,
}

/// "/var/home/me/.local/share/noscat-desktop" as
/// "/var/home/me/.lo...noscat-desktop": the start says where, the end
/// says what.
fn middle(path: &std::path::Path) -> String {
    let text = path.display().to_string();
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= PATH_CHARS {
        return text;
    }
    let keep = (PATH_CHARS - 3) / 2;
    let head: String = chars[..keep].iter().collect();
    let tail: String = chars[chars.len() - keep..].iter().collect();
    format!("{head}...{tail}")
}

/// A card with its label above.
fn card(title: &str, rows: Vec<AnyElement>, border: Hsla, surface: Hsla, muted: Hsla) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().px_1().child(crate::ui::section_label(title.to_uppercase(), muted)))
        .child(crate::ui::card(rows, border, Some(surface)))
}

/// A setting: its title and description, its control on the right.
fn row(title: &str, description: Option<String>, control: impl IntoElement, muted: Hsla) -> Div {
    crate::ui::row(
        None,
        Label::new(title.to_string()),
        description.map(|d| Label::new(d).text_sm().text_color(muted)),
        control,
    )
}

impl SettingsView {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial = session.read(cx).settings.device_name.clone();
        let name_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("device name");
            state.set_value(initial, window, cx);
            state
        });
        // Save enables as the name changes; Enter saves.
        cx.subscribe_in(&name_input, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => this.save_name(cx),
            _ => {}
        })
        .detach();
        let stun_input = cx.new(|cx| InputState::new(window, cx).placeholder("None set (ip:port, ...)"));
        cx.subscribe_in(&stun_input, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => this.save_stun(cx),
            _ => {}
        })
        .detach();
        Self { session, name_input, show_reach_help: false, saved_at: None, stun_input, stun_seen: None }
    }

    fn typed_stun(&self, cx: &Context<Self>) -> Vec<String> {
        self.stun_input
            .read(cx)
            .value()
            .split([',', ' '])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    }

    fn save_stun(&mut self, cx: &mut Context<Self>) {
        let list = self.typed_stun(cx);
        if Some(&list) == self.stun_seen.as_ref() {
            return;
        }
        self.session.update(cx, |s, cx| s.set_mesh_stun(list, cx));
    }

    /// The Access card (0.10.0): one summary line and Open Access; the
    /// rules themselves are on the Access page.
    fn access_card(&self, border: Hsla, surface: Hsla, muted: Hsla, cx: &mut Context<Self>) -> Div {
        let session = self.session.read(cx);
        let connected = session.mode != RunMode::Stopped;
        let own = session.control.custom.len();
        let blocked = session.control.blocked.len();
        let waiting = session.control.asks.len();
        let mut parts = Vec::new();
        match own {
            0 => parts.push("Every device follows the defaults".to_string()),
            1 => parts.push("1 device with its own rules".to_string()),
            n => parts.push(format!("{n} devices with their own rules")),
        }
        if blocked > 0 {
            parts.push(format!("{blocked} blocked"));
        }
        if waiting > 0 {
            parts.push(format!("{waiting} waiting"));
        }
        let detail =
            if connected { parts.join(", ") } else { "Connect to see and change who may do what here.".to_string() };
        let open = Button::new("settings-open-access").label("Open Access").compact().disabled(!connected).on_click(
            cx.listener(|this, _, _, cx| {
                this.session.update(cx, |s, cx| s.set_tab(Tab::Access, cx));
            }),
        );
        card(
            "Access",
            vec![row("Who may do what here", Some(detail), open, muted).into_any_element()],
            border,
            surface,
            muted,
        )
    }

    fn save_name(&mut self, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().trim().to_string();
        if name.is_empty() || name == self.session.read(cx).settings.device_name {
            return;
        }
        self.session.update(cx, |s, cx| s.set_device_name(name, cx));
        self.saved_at = Some(Instant::now());
        cx.notify();
        // Take the confirmation down again.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVED_FOR).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn confirm_drop_relays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let session = session.clone();
            alert
                .title("Remove the fallback relay?")
                .description(
                    "Your devices don't need it. It only helps a device that lost touch with all the others \
                     find them again. This applies to every device in the mesh.",
                )
                .show_cancel(true)
                .ok_text("Remove")
                .on_ok(move |_, _, cx| {
                    session.update(cx, |s, cx| s.drop_last_resort(cx));
                    true
                })
        });
    }

    /// `anyway`: after a failed try, since the other devices may be gone for
    /// good.
    fn confirm_forget(&mut self, anyway: bool, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let session = session.clone();
            alert
                .title(if anyway { "Forget without telling the others?" } else { "Forget this mesh?" })
                .description(if anyway {
                    "The other members keep listing this computer until you remove it on one of them. \
                     Its identity, chats and mesh data here are deleted. Received files stay. To come \
                     back, join again as a new device."
                } else {
                    "The other members are asked to remove this computer, then its identity, \
                     chats and mesh data here are deleted. Received files stay. To come back, \
                     join again as a new device."
                })
                .show_cancel(true)
                .ok_text("Forget mesh")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    session.update(cx, |s, cx| s.forget(anyway, cx));
                    true
                })
        });
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The Devices page's Rename opens Settings with the name focused.
        if self.session.read(cx).focus_name {
            self.session.update(cx, |s, _| s.focus_name = false);
            self.name_input.update(cx, |i, cx| i.focus(window, cx));
        }

        // The setup steps name this computer's address. Looked up again
        // after a restart, which the switch above them causes.
        if self.show_reach_help && self.session.read(cx).relays.address.is_none() {
            self.session.update(cx, |s, cx| s.find_address(cx));
        }

        // Fill the STUN field when the list arrives or changes elsewhere.
        let stun = self.session.read(cx).control.stun.clone();
        if self.stun_seen.as_ref() != Some(&stun) && self.session.read(cx).control.defaults.is_some() {
            let text = stun.join(", ");
            self.stun_input.update(cx, |i, cx| i.set_value(text, window, cx));
            self.stun_seen = Some(stun);
        }
        let stun_typed = self.typed_stun(cx);
        let theme = cx.theme().clone();
        let (border, surface, muted) = (theme.border, theme.secondary, theme.muted_foreground);
        let access = self.access_card(border, surface, muted, cx);
        let session = self.session.read(cx);
        let connected = session.mode != RunMode::Stopped;
        let forgetting = session.forgetting;
        let forget_failed = session.forget_failed;
        let stopped = session.mode == RunMode::Stopped;

        // This computer: its name, and the code that lets a device join.
        let typed = self.name_input.read(cx).value().trim().to_string();
        let changed = !typed.is_empty() && typed != session.settings.device_name;
        let saved = self.saved_at.is_some_and(|t| t.elapsed() < SAVED_FOR);
        let name_row = div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_3()
            .child(Label::new("Name"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().max_w(px(280.)).child(Input::new(&self.name_input)))
                    .child(
                        Button::new("save-name")
                            .label("Save")
                            .primary()
                            .compact()
                            .disabled(!changed)
                            .on_click(cx.listener(|this, _, _, cx| this.save_name(cx))),
                    )
                    .when(saved && !changed, |r| {
                        r.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .text_color(palette::success())
                                .child(Icon::new(IconName::Check).with_size(px(14.)))
                                .child(Label::new("Saved").text_sm()),
                        )
                    }),
            )
            .child(Label::new("How other devices see this computer.").text_sm().text_color(muted));
        let pairing_row = row(
            "Pairing code",
            Some("A new device scans or pastes it to ask to join.".into()),
            Button::new("show-pairing")
                .icon(IconName::QrCode)
                .label("Show pairing code")
                .compact()
                .disabled(!connected)
                .on_click(cx.listener(|this, _, window, cx| {
                    crate::views::devices::open_pairing_dialog(&this.session, window, cx);
                })),
            muted,
        );
        let this_computer = card(
            "This computer",
            vec![name_row.into_any_element(), pairing_row.into_any_element()],
            border,
            surface,
            muted,
        );

        // Network: reachability (setup behind a disclosure), the port, and
        // how the device keys are kept.
        let name = |npub: &str| session.peer_name(npub);
        let relays = session.relays.status.as_ref().filter(|_| session.in_mesh && connected);
        let relay_rows: Vec<AnyElement> = match relays {
            Some(s) if !s.built_in => {
                let (value, what) = relay_text(s, session.roster.len(), name);
                vec![row("Relays", Some(what), Label::new(value).text_sm().text_color(muted), muted).into_any_element()]
            }
            Some(s) => fallback_text(s)
                .map(|(title, what)| {
                    row(
                        title,
                        Some(what.into()),
                        Button::new("drop-relays")
                            .label("Remove...")
                            .compact()
                            .on_click(cx.listener(|this, _, window, cx| this.confirm_drop_relays(window, cx))),
                        muted,
                    )
                    .into_any_element()
                })
                .into_iter()
                .collect(),
            None => Vec::new(),
        };
        let reachable_on = session.settings.reachable;
        let mut reach_row = div().flex().flex_col().child(row(
            "Reachable from the internet",
            Some(reach_text(reachable_on, &session.roster, session.my_npub.as_deref(), name)),
            Switch::new("reachable").checked(reachable_on).disabled(session.starting).on_click({
                let session = self.session.clone();
                move |on, _, cx| {
                    let on = *on;
                    session.update(cx, |s, cx| s.set_reachable(on, cx));
                }
            }),
            muted,
        ));
        reach_row = reach_row.child(
            div()
                .px_4()
                .pb_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .id("reach-help")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .cursor_pointer()
                        .text_color(muted)
                        .hover(|s| s.text_color(theme.foreground))
                        .child(
                            Icon::new(if self.show_reach_help {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .with_size(px(14.)),
                        )
                        .child(Label::new("How to set this up").text_sm())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_reach_help = !this.show_reach_help;
                            // It may be on another network than last time.
                            this.session.update(cx, |s, _| s.relays.address = None);
                            cx.notify();
                        })),
                )
                .when(self.show_reach_help, |d| {
                    d.child(
                        Label::new(if session.relays.looking {
                            "Looking for this computer's address...".to_string()
                        } else {
                            setup_text(session.relays.address.as_ref())
                        })
                        .text_sm()
                        .text_color(muted),
                    )
                }),
        );
        let port = match (connected, session.listen_port) {
            (true, Some(port)) => format!("UDP {port}"),
            (true, None) => "Not bound yet".into(),
            (false, _) => "Not running".into(),
        };
        let port_row = row("Listening port", None, Label::new(port).text_sm().text_color(muted), muted);
        let (keys, keys_detail) = match crate::keystore::status() {
            crate::keystore::Storage::Sealed => {
                ("Encrypted".to_string(), "The key is in the system keyring.".to_string())
            }
            crate::keystore::Storage::Plain(why) => ("Not encrypted".to_string(), why.to_string()),
            crate::keystore::Storage::Locked(why) => ("Key unavailable".to_string(), why.to_string()),
        };
        let keys_row = row("Device keys", Some(keys_detail), Label::new(keys).text_sm().text_color(muted), muted);
        let stun_set = self.stun_seen.as_ref().is_some_and(|l| !l.is_empty());
        let stun_row = relays.and_then(|s| stun_text(s, stun_set)).map(|what| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .px_4()
                .py_3()
                .child(Label::new("STUN servers"))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().max_w(px(360.)).child(Input::new(&self.stun_input).disabled(!connected)))
                        .child(
                            Button::new("save-stun")
                                .label("Save")
                                .compact()
                                .disabled(!connected || Some(&stun_typed) == self.stun_seen.as_ref())
                                .on_click(cx.listener(|this, _, _, cx| this.save_stun(cx))),
                        ),
                )
                .child(Label::new(what).text_sm().text_color(muted))
        });
        let mut network_rows = relay_rows;
        network_rows.extend([reach_row.into_any_element(), port_row.into_any_element()]);
        network_rows.extend(stun_row.map(IntoElement::into_any_element));
        network_rows.push(keys_row.into_any_element());
        let network = card("Network", network_rows, border, surface, muted);

        // Screen: only where it can be shared.
        let screen = crate::screen::available().then(|| {
            let (on, choosing) = (session.settings.share_screen, session.control.choosing_screen);
            let detail = if choosing {
                "Choose the screen in your desktop's own window."
            } else if on && session.settings.screen_token.is_none() {
                "Your desktop asks which screen each time a device connects, so somebody has to be here."
            } else if on {
                "Devices ask first, unless you allow one under Access. You always see who is watching."
            } else {
                "Let your other devices ask to see this screen."
            };
            let switch = Switch::new("share-screen").checked(on || choosing).disabled(choosing).on_click(cx.listener(
                |this, on: &bool, _, cx| {
                    let on = *on;
                    this.session.update(cx, |s, cx| s.set_share_screen(on, cx));
                },
            ));
            let rows = vec![row("Share this screen", Some(detail.into()), switch, muted).into_any_element()];
            card("Screen", rows, border, surface, muted)
        });

        // Appearance: system / light / dark, segmented.
        let theme_pref = session.settings.theme;
        let segments = div().flex().flex_row().gap_1().children({
            let mut buttons = Vec::new();
            for (pref, label, id) in [
                (paths::ThemePref::System, "System", "theme-system"),
                (paths::ThemePref::Light, "Light", "theme-light"),
                (paths::ThemePref::Dark, "Dark", "theme-dark"),
            ] {
                let button = Button::new(id).label(label).compact();
                let button = if theme_pref == pref { button.primary() } else { button.ghost() };
                buttons.push(button.on_click(cx.listener(move |this, _, window, cx| {
                    this.session.update(cx, |s, cx| s.set_theme(pref, cx));
                    crate::state::apply_theme(pref, Some(window), cx);
                    cx.notify();
                })));
            }
            buttons
        });
        let appearance =
            card("Appearance", vec![row("Theme", None, segments, muted).into_any_element()], border, surface, muted);

        // Storage: where things live, one click away.
        let folder_row = |id: &'static str, title: &str, dir: PathBuf, cx: &mut Context<Self>| {
            row(
                title,
                Some(middle(&dir)),
                Button::new(id)
                    .icon(IconName::FolderOpen)
                    .label("Open")
                    .compact()
                    .on_click(cx.listener(move |_, _, _, cx| cx.open_with_system(&dir))),
                muted,
            )
            .into_any_element()
        };
        let storage = card(
            "Storage",
            vec![
                folder_row("open-inbox", "Received files", paths::inbox_dir(), cx),
                folder_row("open-data", "Device data", paths::data_dir(), cx),
            ],
            border,
            surface,
            muted,
        );

        // Danger zone. Disconnect is undone by Connect, so it acts at once;
        // Forget is permanent, so it asks.
        let danger_rows = vec![
            row(
                "Disconnect",
                Some("Go offline. This computer stays in the mesh; Connect brings it back.".into()),
                Button::new("disconnect").label("Disconnect").compact().disabled(forgetting || !connected).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.session.update(cx, |s, cx| s.disconnect(cx));
                    }),
                ),
                muted,
            )
            .into_any_element(),
            row(
                "Forget mesh",
                Some("Leave the mesh and delete this computer's identity and mesh data.".into()),
                // Works while stopped too: leaving runs the device just for
                // that.
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .when(forget_failed, |d| {
                        d.child(
                            Button::new("forget-anyway")
                                .label("Forget anyway...")
                                .compact()
                                .on_click(cx.listener(|this, _, window, cx| this.confirm_forget(true, window, cx))),
                        )
                    })
                    .child(
                        Button::new("forget")
                            .label(if forgetting { "Leaving..." } else { "Forget mesh..." })
                            .danger()
                            .compact()
                            .disabled(forgetting)
                            .on_click(cx.listener(|this, _, window, cx| this.confirm_forget(false, window, cx))),
                    ),
                muted,
            )
            .into_any_element(),
        ];
        let danger = card("Danger zone", danger_rows, palette::danger().opacity(0.45), surface, muted);

        div()
            .flex()
            .flex_col()
            .size_full()
            .id("settings-list")
            .overflow_y_scroll()
            .child(
                // The window's width, like every page.
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .px_5()
                    .py_5()
                    .w_full()
                    // Offline, Settings is reachable from the sidebar; give
                    // the way back to the connect screen.
                    .children(stopped.then(|| {
                        div().child(
                            Button::new("back-connect")
                                .icon(IconName::ArrowLeft)
                                .label("Back to connect")
                                .ghost()
                                .compact()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.session.update(cx, |s, cx| s.set_tab(Tab::Devices, cx));
                                })),
                        )
                    }))
                    .child(this_computer)
                    .child(network)
                    .child(access)
                    .children(screen)
                    .child(appearance)
                    .child(storage)
                    .child(danger),
            )
            .into_any_element()
    }
}
