//! Services tab (0.8.0). THIS COMPUTER: the services this computer offers
//! the mesh by name (a local port each, web or TCP), each with the address
//! members open it at; Add service (page header) opens a form on top.
//! IN THE MESH: every other member's services, grouped by member, with
//! Open and Copy for web ones (the client's proxy serves them at
//! `*.localhost` addresses) and Forward for TCP ones; an offline member's
//! stay listed, greyed. PORT FORWARDS: each makes a port on this computer
//! reach a member's service. Rows match the Files list: an icon, two
//! lines, actions on the right.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::{Disableable as _, Icon, Selectable as _, Sizable as _};
use gpui_kit::gpui::prelude::FluentBuilder as _;
use gpui_kit::gpui::{
    div, px, AnyElement, AppContext as _, ClipboardItem, Context, Entity, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_kit_assets::IconName;
use noscat_client::{MeshService, Service, ServiceAccess, ServiceKind, SharedHost, SharedService, Suggestion};

use crate::palette;
use crate::state::{RunMode, Session};

/// The Add service form, open on top of THIS COMPUTER.
struct AddForm {
    name: Entity<InputState>,
    port: Entity<InputState>,
    tcp: bool,
    /// On a device on the network (0.10.0), at `address`, rather than on
    /// this computer.
    lan: bool,
    address: Entity<InputState>,
    /// Who may use it: chosen devices (none yet) until the user picks.
    access: ServiceAccess,
    error: Option<String>,
    busy: bool,
}

/// The port on this computer a forward to `remote` starts with: the same
/// number (`localhost:5432` reaches the database), moved above 1024 when
/// it is a privileged one (22 becomes 8022, 80 becomes 8080).
/// A member's LAN service has no port to start from (0): 8000 then.
fn local_port_for(remote: u16) -> u16 {
    if remote < 1024 { remote + 8000 } else { remote }
}

/// The form for a name served by backup hosts (0.10.0).
struct SharedForm {
    name: Entity<InputState>,
    /// The chosen hosts, first choice first, in the order clicked.
    hosts: Vec<SharedHost>,
    /// The name being edited; `None` for a new one.
    editing: Option<String>,
    error: Option<String>,
    busy: bool,
}

pub struct ServicesView {
    session: Entity<Session>,
    add: Option<AddForm>,
    shared_form: Option<SharedForm>,
    /// The Forward editor under a member's TCP service: (member npub,
    /// service name), its local port field and validation error.
    service_forward: Option<(String, String, Entity<InputState>, Option<String>)>,
    /// What was just copied (an address), for the check mark.
    copied: Option<String>,
}

impl ServicesView {
    pub fn new(session: Entity<Session>, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self { session, add: None, shared_form: None, service_forward: None, copied: None }
    }

    /// Open the Add service form (the page header's button).
    pub fn open_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_add_with(None, window, cx);
    }

    /// Open the Add service form, filled in from a suggestion (Share).
    fn open_add_with(&mut self, from: Option<Suggestion>, window: &mut Window, cx: &mut Context<Self>) {
        if self.add.is_some() && from.is_none() {
            return;
        }
        let input = |v: Option<String>, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let i = InputState::new(window, cx).placeholder(placeholder);
                match v {
                    Some(v) => i.default_value(v),
                    None => i,
                }
            })
        };
        let name = input(from.as_ref().map(|s| s.name.clone()), "e.g. grafana", window, cx);
        let port = input(from.as_ref().map(|s| s.port.to_string()), "e.g. 3000", window, cx);
        let address = input(from.as_ref().and_then(|s| s.host).map(|h| h.to_string()), "e.g. 192.168.1.50", window, cx);
        for input in [&name, &port, &address] {
            cx.subscribe_in(input, window, |this, _, ev: &InputEvent, _, cx| match ev {
                InputEvent::PressEnter { .. } => this.add_service(cx),
                // The address preview follows the name.
                InputEvent::Change => cx.notify(),
                _ => {}
            })
            .detach();
        }
        name.update(cx, |i, cx| i.focus(window, cx));
        self.add = Some(AddForm {
            name,
            port,
            tcp: from.as_ref().is_some_and(|s| s.kind == ServiceKind::Tcp),
            lan: from.as_ref().is_some_and(|s| s.host.is_some()),
            address,
            access: ServiceAccess::Chosen(Vec::new()),
            error: None,
            busy: false,
        });
        cx.notify();
    }

    fn add_service(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.add.as_mut() else { return };
        if form.busy {
            return;
        }
        let name = form.name.read(cx).value().trim().to_lowercase();
        if let Err(e) = noscat_core::services::check_name(&name) {
            form.error = Some(if name.is_empty() {
                "Give the service a name, e.g. grafana".to_string()
            } else {
                short_name_error(&e)
            });
            cx.notify();
            return;
        }
        let Some(port) = form.port.read(cx).value().trim().parse::<u16>().ok().filter(|p| *p > 0) else {
            form.error = Some("Enter the port it listens on, e.g. 3000".into());
            cx.notify();
            return;
        };
        let host = if form.lan {
            let text = form.address.read(cx).value().trim().to_string();
            let checked = text
                .parse::<std::net::IpAddr>()
                .map_err(|_| {
                    if text.is_empty() {
                        "Enter the device's address, e.g. 192.168.1.50".to_string()
                    } else {
                        format!("{text} is not an IP address (names are not used, so DNS cannot redirect it)")
                    }
                })
                .and_then(|ip| noscat_core::services::check_lan_host(ip).map(|()| ip));
            match checked {
                Ok(ip) => Some(ip),
                Err(e) => {
                    form.error = Some(e);
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let kind = if form.tcp { ServiceKind::Tcp } else { ServiceKind::Web };
        let access = form.access.clone();
        form.error = None;
        form.busy = true;
        cx.notify();
        let view = cx.entity().downgrade();
        self.session.update(cx, |s, cx| {
            s.add_service(Service { name, port, kind, host }, Some(access), cx, move |error, cx| {
                let _ = view.update(cx, |v, cx| {
                    match error {
                        // Done: the form closes, the row appears.
                        None => v.add = None,
                        Some(e) => {
                            if let Some(form) = v.add.as_mut() {
                                form.busy = false;
                                form.error = Some(e);
                            }
                        }
                    }
                    cx.notify();
                });
            });
        });
    }

    fn open_service_forward(&mut self, npub: &str, service: &Service, window: &mut Window, cx: &mut Context<Self>) {
        let input =
            cx.new(|cx| InputState::new(window, cx).default_value(local_port_for(service.port).to_string()));
        cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.start_service_forward(cx);
            }
        })
        .detach();
        input.update(cx, |i, cx| i.focus(window, cx));
        self.service_forward = Some((npub.to_string(), service.name.clone(), input, None));
        cx.notify();
    }

    fn start_service_forward(&mut self, cx: &mut Context<Self>) {
        let Some((npub, name, input, _)) = self.service_forward.clone() else { return };
        let Some(port) = input.read(cx).value().trim().parse::<u16>().ok().filter(|p| *p > 0) else {
            if let Some(f) = self.service_forward.as_mut() {
                f.3 = Some("Enter a port number on this computer, e.g. 2222".into());
            }
            cx.notify();
            return;
        };
        let service = self
            .session
            .read(cx)
            .mesh_services
            .iter()
            .find(|m| m.npub == npub && m.service.name == name)
            .map(|m| m.service.clone());
        if let Some(service) = service {
            self.session.update(cx, |s, cx| s.add_service_forward(&npub, &service, port, cx));
        }
        self.service_forward = None;
        cx.notify();
    }

    fn copy(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        self.copied = Some(text);
        cx.notify();
    }
}

