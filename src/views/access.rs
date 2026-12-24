//! Access (0.10.0): who may do what to this computer, in four tabs.
//! DEVICES: the other devices, each with a one-line summary; the chosen
//! one's Block switch above what it may do (send things, a terminal, use
//! services) and which of this computer's services it may use. SERVICES:
//! who may use each service (everyone, chosen devices, nobody), the same
//! rules the Services page shows. ACTIVITY: waiting requests, what is open
//! now (with Disconnect or End), and recent refusals. DEFAULTS: what
//! devices without rules of their own may do; a change that affects any
//! device names them and confirms first. Everything is decided and kept
//! on this computer; no other device sees it.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::label::Label;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _};
use gpui_kit::gpui::prelude::FluentBuilder as _;
use gpui_kit::gpui::{
    AnyElement, Context, Div, Entity, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_kit_assets::IconName;
use noscat_client::{AccessAnswer, AccessGroup, AccessRule, AccessRules, ServiceAccess, ServiceKind};

use crate::palette;
use crate::state::Session;
use crate::state::control::{AccessPage, rule_of, span};

pub struct AccessView {
    session: Entity<Session>,
}

/// One device in the Devices list.
struct Device {
    npub: String,
    name: String,
    presence: String,
    rules: Option<AccessRules>,
    custom: bool,
    blocked: bool,
}

/// The rule's word on its button.
fn rule_label(rule: AccessRule) -> &'static str {
    match rule {
        AccessRule::Allow => "Allow",
        AccessRule::Ask => "Ask",
        AccessRule::Deny => "Block",
    }
}

/// What a group covers, for people.
fn group_title(group: AccessGroup) -> (&'static str, &'static str, IconName) {
    match group {
        AccessGroup::Send => ("Send things", "Files, chat and clipboard", IconName::Send),
        AccessGroup::Control => ("Open a terminal", "A shell on this computer, as you", IconName::SquareTerminal),
        AccessGroup::Screen => ("See this screen", "What is on it, while you share it", IconName::Monitor),
        AccessGroup::ScreenControl => {
            ("Control this screen", "Mouse and keyboard, on the screen it sees", IconName::MousePointer)
        }
        AccessGroup::Services => ("Use services", "Then each service's own rule decides", IconName::Server),
    }
}

/// The groups in the order the page shows them. Controlling the screen has a
/// row only while the screen is shared, on a desktop that lets it be.
fn groups(sharing: bool) -> Vec<AccessGroup> {
    let mut out = vec![AccessGroup::Send, AccessGroup::Control, AccessGroup::Screen];
    if sharing && crate::screen::takes_input() {
        out.push(AccessGroup::ScreenControl);
    }
    out.push(AccessGroup::Services);
    out
}

/// "Send allowed, terminal asks, services blocked": a device's own rules.
fn summary(rules: &AccessRules) -> String {
    let word = |r: AccessRule| match r {
        AccessRule::Allow => "allowed",
        AccessRule::Ask => "asks",
        AccessRule::Deny => "blocked",
    };
    format!(
        "Send {}, terminal {}, screen {}, services {}",
        word(rules.send),
        word(rules.control),
        word(rules.screen),
        word(rules.services)
    )
}

fn section(title: impl Into<SharedString>, muted: Hsla) -> Div {
    div().px_1().pb_2().child(crate::ui::section_label(title.into().to_uppercase(), muted))
}

fn muted_line(text: impl Into<SharedString>, muted: Hsla) -> Label {
    Label::new(text).text_sm().text_color(muted)
}

impl AccessView {
    pub fn new(session: Entity<Session>, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self { session }
    }

    fn devices(&self, cx: &Context<Self>) -> Vec<Device> {
        let s = self.session.read(cx);
        let me = s.my_npub.clone();
        s.roster
            .iter()
            .filter(|d| Some(&d.npub) != me.as_ref())
            .map(|d| Device {
                npub: d.npub.clone(),
                name: d.display_name(),
                presence: s.presence_of(d).1,
                rules: s.control.rules.get(&d.npub).copied(),
                custom: s.control.custom.contains(&d.npub),
                blocked: s.control.blocked.contains(&d.npub),
            })
            .collect()
    }

