//! Control (0.6): terminals this computer opens on members, terminals
//! members have open here, the access rules that decide who may do what,
//! and the asks waiting on the user. Client calls block, so every one runs
//! on the background executor (AGENTS.md); results come back as updates.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::gpui::{AnyWindowHandle, Context, WeakEntity};
use noscat_client::screen::{Limits, ScreenHost};
use noscat_client::{
    AccessAnswer, AccessGroup, AccessOutcome, AccessRefusal, AccessRule, AccessRules, Event, OpenStream, ServiceAccess,
};

use super::Session;
use crate::views::screen::{ScreenWindow, Shown};
use crate::views::terminal::TerminalView;

/// How many ended sessions Activity lists.
const RECENT: usize = 5;

/// A member asking to do something that asks first (control).
#[derive(Debug, Clone)]
pub struct AccessAsk {
    pub id: u64,
    pub peer: String,
    pub group: AccessGroup,
    pub asked: Instant,
}

/// A terminal a member has open on this computer.
#[derive(Debug, Clone)]
pub struct Hosted {
    pub id: u64,
    pub peer: String,
    pub started: Instant,
}

/// The member seeing this computer's screen (0.12.0).
#[derive(Debug, Clone)]
pub struct Watching {
    pub id: u64,
    pub peer: String,
    pub started: Instant,
    /// It acts on the screen, too.
    pub controls: bool,
}

/// A hosted session that ended, for Settings.
#[derive(Debug, Clone)]
pub struct Ended {
    pub peer: String,
    pub secs: u64,
    pub ended: Instant,
}

/// A terminal window on a member.
struct Viewer {
    view: WeakEntity<TerminalView>,
    peer: String,
    /// The client's session id, once started.
    session: Option<u64>,
}

#[derive(Default)]
pub struct ControlState {
    viewers: Vec<Viewer>,
    screens: Vec<Shown>,
    /// Output and exits that beat the start result to the main thread.
    early_output: BTreeMap<u64, Vec<Vec<u8>>>,
    early_exit: BTreeMap<u64, String>,
    pub asks: Vec<AccessAsk>,
    pub hosted: Vec<Hosted>,
    /// One at a time.
    pub watching: Option<Watching>,
    /// The desktop's prompt for the screen to share is open.
    pub choosing_screen: bool,
    pub recent: Vec<Ended>,
    /// Members that refused this computer a terminal, with the reason
    /// (the Devices row greys its Terminal button and says why).
    pub refused: BTreeMap<String, String>,
    /// The rules everyone without their own gets.
    pub defaults: Option<AccessRules>,
    /// The rules that apply to each member.
    pub rules: BTreeMap<String, AccessRules>,
    /// Members with rules of their own.
    pub custom: BTreeSet<String>,
    /// Blocked members (0.10.0).
    pub blocked: BTreeSet<String>,
    /// Who may use each of this computer's saved services (0.10.0).
    pub service_rules: BTreeMap<String, ServiceAccess>,
    /// Services whose names every device sees until these devices, which
    /// may use them, update to 0.12.0.
    pub name_waits: BTreeMap<String, Vec<String>>,
    /// What the rules refused, newest first (Activity).
    pub refusals: Vec<AccessRefusal>,
    /// Forwards and files members have open here (Activity).
    pub open: Vec<OpenStream>,
    /// The Access page's tab, and the device open on its Devices tab; other
    /// pages set them to open Access at the right place.
    pub page: AccessPage,
    pub selected: Option<String>,
    /// The mesh's STUN servers.
    pub stun: Vec<String>,
}

/// The Access page's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccessPage {
    #[default]
    Devices,
    Services,
    Activity,
    Defaults,
}

impl AccessPage {
    pub const ALL: [AccessPage; 4] =
        [AccessPage::Devices, AccessPage::Services, AccessPage::Activity, AccessPage::Defaults];

    pub fn label(self) -> &'static str {
        match self {
            AccessPage::Devices => "Devices",
            AccessPage::Services => "Services",
            AccessPage::Activity => "Activity",
            AccessPage::Defaults => "Defaults",
        }
    }
}