/// The client's name error, shortened for a form.
fn short_name_error(e: &str) -> String {
    if e.contains("needs a letter") {
        "Use a name with a letter in it (a number alone names a port)".into()
    } else {
        "Use lowercase letters, digits and dashes: it becomes part of a web address".into()
    }
}

/// An address fit to show: never one naming a device by its key, only by
/// its name (such an address still opens and copies).
fn shown(url: &str) -> Option<String> {
    let bare = url.strip_prefix("http://").unwrap_or(url);
    (!bare.contains("npub1")).then(|| bare.to_string())
}

/// The address members open one of this computer's web services at.
fn own_url(service: &str, device: &str, proxy: Option<u16>) -> Option<String> {
    let label = noscat_core::services::url_label(device)?;
    Some(format!("http://{service}.{label}.localhost:{}", proxy?))
}

fn kind_icon(kind: ServiceKind) -> IconName {
    match kind {
        ServiceKind::Web => IconName::Globe,
        ServiceKind::Tcp => IconName::Cable,
    }
}

/// A row's state: the halo's colour around its icon, and the same in
/// words on hover (colour alone does not reach everyone), like the
/// sidebar's logo.
struct State {
    color: Hsla,
    words: String,
}

/// A list row: the icon in its state halo, a name over a detail line,
/// then icon actions.
#[allow(clippy::too_many_arguments)]
fn row(
    id: impl Into<SharedString>,
    icon: IconName,
    state: State,
    title: String,
    detail: String,
    detail_color: Hsla,
    dim: bool,
    actions: AnyElement,
    muted: Hsla,
) -> gpui_kit::gpui::Stateful<gpui_kit::gpui::Div> {
    let id: SharedString = id.into();
    let words = state.words;
    let halo = div()
        .id(SharedString::from(format!("{id}-state")))
        .flex_shrink_0()
        .p(px(4.))
        .rounded_full()
        .border_2()
        .border_color(state.color)
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(words.clone()).build(window, cx))
        .child(Icon::new(icon).with_size(px(16.)).text_color(muted));
    crate::ui::row(
        Some(halo.into_any_element()),
        Label::new(title).font_weight(FontWeight::MEDIUM),
        Some(Label::new(detail).text_sm().truncate().text_color(detail_color)),
        actions,
    )
    .id(id)
    .when(dim, |d| d.opacity(0.55))
}

/// An icon action with its name on hover.
fn icon_button(id: String, icon: IconName, tip: &'static str) -> Button {
    Button::new(SharedString::from(id)).icon(icon).ghost().compact().tooltip(tip)
}