    /// A group's rule as a segmented control. `who` None: the defaults.
    fn rule_picker(
        &self,
        who: Option<String>,
        name: String,
        group: AccessGroup,
        current: AccessRule,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut options = Vec::new();
        // The screen is allowed to chosen devices only: one added later
        // must not see it by itself.
        if who.is_some() || !matches!(group, AccessGroup::Screen | AccessGroup::ScreenControl) {
            options.push(AccessRule::Allow);
        }
        if group.can_ask() {
            options.push(AccessRule::Ask);
        }
        options.push(AccessRule::Deny);
        let key = who.clone().unwrap_or_else(|| "everyone".into());
        let theme = cx.theme().clone();
        div().flex().flex_row().p(px(2.)).gap(px(2.)).rounded(px(6.)).border_1().border_color(theme.border).children(
            options.into_iter().map(|rule| {
                let who = who.clone();
                let name = name.clone();
                Button::new(SharedString::from(format!("rule-{key}-{}-{}", group.name(), rule.name())))
                    .label(rule_label(rule))
                    .compact()
                    .ghost()
                    .selected(rule == current)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if rule != current {
                            this.change_rule(who.clone(), name.clone(), group, rule, window, cx);
                        }
                    }))
            }),
        )
    }

    /// Whether the rules for the screen decide nothing yet: sharing it is a
    /// switch of its own.
    fn screen_off(&self, group: AccessGroup, cx: &Context<Self>) -> bool {
        group == AccessGroup::Screen && !self.session.read(cx).settings.share_screen
    }

    /// What a group covers, or why its rule has no effect.
    fn group_note(
        &self,
        group: AccessGroup,
        rules: &AccessRules,
        what: &'static str,
        cx: &Context<Self>,
    ) -> &'static str {
        let (current, screen) = (rule_of(rules, group), rules.screen);
        if group == AccessGroup::ScreenControl && screen == AccessRule::Deny {
            "It can't, while it may not see this screen"
        } else if !self.screen_off(group, cx) {
            what
        } else if !crate::screen::available() {
            "This computer can't share its screen"
        } else if self.session.read(cx).control.choosing_screen {
            "Choose the screen in your desktop's own window"
        } else if current == AccessRule::Allow {
            "Sharing is off. Once it is on, this device sees it without asking"
        } else {
            "Sharing is off, so no device can see it yet"
        }
    }

    /// A row's one control: the rule, or for the screen, while sharing is
    /// off and no rule matters, the way to turn it on.
    fn rule_control(
        &self,
        who: Option<String>,
        name: String,
        group: AccessGroup,
        current: AccessRule,
        cx: &mut Context<Self>,
    ) -> Div {
        if !self.screen_off(group, cx) {
            return self.rule_picker(who, name, group, current, cx);
        }
        let key = who.unwrap_or_else(|| "everyone".into());
        div().children(crate::screen::available().then(|| {
            Button::new(SharedString::from(format!("share-screen-{key}")))
                .label("Turn on sharing")
                .compact()
                .disabled(self.session.read(cx).control.choosing_screen)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.session.update(cx, |s, cx| s.set_share_screen(true, cx));
                }))
        }))
    }

    /// Change a rule, confirming first where the plan says to: a terminal
    /// allowed for one device warns what that means; a default that
    /// changes any device's access names those devices.
    fn change_rule(
        &mut self,
        who: Option<String>,
        name: String,
        group: AccessGroup,
        rule: AccessRule,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.session.clone();
        let terminal_warning =
            "A device with a terminal can do anything you can on this computer, including change these rules.";
        let apply = move |cx: &mut gpui_kit::gpui::App| {
            session.update(cx, |s, cx| s.set_access(who.clone(), group, Some(rule), cx));
        };
        match &name {
            // The defaults: who it changes.
            n if n.is_empty() => {
                let affected: Vec<String> =
                    self.devices(cx).into_iter().filter(|d| !d.custom && !d.blocked).map(|d| d.name).collect();
                if affected.is_empty() {
                    apply(cx);
                    return;
                }
                let (title, _, _) = group_title(group);
                let loosens = rule == AccessRule::Allow;
                let heading = match rule {
                    AccessRule::Allow => format!("Allow \"{title}\" by default?"),
                    AccessRule::Ask => format!("Ask first for \"{title}\" by default?"),
                    AccessRule::Deny => format!("Block \"{title}\" by default?"),
                };
                let mut body = if loosens {
                    format!("This lets in: {}.", affected.join(", "))
                } else {
                    format!("This changes: {}.", affected.join(", "))
                };
                body.push_str(" Devices with rules of their own keep them.");
                if loosens && group == AccessGroup::Control {
                    body = format!("{body} {terminal_warning}");
                }
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let apply = apply.clone();
                    alert
                        .title(heading.clone())
                        .description(body.clone())
                        .show_cancel(true)
                        .ok_text(if loosens { "Allow" } else { "Change" })
                        .ok_variant(if loosens { ButtonVariant::Danger } else { ButtonVariant::Primary })
                        .on_ok(move |_, _, cx| {
                            apply(cx);
                            true
                        })
                });
            }
            // One device: only allowing a terminal warns.
            n if group == AccessGroup::Control && rule == AccessRule::Allow => {
                let heading = format!("Allow {n} a terminal?");
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let apply = apply.clone();
                    alert
                        .title(heading.clone())
                        .description(terminal_warning)
                        .show_cancel(true)
                        .ok_text("Allow terminal")
                        .ok_variant(ButtonVariant::Danger)
                        .on_ok(move |_, _, cx| {
                            apply(cx);
                            true
                        })
                });
            }
            n if group == AccessGroup::Screen && rule == AccessRule::Allow => {
                let heading = format!("Let {n} see this screen without asking?");
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let apply = apply.clone();
                    alert
                        .title(heading.clone())
                        .description(
                            "It can look at any time while sharing is on, also when you are away. You are told each time it does.",
                        )
                        .show_cancel(true)
                        .ok_text("Allow")
                        .ok_variant(ButtonVariant::Danger)
                        .on_ok(move |_, _, cx| {
                            apply(cx);
                            true
                        })
                });
            }
            n if group == AccessGroup::ScreenControl && rule == AccessRule::Allow => {
                let heading = format!("Let {n} control this screen without asking?");
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let apply = apply.clone();
                    alert
                        .title(heading.clone())
                        .description(
                            "While it sees this screen it can do anything you can on this computer, including change these rules, also when you are away.",
                        )
                        .show_cancel(true)
                        .ok_text("Allow control")
                        .ok_variant(ButtonVariant::Danger)
                        .on_ok(move |_, _, cx| {
                            apply(cx);
                            true
                        })
                });
            }
            _ => apply(cx),
        }
    }

    fn devices_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let devices = self.devices(cx);
        if devices.is_empty() {
            return crate::ui::empty_state(
                IconName::Users,
                "No other devices yet",
                "Invite a device to decide what it may do here.",
                muted,
            )
            .into_any_element();
        }
        let selected = self
            .session
            .read(cx)
            .control
            .selected
            .clone()
            .filter(|n| devices.iter().any(|d| d.npub == *n))
            .unwrap_or_else(|| devices[0].npub.clone());

        // The list.
        let mut list =
            div().id("access-devices").flex().flex_col().gap_1().w(px(280.)).flex_shrink_0().p_3().overflow_y_scroll();
        for d in &devices {
            let line = if d.blocked {
                Label::new("Blocked").text_sm().text_color(palette::danger())
            } else if d.custom {
                muted_line(d.rules.as_ref().map(summary).unwrap_or_default(), muted)
            } else {
                muted_line("Follows the defaults", muted)
            };
            let npub = d.npub.clone();
            let on = d.npub == selected;
            list = list.child(
                div()
                    .id(SharedString::from(format!("access-device-{}", d.npub)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(on, |r| r.bg(theme.foreground.opacity(0.07)))
                    .hover(|r| r.bg(theme.foreground.opacity(0.05)))
                    .child(avatar(&d.npub, &d.name))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(crate::ui::name(d.name.clone()).truncate())
                            .child(line.truncate()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let npub = npub.clone();
                        this.session.update(cx, |s, cx| {
                            s.control.selected = Some(npub);
                            cx.notify();
                        });
                    })),
            );
        }

        let Some(d) = devices.into_iter().find(|d| d.npub == selected) else {
            return div().into_any_element();
        };
        let detail = self.device_detail(d, cx);
        div()
            .flex()
            .flex_row()
            .size_full()
            .child(div().h_full().border_r_1().border_color(theme.border).child(list))
            .child(div().id("access-device-detail").flex_1().min_w_0().h_full().overflow_y_scroll().p_6().child(detail))
            .into_any_element()
    }

    fn device_detail(&self, d: Device, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let (border, surface) = (theme.border, theme.background);
        let Some(rules) = d.rules else {
            return muted_line("Loading...", muted).into_any_element();
        };
        let mut out = div().flex().flex_col().gap_5().w_full();

        // Name, presence, own rules or the defaults.
        let reset = d.custom.then(|| {
            let n = d.npub.clone();
            Button::new("access-use-defaults").label("Use the defaults").compact().on_click(cx.listener(
                move |this, _, _, cx| {
                    let n = n.clone();
                    this.session.update(cx, |s, cx| s.reset_access(n, cx));
                },
            ))
        });
        out = out.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .child(avatar(&d.npub, &d.name))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(Label::new(d.name.clone()).font_weight(FontWeight::SEMIBOLD))
                        .child(muted_line(d.presence.clone(), muted)),
                )
                .child(muted_line(if d.custom { "Own rules" } else { "Follows the defaults" }, muted))
                .children(reset),
        );

        // Block, above the rest.
        let npub = d.npub.clone();
        let blocked = d.blocked;
        out = out.child(crate::ui::card(
            [crate::ui::row(
                None,
                Label::new(format!("Block {}", d.name)),
                Some(muted_line(
                    "Refuse everything from this device without removing it from the mesh. Its rules below are kept for when you unblock it.",
                    muted,
                )),
                Switch::new("access-block").checked(blocked).on_click(cx.listener(move |this, on: &bool, window, cx| {
                    // Blocking ends what is open: asked first, as in the
                    // Devices menu. Unblocking needs no question.
                    if *on {
                        crate::views::devices::confirm_block(this.session.clone(), &npub, window, cx);
                    } else {
                        let npub = npub.clone();
                        this.session.update(cx, |s, cx| s.set_blocked(npub, false, cx));
                    }
                })),
            )
            .into_any_element()],
            border,
            Some(surface),
        ));

        // What it may do.
        let mut rows = Vec::new();
        for group in groups(self.session.read(cx).settings.share_screen) {
            let (title, what, icon) = group_title(group);
            let what = if group == AccessGroup::Services && rule_of(&rules, group) == AccessRule::Deny {
                format!("{} can use none of this computer's services", d.name)
            } else {
                self.group_note(group, &rules, what, cx).to_string()
            };
            rows.push(
                crate::ui::row(
                    Some(Icon::new(icon).with_size(px(16.)).text_color(muted).into_any_element()),
                    Label::new(title),
                    Some(muted_line(what, muted)),
                    self.rule_control(Some(d.npub.clone()), d.name.clone(), group, rule_of(&rules, group), cx),
                )
                .into_any_element(),
            );
        }
        out = out.child(
            div()
                .flex()
                .flex_col()
                .when(blocked, |c| c.opacity(0.5))
                .child(section(format!("What {} may do", d.name), muted))
                .child(crate::ui::card(rows, border, Some(surface))),
        );

        // Which services, read from each service's rule.
        let (services, service_rules) = {
            let s = self.session.read(cx);
            (s.services.clone(), s.control.service_rules.clone())
        };
        let services_on = rule_of(&rules, AccessGroup::Services) == AccessRule::Allow && !blocked;
        let mut rows = Vec::new();
        for svc in services {
            let rule = service_rules.get(&svc.name).cloned().unwrap_or(ServiceAccess::Everyone);
            let (checked, editable, note) = match &rule {
                ServiceAccess::Chosen(v) => (v.contains(&d.npub), true, "Chosen devices"),
                ServiceAccess::Everyone => (true, false, "Everyone may use it"),
                ServiceAccess::Nobody => (false, false, "Nobody may use it"),
            };
            let (name, npub) = (svc.name.clone(), d.npub.clone());
            let check = Checkbox::new(SharedString::from(format!("access-svc-{}", svc.name)))
                .checked(checked && services_on)
                .disabled(!editable || !services_on)
                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                    let (name, npub, on) = (name.clone(), npub.clone(), *on);
                    this.session.update(cx, |s, cx| s.choose_for_service(name, npub, on, cx));
                }));
            let detail = format!("{}. {note}", kind_detail(&svc));
            let change = (!editable).then(|| {
                Button::new(SharedString::from(format!("access-svc-change-{}", svc.name)))
                    .label("Change on Services")
                    .compact()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.session.update(cx, |s, cx| {
                            s.control.page = AccessPage::Services;
                            cx.notify();
                        });
                    }))
            });
            rows.push(
                crate::ui::row(
                    Some(check.into_any_element()),
                    Label::new(svc.name.clone()),
                    Some(muted_line(detail, muted)),
                    div().children(change),
                )
                .into_any_element(),
            );
        }
        let services_card = if rows.is_empty() {
            muted_line("This computer offers no services.", muted).into_any_element()
        } else {
            crate::ui::card(rows, border, Some(surface)).into_any_element()
        };
        out = out.child(
            div()
                .flex()
                .flex_col()
                .when(!services_on, |c| c.opacity(0.5))
                .child(section(format!("Services {} may use", d.name), muted))
                .child(services_card),
        );
        out.into_any_element()
    }

    fn services_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let (services, rules, waits, devices) = {
            let s = self.session.read(cx);
            let me = s.my_npub.clone();
            let devices: Vec<(String, String)> = s
                .roster
                .iter()
                .filter(|d| Some(&d.npub) != me.as_ref())
                .map(|d| (d.npub.clone(), d.display_name()))
                .collect();
            let waits: std::collections::BTreeMap<String, String> = s
                .control
                .name_waits
                .iter()
                .map(|(n, w)| (n.clone(), w.iter().map(|p| s.peer_name(p)).collect::<Vec<_>>().join(", ")))
                .collect();
            (s.services.clone(), s.control.service_rules.clone(), waits, devices)
        };
        if services.is_empty() {
            return crate::ui::empty_state(
                IconName::Server,
                "This computer offers no services",
                "Add one on the Services page, then choose who may use it here.",
                muted,
            )
            .into_any_element();
        }
        let mut out = div()
            .flex()
            .flex_col()
            .gap_3()
            .w_full()
            .child(muted_line(
                "Who may use each service on this computer. A device that is blocked, or may not use services, can use none of them.",
                muted,
            ));
        for svc in services {
            let rule = rules.get(&svc.name).cloned().unwrap_or(ServiceAccess::Everyone);
            let (session_a, session_b) = (self.session.clone(), self.session.clone());
            let (name_a, name_b) = (svc.name.clone(), svc.name.clone());
            let (picker, chips) = crate::ui::service_access_picker(
                &format!("svc-{}", svc.name),
                &rule,
                &devices,
                false,
                theme.border,
                move |to, cx| {
                    let name = name_a.clone();
                    session_a.update(cx, |s, cx| s.set_service_access(name, to, cx));
                },
                move |npub, on, cx| {
                    let name = name_b.clone();
                    session_b.update(cx, |s, cx| s.choose_for_service(name, npub, on, cx));
                },
            );
            let detail = kind_detail(&svc);
            let icon = if svc.kind == ServiceKind::Web { IconName::Globe } else { IconName::Database };
            let mut rows = vec![
                crate::ui::row(
                    Some(Icon::new(icon).with_size(px(16.)).text_color(muted).into_any_element()),
                    Label::new(svc.name.clone()).font_weight(FontWeight::MEDIUM),
                    Some(muted_line(detail, muted)),
                    picker,
                )
                .into_any_element(),
            ];
            if let Some(mut chips) = chips {
                chips = chips.px_4().pb_3();
                if devices.is_empty() {
                    chips = chips.child(muted_line("No other devices yet.", muted));
                }
                if matches!(&rule, ServiceAccess::Chosen(c) if c.is_empty()) && !devices.is_empty() {
                    chips = chips.child(muted_line("Nobody chosen yet, so nobody can use it.", muted));
                }
                rows.push(chips.into_any_element());
            }
            if let Some(who) = waits.get(&svc.name) {
                let text = format!("Every device sees this name until Noscat is updated on: {who}.");
                rows.push(div().px_4().pb_3().child(muted_line(text, muted)).into_any_element());
            }
            out = out.child(crate::ui::card(rows, theme.border, Some(theme.background)));
        }
        out = out.child(muted_line(
            "A device sees only the names of services it may use. Older devices that ask by port get the same rule. If a port could mean more than one service, they are refused.",
            muted,
        ));
        out.into_any_element()
    }

    fn activity_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let (border, surface) = (theme.border, theme.background);
        let (asks, open, hosted, refusals, recent, watching) = {
            let s = self.session.read(cx);
            let asks: Vec<_> = s
                .control
                .asks
                .iter()
                .map(|a| (a.id, s.peer_name(&a.peer), a.group, a.asked.elapsed().as_secs()))
                .collect();
            let open: Vec<_> = s
                .control
                .open
                .iter()
                .map(|o| (o.id, s.peer_name(&o.peer), o.group, o.service.clone(), o.secs))
                .collect();
            let hosted: Vec<_> =
                s.control.hosted.iter().map(|h| (h.id, s.peer_name(&h.peer), h.started.elapsed().as_secs())).collect();
            let refusals: Vec<_> = s
                .control
                .refusals
                .iter()
                .map(|r| {
                    (
                        r.peer.clone(),
                        s.peer_name(&r.peer),
                        r.group,
                        r.service.clone(),
                        r.count,
                        r.last_secs_ago,
                        s.control.blocked.contains(&r.peer),
                        s.roster.iter().any(|d| d.npub == r.peer),
                    )
                })
                .collect();
            let recent: Vec<_> =
                s.control.recent.iter().map(|e| (s.peer_name(&e.peer), e.secs, e.ended.elapsed().as_secs())).collect();
            let watching =
                s.control.watching.as_ref().map(|w| (s.peer_name(&w.peer), w.started.elapsed().as_secs(), w.controls));
            (asks, open, hosted, refusals, recent, watching)
        };
        let mut out = div().flex().flex_col().gap_5().w_full();

        // Waiting.
        if !asks.is_empty() {
            let mut rows = Vec::new();
            for (id, who, group, age) in asks {
                let what = match group {
                    AccessGroup::Control => format!("{who} wants to open a terminal"),
                    AccessGroup::Services => format!("{who} wants to use a service"),
                    AccessGroup::Send => format!("{who} wants to send something"),
                    AccessGroup::Screen => format!("{who} wants to see this screen"),
                    AccessGroup::ScreenControl => format!("{who} wants to control this screen"),
                };
                let answer = |label: &'static str, a: AccessAnswer, cx: &mut Context<Self>| {
                    Button::new(SharedString::from(format!("act-{id}-{label}"))).label(label).compact().on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.session.update(cx, |s, cx| s.answer_access(id, a, cx));
                        }),
                    )
                };
                let buttons = div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(answer("Deny", AccessAnswer::Deny, cx).ghost())
                    .child(answer("Allow once", AccessAnswer::Once, cx))
                    .child(answer("Always allow", AccessAnswer::Always, cx).primary());
                rows.push(
                    crate::ui::row(
                        None,
                        Label::new(what),
                        Some(muted_line(format!("{} ago", span(age)), muted)),
                        buttons,
                    )
                    .into_any_element(),
                );
            }
            out = out.child(div().flex().flex_col().child(section("Waiting", muted)).child(crate::ui::card(
                rows,
                border,
                Some(surface),
            )));
        }

        // Open now.
        let mut rows = Vec::new();
        for (id, who, group, service, secs) in open {
            let what = match (group, service) {
                (AccessGroup::Send, _) => format!("{who} is sending a file"),
                (_, Some(svc)) => format!("{who} is using {svc}"),
                (_, None) => format!("{who} is using a service"),
            };
            let end = Button::new(SharedString::from(format!("disconnect-{id}")))
                .label("Disconnect")
                .compact()
                .danger()
                .on_click(
                    cx.listener(move |this, _, _, cx| this.session.update(cx, |s, cx| s.disconnect_stream(id, cx))),
                );
            rows.push(
                crate::ui::row(None, Label::new(what), Some(muted_line(format!("For {}", span(secs)), muted)), end)
                    .into_any_element(),
            );
        }
        for (id, who, secs) in hosted {
            let end = Button::new(SharedString::from(format!("end-term-{id}")))
                .label("End")
                .compact()
                .danger()
                .on_click(cx.listener(move |this, _, _, cx| this.session.update(cx, |s, cx| s.end_hosted(id, cx))));
            rows.push(
                crate::ui::row(
                    None,
                    Label::new(format!("{who} has a terminal open")),
                    Some(muted_line(format!("For {}", span(secs)), muted)),
                    end,
                )
                .into_any_element(),
            );
        }
        if let Some((who, secs, controls)) = watching {
            let end = Button::new("activity-stop-watching")
                .label("Stop")
                .compact()
                .danger()
                .on_click(cx.listener(|this, _, _, cx| this.session.update(cx, |s, cx| s.stop_watching(cx))));
            rows.push(
                crate::ui::row(
                    None,
                    Label::new(format!("{who} is {} this screen", if controls { "controlling" } else { "watching" })),
                    Some(muted_line(format!("For {}", span(secs)), muted)),
                    end,
                )
                .into_any_element(),
            );
        }
        let refresh = Button::new("activity-refresh")
            .icon(IconName::RefreshCw)
            .ghost()
            .xsmall()
            .tooltip("Refresh")
            .on_click(cx.listener(|this, _, _, cx| this.session.update(cx, |s, cx| s.refresh_activity(cx))));
        let open_body = if rows.is_empty() {
            muted_line("Nothing is open right now.", muted).into_any_element()
        } else {
            crate::ui::card(rows, border, Some(surface)).into_any_element()
        };
        out = out.child(
            div()
                .flex()
                .flex_col()
                .child(div().flex().flex_row().items_center().child(section("Open now", muted).flex_1()).child(refresh))
                .child(open_body),
        );

        // Recently refused.
        let mut rows = Vec::new();
        for (npub, who, group, service, count, ago, blocked, member) in &refusals {
            let what = match (group, service) {
                (_, Some(svc)) => svc.clone(),
                (AccessGroup::Send, None) => "sending".into(),
                (AccessGroup::Services, None) => "services".into(),
                (AccessGroup::Control, None) => "terminal".into(),
                (AccessGroup::Screen, None) => "seeing this screen".into(),
                (AccessGroup::ScreenControl, None) => "controlling this screen".into(),
            };
            let times = if *count == 1 { "once".to_string() } else { format!("{count} times") };
            let why = if *blocked { " Blocked." } else { "" };
            let npub = npub.clone();
            // A device no longer in the mesh has no rules to open.
            let open_rules = member.then(|| {
                Button::new(SharedString::from(format!("refusal-rules-{npub}-{what}")))
                    .label("Open rules")
                    .compact()
                    .ghost()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let npub = npub.clone();
                        this.session.update(cx, |s, cx| s.open_access(AccessPage::Devices, Some(npub), cx));
                    }))
            });
            rows.push(
                crate::ui::row(
                    None,
                    Label::new(format!("{who}, {what}, refused {times}")),
                    Some(muted_line(format!("Last {} ago.{why}", span(*ago)), muted)),
                    div().children(open_rules),
                )
                .into_any_element(),
            );
        }
        let clear = (!refusals.is_empty()).then(|| {
            Button::new("refusals-clear").label("Clear").compact().ghost().on_click(cx.listener(|this, _, _, cx| {
                this.session.update(cx, |s, cx| s.clear_refusals(cx));
            }))
        });
        let refused_body = if rows.is_empty() {
            muted_line("Nothing refused in the last 7 days.", muted).into_any_element()
        } else {
            crate::ui::card(rows, border, Some(surface)).into_any_element()
        };
        out = out.child(
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .child(section("Recently refused", muted).flex_1())
                        .children(clear),
                )
                .child(refused_body),
        );

        // Terminal sessions that ended (since this app started).
        if !recent.is_empty() {
            let rows: Vec<AnyElement> = recent
                .into_iter()
                .map(|(who, secs, ago)| {
                    crate::ui::row(
                        None,
                        Label::new(format!("{who}, for {}", span(secs))),
                        Some(muted_line(format!("Ended {} ago", span(ago)), muted)),
                        div(),
                    )
                    .into_any_element()
                })
                .collect();
            out = out.child(
                div().flex().flex_col().child(section("Recent terminal sessions", muted)).child(crate::ui::card(
                    rows,
                    border,
                    Some(surface),
                )),
            );
        }
        out = out.child(muted_line(
            "Kept on this computer for 7 days or 200 entries, whichever comes first. Never in logs or bug reports.",
            muted,
        ));
        out.into_any_element()
    }

    fn defaults_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let Some(defaults) = self.session.read(cx).control.defaults else {
            return muted_line("Loading...", muted).into_any_element();
        };
        let devices = self.devices(cx);
        let follow: Vec<String> = devices.iter().filter(|d| !d.custom && !d.blocked).map(|d| d.name.clone()).collect();
        let own: Vec<String> = devices.iter().filter(|d| d.custom || d.blocked).map(|d| d.name.clone()).collect();
        let mut intro = match follow.as_slice() {
            [] => "No device follows the defaults right now.".to_string(),
            names => format!("Applies now to {}.", names.join(", ")),
        };
        if !own.is_empty() {
            intro.push_str(&format!(
                " {} {} rules of their own and are not affected.",
                own.join(", "),
                if own.len() == 1 { "has" } else { "have" }
            ));
        }
        let mut rows = Vec::new();
        for group in groups(self.session.read(cx).settings.share_screen) {
            let (title, what, icon) = group_title(group);
            rows.push(
                crate::ui::row(
                    Some(Icon::new(icon).with_size(px(16.)).text_color(muted).into_any_element()),
                    Label::new(title),
                    Some(muted_line(self.group_note(group, &defaults, what, cx), muted)),
                    self.rule_control(None, String::new(), group, rule_of(&defaults, group), cx),
                )
                .into_any_element(),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .w_full()
            .child(Label::new("For devices without rules of their own").font_weight(FontWeight::MEDIUM))
            .child(muted_line(intro, muted))
            .child(crate::ui::card(rows, theme.border, Some(theme.background)))
            .child(muted_line("Who may use each service is set on the Services tab.", muted))
            .into_any_element()
    }
}