/// Who may use a service, in a few words ("Everyone", "Laptop and Phone").
pub fn service_rule_words(rule: &ServiceAccess, name: impl Fn(&str) -> String) -> String {
    match rule {
        ServiceAccess::Everyone => "Everyone".into(),
        ServiceAccess::Nobody => "Nobody".into(),
        ServiceAccess::Chosen(v) if v.is_empty() => "Nobody chosen yet".into(),
        ServiceAccess::Chosen(v) => {
            let names: Vec<String> = v.iter().map(|n| name(n)).collect();
            match names.as_slice() {
                [one] => one.clone(),
                [a, b] => format!("{a} and {b}"),
                [a, rest @ ..] => format!("{a} and {} more", rest.len()),
                [] => unreachable!(),
            }
        }
    }
}

/// "40 s", "12 min", "3 h".
pub fn span(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} s"),
        60..=3599 => format!("{} min", secs / 60),
        _ => format!("{} h", secs / 3600),
    }
}

pub fn rule_of(rules: &AccessRules, group: AccessGroup) -> AccessRule {
    match group {
        AccessGroup::Send => rules.send,
        AccessGroup::Services => rules.services,
        AccessGroup::Control => rules.control,
        AccessGroup::Screen => rules.screen,
        AccessGroup::ScreenControl => rules.screen_control,
    }
}

impl Session {
    /// Once a client runs: this app answers access asks, so control can
    /// ask instead of refusing; then load the rules.
    pub(super) fn after_start(&mut self, cx: &mut Context<Self>) {
        let host = self.settings.share_screen.then(|| self.screen_host(cx));
        self.on_client(
            cx,
            |c| {
                c.set_access_prompts(true);
                if host.is_some() {
                    c.share_screen(host);
                }
            },
            |s, (), cx| s.refresh_access(cx),
        );
    }

    /// The screen to share, opened with the saved token; the token each
    /// session brings is saved in its place.
    fn screen_host(&mut self, cx: &mut Context<Self>) -> Arc<dyn ScreenHost> {
        let (tx, rx) = async_channel::unbounded();
        cx.spawn(async move |this, cx| {
            while let Ok(token) = rx.recv().await {
                let saved = this.update(cx, |s, _| {
                    // Turned off meanwhile: nothing to keep.
                    if s.settings.share_screen {
                        s.settings.screen_token = token;
                        let _ = s.settings.store();
                    }
                });
                if saved.is_err() {
                    break;
                }
            }
        })
        .detach();
        Arc::new(crate::screen::Host::new(self.settings.screen_token.clone(), tx))
    }