fn card(rows: Vec<AnyElement>, border: Hsla) -> impl IntoElement {
    crate::ui::card(rows, border, None)
}

/// A section's title with its action on the right.
fn section(title: &'static str, action: Option<AnyElement>, muted: Hsla) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .h(px(32.))
        .mt_5()
        .mb_1()
        .child(crate::ui::section_label(title, muted))
        .child(div().flex_1())
        .children(action)
}

/// An empty section: one quiet line in the section's card, so the page
/// keeps one rhythm.
fn hint(text: &'static str, border: Hsla, muted: Hsla) -> impl IntoElement {
    card(vec![div().px_4().py_3().child(Label::new(text).text_sm().text_color(muted)).into_any_element()], border)
}

impl ServicesView {
    fn copy_button(&self, id: String, url: &str, cx: &mut Context<Self>) -> Button {
        let copied = self.copied.as_deref() == Some(url);
        let url = url.to_string();
        icon_button(id, if copied { IconName::Check } else { IconName::Copy }, "Copy address")
            .on_click(cx.listener(move |this, _, _, cx| this.copy(url.clone(), cx)))
    }

    fn open_button(id: String, url: String, enabled: bool, cx: &mut Context<Self>) -> Button {
        icon_button(id, IconName::ExternalLink, "Open in the browser")
            .disabled(!enabled)
            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url)))
    }

    fn add_form(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.add.as_ref()?;
        let theme = cx.theme().clone();
        let session = self.session.read(cx);
        let name = form.name.read(cx).value().trim().to_lowercase();
        let preview = if form.tcp {
            "Members forward a port to it (SSH, a database).".to_string()
        } else {
            match own_url(if name.is_empty() { "name" } else { &name }, &session.settings.device_name, session.proxy_port)
                .as_deref()
                .and_then(shown)
            {
                Some(url) => format!("Members open it at {url}"),
                None => "Members open it in their browser.".to_string(),
            }
        };
        let stopped = session.mode == RunMode::Stopped;
        let tcp = form.tcp;
        let lan = form.lan;
        let place = |id: &'static str, label: &'static str, want_lan: bool, cx: &mut Context<Self>| {
            Button::new(id).label(label).compact().ghost().selected(lan == want_lan).on_click(cx.listener(
                move |this, _, _, cx| {
                    if let Some(form) = this.add.as_mut() {
                        form.lan = want_lan;
                        form.error = None;
                    }
                    cx.notify();
                },
            ))
        };
        let kind = |id: &'static str, label: &'static str, want_tcp: bool, cx: &mut Context<Self>| {
            Button::new(id).label(label).compact().ghost().selected(tcp == want_tcp).on_click(cx.listener(
                move |this, _, _, cx| {
                    if let Some(form) = this.add.as_mut() {
                        form.tcp = want_tcp;
                    }
                    cx.notify();
                },
            ))
        };
        let field = |label: &'static str, input: &Entity<InputState>, w: gpui_kit::gpui::Pixels| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .w(w)
                .child(Label::new(label).text_xs().text_color(theme.muted_foreground))
                .child(Input::new(input))
        };
        Some(
            div()
                .mb_2()
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .child(Label::new("Where").text_xs().text_color(theme.muted_foreground))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .p(px(2.))
                                .gap(px(2.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(theme.border)
                                .child(place("where-here", "This computer", false, cx))
                                .child(place("where-lan", "A device on the network", true, cx)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_end()
                        .gap_3()
                        .child(field("Name", &form.name, px(200.)))
                        .when(lan, |d| d.child(field("Its address", &form.address, px(180.))))
                        .child(field(if lan { "Its port" } else { "Port on this computer" }, &form.port, px(160.)))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .p(px(2.))
                                .gap(px(2.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(theme.border)
                                .child(kind("kind-web", "Web", false, cx))
                                .child(kind("kind-tcp", "TCP", true, cx)),
                        ),
                )
                .child(Label::new(preview).text_sm().text_color(theme.muted_foreground))
                .when(lan, |d| {
                    d.child(
                        Label::new(
                            "Members reach it through this computer, and it sees this computer's address, not theirs. \
                             Reserve its address on your router, or it may later belong to another device.",
                        )
                        .text_sm()
                        .text_color(theme.muted_foreground),
                    )
                })
                .child(self.access_choice(cx))
                .children(form.error.clone().map(|e| Label::new(e).text_sm().text_color(palette::danger())))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(
                            Button::new("add-service")
                                .label(if form.busy { "Adding..." } else { "Add service" })
                                .primary()
                                .compact()
                                .disabled(form.busy || stopped)
                                .on_click(cx.listener(|this, _, _, cx| this.add_service(cx))),
                        )
                        .child(Button::new("cancel-add").label("Cancel").compact().on_click(cx.listener(
                            |this, _, _, cx| {
                                this.add = None;
                                cx.notify();
                            },
                        ))),
                )
                .into_any_element(),
        )
    }

    /// The add form's "Who may use it": everyone, chosen devices (each
    /// device a toggle) or nobody.
    fn access_choice(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = self.add.as_ref() else { return div().into_any_element() };
        let theme = cx.theme().clone();
        let session = self.session.read(cx);
        let me = session.my_npub.clone();
        let devices: Vec<(String, String)> =
            session.roster.iter().filter(|d| Some(&d.npub) != me.as_ref()).map(|d| (d.npub.clone(), d.display_name())).collect();
        let current = form.access.clone();
        let pick = |id: &'static str, label: &'static str, to: ServiceAccess, cx: &mut Context<Self>| {
            let on = std::mem::discriminant(&current) == std::mem::discriminant(&to);
            Button::new(id).label(label).compact().ghost().selected(on).on_click(cx.listener(move |this, _, _, cx| {
                if let Some(form) = this.add.as_mut() {
                    // Switching back to chosen keeps nobody chosen.
                    if std::mem::discriminant(&form.access) != std::mem::discriminant(&to) {
                        form.access = to.clone();
                    }
                }
                cx.notify();
            }))
        };
        let mut out = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(Label::new("Who may use it").text_xs().text_color(theme.muted_foreground))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .p(px(2.))
                    .gap(px(2.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .w_auto()
                    .child(pick("access-chosen", "Chosen devices", ServiceAccess::Chosen(Vec::new()), cx))
                    .child(pick("access-everyone", "Everyone", ServiceAccess::Everyone, cx))
                    .child(pick("access-nobody", "Nobody", ServiceAccess::Nobody, cx)),
            );
        if let ServiceAccess::Chosen(chosen) = &current {
            let mut chips = div().flex().flex_row().flex_wrap().gap_1();
            for (npub, name) in devices {
                let on = chosen.contains(&npub);
                chips = chips.child(
                    Button::new(SharedString::from(format!("choose-{npub}")))
                        .label(name)
                        .icon(if on { IconName::Check } else { IconName::Plus })
                        .compact()
                        .ghost()
                        .selected(on)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(ServiceAccess::Chosen(v)) = this.add.as_mut().map(|f| &mut f.access) {
                                if v.contains(&npub) {
                                    v.retain(|d| *d != npub);
                                } else {
                                    v.push(npub.clone());
                                }
                            }
                            cx.notify();
                        })),
                );
            }
            out = out.child(chips);
            if chosen.is_empty() {
                out = out.child(
                    Label::new("Nobody can use it until you choose a device, here or later in Access.")
                        .text_sm()
                        .text_color(theme.muted_foreground),
                );
            }
        } else if current == ServiceAccess::Everyone {
            out = out.child(
                Label::new("Every device in the mesh that may use services can open it.")
                    .text_sm()
                    .text_color(theme.muted_foreground),
            );
        }
        out.into_any_element()
    }

    fn own_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let session = self.session.read(cx);
        let (device, proxy) = (session.settings.device_name.clone(), session.proxy_port);
        let live = session.live_ports.clone();
        let services = session.services.clone();
        let who: std::collections::BTreeMap<String, String> = session
            .control
            .service_rules
            .iter()
            .map(|(n, r)| (n.clone(), crate::state::control::service_rule_words(r, |p| session.peer_name(p))))
            .collect();
        let mut out = Vec::new();
        for s in services {
            let web = s.kind == ServiceKind::Web;
            // A device on the network (0.10.0): not probed from here.
            let lan = s.host.map(|ip| std::net::SocketAddr::new(ip, s.port));
            let up = lan.is_some() || live.contains(&s.port);
            let url = if web { own_url(&s.name, &device, proxy) } else { None };
            // Down: say why, since members get an error page. Up: where
            // members reach it (the port is what the user already knows).
            let (detail, detail_color) = if let Some(at) = lan {
                (format!("{at} on the network, {}", if web { "web" } else { "TCP" }), theme.muted_foreground)
            } else if !up {
                (format!("Nothing listens on port {}", s.port), palette::amber())
            } else if !web {
                (format!("TCP, port {}", s.port), theme.muted_foreground)
            } else {
                (
                    url.as_deref().and_then(shown).unwrap_or_else(|| format!("web, port {}", s.port)),
                    theme.muted_foreground,
                )
            };
            let state = if let Some(at) = lan {
                State { color: theme.border, words: format!("A device on the network, at {at}") }
            } else if up {
                State { color: palette::success(), words: format!("Running: port {} answers", s.port) }
            } else {
                State { color: palette::amber(), words: format!("Not running: nothing listens on port {}", s.port) }
            };
            // Who may use it, in the detail line.
            let detail = match who.get(&s.name) {
                Some(w) => format!("{detail} · {w}"),
                None => detail,
            };
            let mut actions = div().flex().flex_row().items_center().gap_1();
            actions = actions.child(
                icon_button(format!("who-own-{}", s.name), IconName::ShieldCheck, "Who may use it").on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session.update(cx, |s, cx| {
                            s.open_access(crate::state::control::AccessPage::Services, None, cx);
                        });
                    },
                )),
            );
            if web {
                if let Some(u) = &url {
                    actions = actions.child(self.copy_button(format!("copy-own-{}", s.name), u, cx));
                }
                let here = match lan {
                    Some(at) => format!("http://{at}"),
                    None => format!("http://localhost:{}", s.port),
                };
                actions = actions.child(Self::open_button(format!("open-own-{}", s.name), here, up, cx));
            }
            let service = s.clone();
            actions = actions.child(
                icon_button(format!("remove-own-{}", s.name), IconName::Trash, "Stop offering it").on_click(
                    cx.listener(move |this, _, _, cx| {
                        let service = service.clone();
                        this.session.update(cx, |s, cx| s.remove_service(service, cx));
                    }),
                ),
            );
            out.push(
                row(
                    format!("own-{}", s.name),
                    kind_icon(s.kind),
                    state,
                    s.name.clone(),
                    detail,
                    detail_color,
                    false,
                    actions.into_any_element(),
                    theme.muted_foreground,
                )
                .into_any_element(),
            );
        }
        out
    }

    /// Open the shared name form, new or for one saved.
    fn open_shared(&mut self, from: Option<SharedService>, window: &mut Window, cx: &mut Context<Self>) {
        let value = from.as_ref().map(|s| s.name.clone());
        let name = cx.new(|cx| {
            let i = InputState::new(window, cx).placeholder("e.g. photos");
            match value {
                Some(v) => i.default_value(v),
                None => i,
            }
        });
        cx.subscribe_in(&name, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::PressEnter { .. } => this.save_shared(cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        })
        .detach();
        name.update(cx, |i, cx| i.focus(window, cx));
        self.shared_form = Some(SharedForm {
            name,
            editing: from.as_ref().map(|s| s.name.clone()),
            hosts: from.map(|s| s.hosts).unwrap_or_default(),
            error: None,
            busy: false,
        });
        cx.notify();
    }

    fn save_shared(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.shared_form.as_mut() else { return };
        if form.busy {
            return;
        }
        let name = form.name.read(cx).value().trim().to_lowercase();
        if let Err(e) = noscat_core::services::check_name(&name) {
            form.error = Some(if name.is_empty() { "Give it a name, e.g. photos".to_string() } else { short_name_error(&e) });
            cx.notify();
            return;
        }
        if form.hosts.is_empty() {
            form.error = Some("Choose the devices that serve it, first choice first".into());
            cx.notify();
            return;
        }
        // Saving under a name another shared name has would replace it.
        if form.editing.as_deref() != Some(name.as_str()) && self.session.read(cx).shared.iter().any(|r| r.service.name == name) {
            let form = self.shared_form.as_mut().expect("checked above");
            form.error = Some(format!("There is already a shared name {name}: change that one instead"));
            cx.notify();
            return;
        }
        let Some(form) = self.shared_form.as_mut() else { return };
        let service = SharedService { name: name.clone(), hosts: form.hosts.clone() };
        let renamed = form.editing.clone().filter(|old| *old != name);
        form.error = None;
        form.busy = true;
        cx.notify();
        let view = cx.entity().downgrade();
        self.session.update(cx, |s, cx| {
            // A renamed one is saved under its new name, then the old goes.
            s.save_shared(service, renamed, cx, move |err, cx| {
                let ok = err.is_none();
                let _ = view.update(cx, |this, cx| {
                    if ok {
                        this.shared_form = None;
                    } else if let Some(form) = this.shared_form.as_mut() {
                        form.error = err;
                        form.busy = false;
                    }
                    cx.notify();
                });
            });
        });
    }

    /// Names served by backup hosts (0.10.0): each with where it opens,
    /// its hosts in order and the one serving it now; then the form.
    fn shared_section(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let session = self.session.read(cx);
        let candidates: Vec<(SharedHost, String)> = session
            .mesh_services
            .iter()
            .filter(|m| !m.this_device && m.service.kind == ServiceKind::Web)
            .map(|m| {
                let who = m.member_name.clone().unwrap_or_else(|| session.peer_name(&m.npub));
                (SharedHost { npub: m.npub.clone(), service: m.service.name.clone() }, format!("{} on {who}", m.service.name))
            })
            .collect();
        if session.shared.is_empty() && self.shared_form.is_none() && candidates.is_empty() {
            return Vec::new();
        }
        let host_words = |h: &SharedHost| format!("{} on {}", h.service, session.peer_name(&h.npub));
        // Names first: the buttons below need the context back.
        let prepared: Vec<_> = session
            .shared
            .iter()
            .map(|r| (r.clone(), r.service.hosts.iter().map(host_words).collect::<Vec<_>>(), r.serving.as_ref().map(host_words)))
            .collect();
        let mut rows = Vec::new();
        for (i, (r, order, serving)) in prepared.into_iter().enumerate() {
            let (state, detail) = match serving {
                Some(by) => (
                    State { color: palette::success(), words: format!("Served by {by}") },
                    format!("{} · served by {by}", r.url.as_deref().and_then(shown).unwrap_or_default()),
                ),
                None => (
                    State { color: theme.border, words: "Not opened yet".into() },
                    format!("{} · {}", r.url.as_deref().and_then(shown).unwrap_or_default(), order.join(", then ")),
                ),
            };
            let detail = detail.trim_start_matches(" · ").to_string();
            let mut actions = div().flex().flex_row().items_center().gap_1();
            if let Some(u) = &r.url {
                actions = actions
                    .child(self.copy_button(format!("copy-shared-{i}"), u, cx))
                    .child(Self::open_button(format!("open-shared-{i}"), u.clone(), true, cx));
            }
            let edit = r.service.clone();
            let name = r.service.name.clone();
            actions = actions
                .child(icon_button(format!("edit-shared-{i}"), IconName::Pencil, "Change its devices").on_click(cx.listener(
                    move |this, _, window, cx| this.open_shared(Some(edit.clone()), window, cx),
                )))
                .child(icon_button(format!("remove-shared-{i}"), IconName::Trash, "Forget this name").on_click(cx.listener(
                    move |this, _, _, cx| {
                        let name = name.clone();
                        this.session.update(cx, |s, cx| s.remove_shared(name, cx));
                    },
                )));
            rows.push(
                row(
                    format!("shared-{i}"),
                    IconName::Globe,
                    state,
                    r.service.name.clone(),
                    detail,
                    muted,
                    false,
                    actions.into_any_element(),
                    muted,
                )
                .into_any_element(),
            );
        }
        let new = Button::new("new-shared")
            .icon(IconName::Plus)
            .label("New shared name")
            .compact()
            .disabled(self.shared_form.is_some() || candidates.is_empty())
            .on_click(cx.listener(|this, _, window, cx| this.open_shared(None, window, cx)));
        let mut out = vec![section("SHARED NAMES", Some(new.into_any_element()), muted).into_any_element()];
        if let Some(form) = &self.shared_form {
            out.push(self.shared_form_view(form, &candidates, cx));
        }
        if rows.is_empty() {
            if self.shared_form.is_none() {
                out.push(
                    hint(
                        "When several devices run the same web app, one name can open whichever of them answers first.",
                        theme.border,
                        muted,
                    )
                    .into_any_element(),
                );
            }
        } else {
            out.push(card(rows, theme.border).into_any_element());
        }
        out
    }

    fn shared_form_view(&self, form: &SharedForm, candidates: &[(SharedHost, String)], cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let name = form.name.read(cx).value().trim().to_lowercase();
        let port = self.session.read(cx).proxy_port.unwrap_or(7080);
        let preview = format!("Opens at {}.shared.localhost:{port}", if name.is_empty() { "name" } else { &name });
        let mut picks = div().flex().flex_col().gap_1();
        // Hosts saved earlier that no member offers now stay listed, so
        // they can be taken out and the numbering adds up.
        let session = self.session.read(cx);
        let gone: Vec<(SharedHost, String)> = form
            .hosts
            .iter()
            .filter(|h| !candidates.iter().any(|(c, _)| c == *h))
            .map(|h| (h.clone(), format!("{} on {} (not offered now)", h.service, session.peer_name(&h.npub))))
            .collect();
        let candidates: Vec<(SharedHost, String)> = candidates.iter().cloned().chain(gone).collect();
        for (i, (h, words)) in candidates.iter().enumerate() {
            let at = form.hosts.iter().position(|x| x == h);
            let label = match at {
                Some(n) => format!("{}. {words}", n + 1),
                None => words.clone(),
            };
            let h = h.clone();
            picks = picks.child(
                div().child(Button::new(SharedString::from(format!("pick-shared-{i}"))).label(label).compact().ghost().selected(at.is_some()).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if let Some(form) = this.shared_form.as_mut() {
                            match form.hosts.iter().position(|x| *x == h) {
                                Some(n) => {
                                    form.hosts.remove(n);
                                }
                                None => form.hosts.push(h.clone()),
                            }
                            form.error = None;
                        }
                        cx.notify();
                    }),
                )),
            );
        }
        let busy = form.busy;
        div()
            .mb_2()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .w(px(200.))
                    .child(Label::new("Name").text_xs().text_color(muted))
                    .child(Input::new(&form.name)),
            )
            .child(Label::new(preview).text_sm().text_color(muted))
            .child(Label::new("Devices that serve it, first choice first").text_xs().text_color(muted))
            .child(picks)
            .child(
                Label::new(
                    "It stays with one device until that device cannot be reached, then moves to the next. \
                     The devices share no data, so moving may need a new sign-in, and each of them can receive \
                     the site's login cookies: choose only devices you trust with that login.",
                )
                .text_sm()
                .text_color(muted),
            )
            .children(form.error.clone().map(|e| Label::new(e).text_sm().text_color(palette::danger())))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(
                        Button::new("save-shared")
                            .label(if busy { "Saving..." } else { "Save" })
                            .primary()
                            .compact()
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.save_shared(cx))),
                    )
                    .child(Button::new("cancel-shared").label("Cancel").compact().on_click(cx.listener(|this, _, _, cx| {
                        this.shared_form = None;
                        cx.notify();
                    }))),
            )
            .into_any_element()
    }

    /// Suggested services (0.10.0): what this computer listens on, and
    /// after Look on the network, what devices there announce. Share opens
    /// the Add form filled in, for chosen devices; nothing is offered to
    /// anyone before that.
    fn suggested_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let session = self.session.read(cx);
        if session.mode == RunMode::Stopped {
            return Vec::new();
        }
        let (all, looking) = (session.suggest.all, session.suggest.looking);
        let list: Vec<Suggestion> = session
            .suggest
            .here
            .iter()
            .chain(session.suggest.network.iter())
            .filter(|s| !session.suggestion_hidden(s))
            .cloned()
            .collect();
        let mut rows = Vec::new();
        for (i, sug) in list.into_iter().enumerate() {
            let place = match sug.host {
                Some(ip) => format!("{} on the network", std::net::SocketAddr::new(ip, sug.port)),
                None => format!("port {}", sug.port),
            };
            let (detail, color) = match &sug.warning {
                Some(w) => (format!("{place} · {w}"), palette::amber()),
                None => (place, muted),
            };
            let (a, b, c) = (sug.clone(), sug.clone(), sug.clone());
            let actions = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(Button::new(SharedString::from(format!("share-sug-{i}"))).label("Share...").compact().on_click(
                    cx.listener(move |this, _, window, cx| this.open_add_with(Some(a.clone()), window, cx)),
                ))
                .child(
                    Button::new(SharedString::from(format!("never-sug-{i}")))
                        .label("Don't ask again")
                        .ghost()
                        .compact()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let b = b.clone();
                            this.session.update(cx, |s, cx| s.dismiss_suggestion(&b, true, cx));
                        })),
                )
                .child(icon_button(format!("later-sug-{i}"), IconName::X, "Not now").on_click(cx.listener(
                    move |this, _, _, cx| {
                        let c = c.clone();
                        this.session.update(cx, |s, cx| s.dismiss_suggestion(&c, false, cx));
                    },
                )));
            rows.push(
                row(
                    format!("sug-{i}"),
                    kind_icon(sug.kind),
                    State { color: theme.border, words: "Not shared".into() },
                    sug.title.clone(),
                    detail,
                    color,
                    false,
                    actions.into_any_element(),
                    muted,
                )
                .into_any_element(),
            );
        }
        let buttons = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .child(
                Button::new("sug-all")
                    .label(if all { "Hide system services" } else { "Show system services" })
                    .ghost()
                    .compact()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.session.update(cx, |s, cx| s.set_suggest_all(!all, cx));
                    })),
            )
            .child(
                Button::new("sug-network")
                    .icon(IconName::Globe)
                    .label(if looking { "Looking..." } else { "Look on the network" })
                    .compact()
                    .disabled(looking)
                    .on_click(cx.listener(|this, _, _, cx| this.session.update(cx, |s, cx| s.look_on_network(cx)))),
            );
        let mut out = vec![section("SUGGESTED", Some(buttons.into_any_element()), muted).into_any_element()];
        if rows.is_empty() {
            out.push(
                hint("Programs on this computer that could be shared show here. Nothing is shared until you choose.", theme.border, muted)
                    .into_any_element(),
            );
        } else {
            out.push(card(rows, theme.border).into_any_element());
        }
        out
    }

    /// One card per member that offers services: its name and presence
    /// on top, then its services.
    fn mesh_cards(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let session = self.session.read(cx);
        let running = session.mode != RunMode::Stopped;
        let others: Vec<MeshService> = session.mesh_services.iter().filter(|m| !m.this_device).cloned().collect();
        let names: Vec<(String, String)> =
            others.iter().map(|m| (m.npub.clone(), session.peer_name(&m.npub))).collect();
        let name_of = |npub: &str| {
            names.iter().find(|(n, _)| n == npub).map(|(_, name)| name.clone()).unwrap_or_else(|| "device".into())
        };
        let mut cards = Vec::new();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut i = 0;
        while i < others.len() {
            let npub = others[i].npub.clone();
            let online = others[i].online;
            rows.clear();
            rows.push(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .bg(theme.secondary)
                    // Presence shows in each service's halo; the header
                    // only names the device (and says offline in words).
                    .child(Label::new(name_of(&npub)).text_sm().font_weight(FontWeight::SEMIBOLD))
                    .when(!online, |d| d.child(Label::new("offline").text_sm().text_color(theme.muted_foreground)))
                    .into_any_element(),
            );
            while i < others.len() && others[i].npub == npub {
                let m = others[i].clone();
                i += 1;
                let id = format!("{}-{}", m.npub, m.service.name);
                let mut actions = div().flex().flex_row().items_center().gap_1();
                let detail = match (m.service.kind, &m.url) {
                    (ServiceKind::Web, Some(url)) => {
                        actions = actions
                            .child(self.copy_button(format!("copy-{id}"), url, cx))
                            .child(Self::open_button(format!("open-{id}"), url.clone(), m.online, cx));
                        shown(url).unwrap_or_else(|| "web".into())
                    }
                    (ServiceKind::Web, None) => "web, opens while Noscat is connected".into(),
                    (ServiceKind::Tcp, _) => {
                        let (npub, service) = (m.npub.clone(), m.service.clone());
                        actions = actions.child(
                            icon_button(format!("forward-{id}"), IconName::ArrowLeftRight, "Forward a port here to it")
                                .disabled(!running)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_service_forward(&npub, &service, window, cx)
                                })),
                        );
                        if m.service.on_lan() {
                            "TCP, on its network".to_string()
                        } else {
                            format!("TCP, port {}", m.service.port)
                        }
                    }
                };
                let state = if m.online {
                    State { color: palette::success(), words: format!("{} is online", name_of(&m.npub)) }
                } else {
                    State { color: theme.muted_foreground, words: format!("{} is offline", name_of(&m.npub)) }
                };
                let mut r = row(
                    id,
                    kind_icon(m.service.kind),
                    state,
                    m.service.name.clone(),
                    detail,
                    theme.muted_foreground,
                    !m.online,
                    actions.into_any_element(),
                    theme.muted_foreground,
                )
                .into_any_element();
                if let Some((fnpub, fname, input, error)) = self.service_forward.clone() {
                    if fnpub == m.npub && fname == m.service.name {
                        r = div()
                            .flex()
                            .flex_col()
                            .child(r)
                            .child(div().px_4().pb_3().child(self.forward_editor(
                                &format!("Port on this computer that reaches {fname}"),
                                &input,
                                error,
                                cx,
                            )))
                            .into_any_element();
                    }
                }
                rows.push(r);
            }
            cards.push(div().mb_3().child(card(std::mem::take(&mut rows), theme.border)).into_any_element());
        }
        cards
    }

    /// The forward editor under a member's service: the port here,
    /// Start and Cancel.
    fn forward_editor(
        &self,
        prompt: &str,
        input: &Entity<InputState>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        div()
            .my_2()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .child(Label::new(prompt.to_string()).text_sm().text_color(theme.muted_foreground))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().w_24().child(Input::new(input)))
                    .child(
                        Button::new("start-service-forward")
                            .label("Start forward")
                            .primary()
                            .compact()
                            .on_click(cx.listener(|this, _, _, cx| this.start_service_forward(cx))),
                    )
                    .child(Button::new("cancel-service-forward").label("Cancel").compact().on_click(cx.listener(
                        |this, _, _, cx| {
                            this.service_forward = None;
                            cx.notify();
                        },
                    ))),
            )
            .children(error.map(|e| Label::new(e).text_sm().text_color(palette::danger())))
            .into_any_element()
    }

    /// The running forwards' rows. Each starts from a service's Forward.
    fn forward_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let session = self.session.read(cx);
        let forwards = session.forwards.clone();
        let names: Vec<(String, String)> =
            forwards.iter().map(|f| (f.peer.clone(), session.peer_name(&f.peer))).collect();
        let mut out = Vec::new();
        for f in forwards {
            let peer = names.iter().find(|(n, _)| *n == f.peer).map(|(_, n)| n.clone()).unwrap_or_default();
            let address = format!("localhost:{}", f.local_port);
            let detail = match &f.service {
                Some(name) => format!("reaches {name} on {peer}"),
                None => format!("reaches {peer}"),
            };
            let id = f.id;
            let actions = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(self.copy_button(format!("copy-forward-{id}"), &address, cx))
                // The row leaves when the confirming ForwardStopped lands.
                .child(icon_button(format!("stop-forward-{id}"), IconName::Square, "Stop the forward").on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.session.update(cx, |s, cx| s.stop_forward(id, cx));
                    }),
                ));
            out.push(
                row(
                    format!("forward-{id}"),
                    IconName::ArrowLeftRight,
                    State { color: palette::success(), words: "Forwarding".into() },
                    address.clone(),
                    detail,
                    theme.muted_foreground,
                    false,
                    actions.into_any_element(),
                    theme.muted_foreground,
                )
                .into_any_element(),
            );
        }
        out
    }
}