/// A device's initial on its own colour.
fn avatar(id: &str, name: &str) -> impl IntoElement {
    crate::ui::initial_circle(id, name, 32.)
}

/// "Web, port 3000" or "TCP, port 22": a saved service as Access lists it.
fn kind_detail(svc: &noscat_client::Service) -> String {
    match (svc.host, svc.kind) {
        (Some(ip), ServiceKind::Web) => format!("Web, {ip} on the network"),
        (Some(ip), ServiceKind::Tcp) => format!("TCP, {ip} on the network"),
        (None, ServiceKind::Web) => format!("Web, port {}", svc.port),
        (None, ServiceKind::Tcp) => format!("TCP, port {}", svc.port),
    }
}

impl Render for AccessView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (page, waiting) = {
            let s = self.session.read(cx);
            (s.control.page, s.control.asks.len())
        };
        let me = cx.entity().downgrade();
        let tabs = TabBar::new("access-tabs")
            .underline()
            .px_4()
            .selected_index(AccessPage::ALL.iter().position(|p| *p == page).unwrap_or(0))
            .children(AccessPage::ALL.into_iter().map(|p| {
                let label = if p == AccessPage::Activity && waiting > 0 {
                    format!("Activity ({waiting})")
                } else {
                    p.label().to_string()
                };
                Tab::new().label(label)
            }))
            .on_click(move |i, _, cx| {
                let page = AccessPage::ALL[*i];
                let _ = me.update(cx, |this, cx| {
                    this.session.update(cx, |s, cx| {
                        s.control.page = page;
                        if page == AccessPage::Activity {
                            s.refresh_activity(cx);
                        }
                        cx.notify();
                    });
                });
            });
        let body = match page {
            AccessPage::Devices => self.devices_tab(cx),
            AccessPage::Services => self.services_tab(cx),
            AccessPage::Activity => self.activity_tab(cx),
            AccessPage::Defaults => self.defaults_tab(cx),
        };
        let padded = page != AccessPage::Devices;
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(tabs)
            .child(div().id("access-body").flex_1().min_h_0().when(padded, |d| d.overflow_y_scroll().p_6()).child(body))
    }
}