    /// Let other devices ask to see this computer's screen, or stop. On:
    /// the desktop asks which screen first, now, while somebody is here.
    pub fn set_share_screen(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.control.choosing_screen || self.settings.share_screen == on {
            return;
        }
        if !on {
            self.settings.share_screen = false;
            self.settings.screen_token = None;
            let _ = self.settings.store();
            cx.notify();
            self.on_client(cx, |c| c.share_screen(None), |_, (), _| {});
            return;
        }
        self.control.choosing_screen = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let chosen = cx.background_executor().spawn(async { crate::screen::choose() }).await;
            let _ = this.update(cx, |s, cx| {
                s.control.choosing_screen = false;
                match chosen {
                    Ok(token) => {
                        s.settings.share_screen = true;
                        s.settings.screen_token = token;
                        if let Err(e) = s.settings.store() {
                            s.last_error = Some(format!("could not save settings: {e}"));
                        }
                        let host = s.screen_host(cx);
                        s.on_client(cx, |c| c.share_screen(Some(host)), |_, (), _| {});
                    }
                    Err(why) => s.last_error = Some(why),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Stop the member watching this screen.
    pub fn stop_watching(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.control.watching.as_ref().map(|w| w.id) else { return };
        self.on_client(
            cx,
            move |c| {
                c.end_screen(id);
            },
            |_, (), _| {},
        );
    }

    /// Take the mouse and keyboard back; the member may go on watching.
    pub fn stop_controlling(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.control.watching.as_ref().map(|w| w.id) else { return };
        self.on_client(
            cx,
            move |c| {
                c.end_screen_input(id);
            },
            |_, (), _| {},
        );
    }

    /// The tray icon says when a member has a terminal here or watches.
    fn show_hosting(&self) {
        crate::tray::set_hosting(!self.control.hosted.is_empty(), self.control.watching.is_some());
    }

    /// The client stopped: its hosted sessions and asks went with it.
    pub(super) fn control_stopped(&mut self, cx: &mut Context<Self>) {
        self.control.asks.clear();
        // The old client's streams (their ids start over with the next)
        // and work it can no longer answer.
        self.control.open.clear();
        self.suggest.looking = false;
        self.suggest.network.clear();
        // Terminal windows on members: their sessions were the old
        // client's, and the next one reuses the ids.
        for v in std::mem::take(&mut self.control.viewers) {
            let _ =
                v.view.update(cx, |v, cx| v.ended("The connection was lost: this computer went offline.".into(), cx));
        }
        for w in std::mem::take(&mut self.control.screens) {
            let _ =
                w.view.update(cx, |v, cx| v.ended("The connection was lost: this computer went offline.".into(), cx));
        }
        self.control.early_output.clear();
        self.control.early_exit.clear();
        self.control.hosted.clear();
        self.control.watching = None;
        self.show_hosting();
    }

    /// Reload rules, blocks, service rules, Activity and STUN servers.
    pub fn refresh_access(&mut self, cx: &mut Context<Self>) {
        let npubs: Vec<String> =
            self.roster.iter().map(|d| d.npub.clone()).filter(|n| Some(n) != self.my_npub.as_ref()).collect();
        self.on_client(
            cx,
            move |client| {
                let defaults = client.access_defaults();
                let rules: BTreeMap<String, AccessRules> =
                    npubs.iter().filter_map(|n| client.access_of(n).ok().map(|r| (n.clone(), r))).collect();
                let custom: BTreeSet<String> = client.access_devices().into_iter().map(|(n, _)| n).collect();
                let blocked: BTreeSet<String> = client.blocked().into_iter().collect();
                let services: BTreeMap<String, ServiceAccess> = client
                    .services()
                    .into_iter()
                    .filter_map(|s| client.service_access(&s.name).ok().map(|r| (s.name, r)))
                    .collect();
                let waits: BTreeMap<String, Vec<String>> = client
                    .services()
                    .into_iter()
                    .filter_map(|s| client.service_name_waits(&s.name).ok().map(|w| (s.name, w)))
                    .filter(|(_, w)| !w.is_empty())
                    .collect();
                let activity = (client.access_refusals(), client.open_streams());
                (defaults, rules, custom, blocked, (services, waits), activity, client.mesh_stun())
            },
            |s, (defaults, rules, custom, blocked, (services, waits), (refusals, open), stun), _| {
                s.control.defaults = Some(defaults);
                s.control.rules = rules;
                s.control.custom = custom;
                s.control.blocked = blocked;
                s.control.service_rules = services;
                s.control.name_waits = waits;
                s.control.refusals = refusals;
                s.control.open = open;
                s.control.stun = stun;
            },
        );
    }

    /// Reload only Activity's lists (a refusal, a connection opened or
    /// ended).
    pub fn refresh_activity(&mut self, cx: &mut Context<Self>) {
        self.on_client(
            cx,
            |c| (c.access_refusals(), c.open_streams()),
            |s, (refusals, open), _| {
                s.control.refusals = refusals;
                s.control.open = open;
            },
        );
    }

    /// Open the Access page at `page`, on `device` for the Devices tab.
    pub fn open_access(&mut self, page: AccessPage, device: Option<String>, cx: &mut Context<Self>) {
        self.control.page = page;
        if device.is_some() {
            self.control.selected = device;
        }
        self.set_tab(crate::app::Tab::Access, cx);
    }

    /// Block or unblock a member; blocking ends what it has open here.
    pub fn set_blocked(&mut self, member: String, blocked: bool, cx: &mut Context<Self>) {
        self.on_client(
            cx,
            move |c| c.set_blocked(&member, blocked),
            |s, done, cx| {
                if let Err(e) = done {
                    s.last_error = Some(format!("Couldn't change the block: {e}"));
                }
                s.refresh_access(cx);
            },
        );
    }

    /// Set who may use one of this computer's services.
    pub fn set_service_access(&mut self, name: String, access: ServiceAccess, cx: &mut Context<Self>) {
        self.control.service_rules.insert(name.clone(), access.clone());
        cx.notify();
        self.on_client(
            cx,
            move |c| c.set_service_access(&name, &access),
            |s, done, cx| {
                if let Err(e) = done {
                    s.last_error = Some(format!("Couldn't change who may use the service: {e}"));
                }
                s.refresh_access(cx);
            },
        );
    }

    /// Give or take one member's use of a service set to chosen devices.
    pub fn choose_for_service(&mut self, name: String, member: String, chosen: bool, cx: &mut Context<Self>) {
        // Shown at once; the client (choose_service_device, the merge the
        // CLI's expose allow and deny use too) has the last word.
        if let Some(ServiceAccess::Chosen(v)) = self.control.service_rules.get_mut(&name) {
            v.retain(|d| *d != member);
            if chosen {
                v.push(member.clone());
            }
            cx.notify();
        }
        self.on_client(
            cx,
            move |c| c.choose_service_device(&name, &member, chosen),
            |s, done, cx| {
                if let Err(e) = done {
                    s.last_error = Some(format!("Couldn't change who may use the service: {e}"));
                }
                s.refresh_access(cx);
            },
        );
    }

    /// End a forward or file a member has open here.
    pub fn disconnect_stream(&mut self, id: u64, cx: &mut Context<Self>) {
        self.control.open.retain(|o| o.id != id);
        cx.notify();
        self.on_client(cx, move |c| c.disconnect(id), |s, _, cx| s.refresh_activity(cx));
    }

    /// Forget Activity's refusals.
    pub fn clear_refusals(&mut self, cx: &mut Context<Self>) {
        self.control.refusals.clear();
        cx.notify();
        self.on_client(cx, |c| c.clear_access_refusals(), |_, (), _| {});
    }

    /// Set a rule (`None` member: everyone without their own; `None`
    /// rule: back to the default).
    pub fn set_access(
        &mut self,
        member: Option<String>,
        group: AccessGroup,
        rule: Option<AccessRule>,
        cx: &mut Context<Self>,
    ) {
        self.on_client(
            cx,
            move |c| c.set_access(member.as_deref(), group, rule),
            |s, done, cx| {
                if let Err(e) = done {
                    s.last_error = Some(format!("Couldn't change access: {e}"));
                }
                s.refresh_access(cx);
            },
        );
    }

    /// Drop a member's own rules: the defaults apply again.
    pub fn reset_access(&mut self, member: String, cx: &mut Context<Self>) {
        self.on_client(
            cx,
            move |c| c.reset_access(&member),
            |s, done, cx| {
                if let Err(e) = done {
                    s.last_error = Some(format!("Couldn't reset access: {e}"));
                }
                s.refresh_access(cx);
            },
        );
    }

    /// Answer an ask.
    pub fn answer_access(&mut self, id: u64, answer: AccessAnswer, cx: &mut Context<Self>) {
        self.control.asks.retain(|a| a.id != id);
        cx.notify();
        // Gone already (timed out, or the member gave up) is fine.
        self.on_client(
            cx,
            move |c| {
                let _ = c.answer_access(id, answer);
            },
            move |s, (), cx| {
                if answer == AccessAnswer::Always {
                    s.refresh_access(cx);
                }
            },
        );
    }

    /// End a terminal a member has open here.
    pub fn end_hosted(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        cx.background_executor()
            .spawn(async move {
                client.end_terminal(id);
            })
            .detach();
    }

    /// Replace the mesh's STUN servers.
    pub fn set_mesh_stun(&mut self, servers: Vec<String>, cx: &mut Context<Self>) {
        self.on_client(
            cx,
            move |c| c.set_mesh_stun(&servers),
            |s, done, cx| {
                match done {
                    Ok(()) => s.toasts.push(super::Toast::Done("STUN servers saved.".into())),
                    Err(e) => s.last_error = Some(format!("Couldn't save the STUN servers: {e}")),
                }
                s.refresh_access(cx);
            },
        );
    }

    /// The window that shows this member's screen, if one is open.
    pub fn screen_window(&self, peer: &str) -> Option<AnyWindowHandle> {
        self.control.screens.iter().find(|w| w.peer == peer && w.view.upgrade().is_some()).map(|w| w.window)
    }

    /// Start the session for a window on a member's screen, once it knows
    /// its size.
    pub fn start_screen(
        &mut self,
        view: WeakEntity<ScreenWindow>,
        window: AnyWindowHandle,
        peer: String,
        limits: Limits,
        cx: &mut Context<Self>,
    ) {
        let name = self.peer_name(&peer);
        let Some(client) = self.client.clone() else {
            let _ = view.update(cx, |v, cx| v.ended("This computer isn't connected.".into(), cx));
            return;
        };
        self.control.screens.retain(|w| w.view.upgrade().is_some());
        self.control.screens.push(Shown { view: view.clone(), window, peer: peer.clone() });
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let started = cx.background_executor().spawn(async move { client.open_screen(&peer, limits) }).await;
            let _ = this.update(cx, |s, cx| match started {
                // Opened on a client that went offline meanwhile: the
                // window already says so; dropping it ends the session.
                Ok(_) if s.generation != generation => {}
                Ok(screen) => {
                    let _ = view.update(cx, |v, cx| v.started(screen, cx));
                }
                Err(e) => {
                    let e = e.to_string();
                    let text = if e.contains("not permitted") {
                        format!("{name} did not let this computer see its screen.")
                    } else if e.contains("does not offer") {
                        format!("{name} can't share its screen right now.")
                    } else if e.contains("another device") {
                        format!("Another device is viewing {name}'s screen.")
                    } else {
                        s.scrub_npubs(&format!("Couldn't open {name}'s screen: {}", Session::human_reason(&e)))
                    };
                    let _ = view.update(cx, |v, cx| v.ended(text, cx));
                }
            });
        })
        .detach();
    }

    /// Start the session for a terminal window, once it knows its size.
    pub fn start_terminal(
        &mut self,
        view: WeakEntity<TerminalView>,
        peer: String,
        cols: u16,
        rows: u16,
        cx: &mut Context<Self>,
    ) {
        let name = self.peer_name(&peer);
        let Some(client) = self.client.clone() else {
            let _ = view.update(cx, |v, cx| v.ended("This computer isn't connected.".into(), cx));
            return;
        };
        self.control.viewers.retain(|v| v.view.upgrade().is_some());
        self.control.viewers.push(Viewer { view: view.clone(), peer: peer.clone(), session: None });
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let target = peer.clone();
            let started = cx
                .background_executor()
                .spawn(async move { client.start_terminal(&target, cols, rows, "xterm-256color") })
                .await;
            let _ = this.update(cx, |s, cx| match started {
                // Opened on a client that went offline meanwhile: the
                // window already says so; the handle ends the session.
                Ok(_) if s.generation != generation => {}
                Ok(handle) => {
                    let id = handle.id();
                    s.control.refused.remove(&peer);
                    if let Some(v) = s.control.viewers.iter_mut().find(|v| v.view == view && v.session.is_none()) {
                        v.session = Some(id);
                    }
                    let output = s.control.early_output.remove(&id).unwrap_or_default();
                    let exit = s.control.early_exit.remove(&id);
                    let _ = view.update(cx, |v, cx| {
                        v.started(handle, cx);
                        for data in output {
                            v.feed(&data, cx);
                        }
                        if let Some(text) = exit {
                            v.ended(text, cx);
                        }
                    });
                    cx.notify();
                }
                Err(e) => {
                    let e = e.to_string();
                    let lower = e.to_lowercase();
                    let text = if lower.contains("not permitted") {
                        let why = format!("{name} doesn't allow terminals from this computer");
                        s.control.refused.insert(peer.clone(), why.clone());
                        format!("{why}.")
                    } else if lower.contains("does not offer") {
                        let why = format!("{name} doesn't offer a terminal");
                        s.control.refused.insert(peer.clone(), why.clone());
                        format!("{why}.")
                    } else if lower.contains("refused") {
                        format!("{name} said no, or nobody answered in time.")
                    } else {
                        s.scrub_npubs(&format!("Couldn't open a terminal on {name}: {}", Session::human_reason(&e)))
                    };
                    s.control.viewers.retain(|v| v.view != view);
                    let _ = view.update(cx, |v, cx| v.ended(text, cx));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn control_event(&mut self, ev: Event, cx: &mut Context<Self>) {
        match ev {
            Event::AccessRequest { id, peer, group } => {
                if !self.control.asks.iter().any(|a| a.id == id) {
                    self.control.asks.push(AccessAsk { id, peer, group, asked: Instant::now() });
                }
                // It needs an answer within a minute: bring the window up,
                // reopening it when it was closed to the tray.
                cx.defer(crate::views::show_main_window);
            }
            Event::AccessResolved { id, outcome, .. } => {
                self.control.asks.retain(|a| a.id != id);
                if outcome == AccessOutcome::TimedOut {
                    self.toasts.push(super::Toast::Done("An access request expired unanswered.".into()));
                }
                self.refresh_activity(cx);
            }
            Event::AccessRefused { .. } => self.refresh_activity(cx),
            Event::ScreenWaiting { peer, input } => {
                for w in self.control.screens.iter().filter(|w| w.peer == peer) {
                    let _ = w.view.update(cx, |v, cx| v.waiting(input, cx));
                }
            }
            Event::ScreenInputEnded { peer } => {
                for w in self.control.screens.iter().filter(|w| w.peer == peer) {
                    let _ = w.view.update(cx, |v, cx| v.control_ended(cx));
                }
            }
            Event::TerminalWaiting { peer } => {
                for v in self.control.viewers.iter().filter(|v| v.peer == peer && v.session.is_none()) {
                    let _ = v.view.update(cx, |v, cx| v.waiting(cx));
                }
            }
            Event::TerminalOpened { id, peer } => {
                self.control.hosted.push(Hosted { id, peer, started: Instant::now() });
                self.show_hosting();
            }
            Event::TerminalClosed { id, peer, secs, error } => {
                self.control.hosted.retain(|h| h.id != id);
                self.show_hosting();
                self.control.recent.insert(0, Ended { peer: peer.clone(), secs, ended: Instant::now() });
                self.control.recent.truncate(RECENT);
                if let Some(e) = error {
                    let msg = format!(
                        "{}'s terminal on this computer ended: {}",
                        self.peer_name(&peer),
                        Session::human_reason(&e)
                    );
                    self.last_error = Some(self.scrub_npubs(&msg));
                }
            }
            Event::ScreenOpened { id, peer } => {
                // Said even with the window closed, whether it was asked
                // about or not.
                super::notify(
                    format!("{} is watching this screen", self.peer_name(&peer)),
                    format!("Stop it from {} or its tray icon.", crate::APP_NAME),
                );
                self.control.watching = Some(Watching { id, peer, started: Instant::now(), controls: false });
                self.show_hosting();
            }
            Event::ScreenInput { id, peer, on } => {
                if on {
                    super::notify(
                        format!("{} is controlling this screen", self.peer_name(&peer)),
                        format!("Stop it from {} or its tray icon.", crate::APP_NAME),
                    );
                }
                if let Some(w) = self.control.watching.as_mut().filter(|w| w.id == id) {
                    w.controls = on;
                }
            }
            Event::ScreenClosed { id, .. } => {
                if self.control.watching.as_ref().is_some_and(|w| w.id == id) {
                    self.control.watching = None;
                }
                self.show_hosting();
            }
            Event::TerminalOutput { session, data } => {
                match self.control.viewers.iter().find(|v| v.session == Some(session)) {
                    Some(v) => {
                        let _ = v.view.update(cx, |v, cx| v.feed(&data, cx));
                    }
                    None => self.control.early_output.entry(session).or_default().push(data),
                }
                // Output repaints only its window.
                return;
            }
            Event::TerminalExited { session, code, error } => {
                let text = match (code, error) {
                    (Some(0), _) => "The session ended.".to_string(),
                    (Some(c), _) => format!("The shell exited with status {c}."),
                    (None, Some(e)) => {
                        self.scrub_npubs(&format!("The connection was lost: {}", Session::human_reason(&e)))
                    }
                    (None, None) => "The session ended.".to_string(),
                };
                match self.control.viewers.iter().position(|v| v.session == Some(session)) {
                    Some(i) => {
                        let v = self.control.viewers.remove(i);
                        let _ = v.view.update(cx, |v, cx| v.ended(text, cx));
                    }
                    None => {
                        self.control.early_exit.insert(session, text);
                    }
                }
                return;
            }
            _ => {}
        }
        cx.notify();
    }
}