impl Render for ServicesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Share, from a suggestion here or a dev server's offer.
        if let Some(from) = self.session.update(cx, |s, _| s.suggest.share.take()) {
            self.open_add_with(Some(from), window, cx);
        }
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let suggested = self.suggested_rows(cx);
        let add_form = self.add_form(cx);
        let own = self.own_rows(cx);
        let mesh = self.mesh_cards(cx);
        let forwards = self.forward_rows(cx);
        let shared = self.shared_section(cx);

        let add_button = Button::new("add-service")
            .icon(IconName::Plus)
            .label("Add service")
            .compact()
            .when(self.add.is_none() && own.is_empty(), |b| b.primary())
            .disabled(self.add.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.open_add(window, cx)));

        let mut body = div().flex().flex_col().w_full().px_6().pb_8();
        body = body.child(section("THIS COMPUTER", Some(add_button.into_any_element()), muted)).children(add_form);
        if own.is_empty() {
            body = body.child(hint("Offer a port on this computer to the other devices by name.", theme.border, muted));
        } else {
            body = body.child(card(own, theme.border));
        }
        body = body.children(suggested);
        body = body.child(section("IN THE MESH", None, muted));
        if mesh.is_empty() {
            body = body.child(hint("Services other devices offer show here, ready to open or forward.", theme.border, muted));
        }
        body = body.children(mesh);
        body = body.children(shared);
        // Forwards start from a service's Forward; the section lists what
        // runs, and only while something does.
        if !forwards.is_empty() {
            body = body.child(section("PORT FORWARDS", None, muted)).child(card(forwards, theme.border));
        }
        div()
            .id("services-list")
            .flex()
            .flex_col()
            .items_center()
            .size_full()
            .overflow_y_scroll()
            .child(body)
            .into_any_element()
    }
}
