//! Suggested services (0.10.0): what this computer listens on that it
//! could share, shown on the Services page with Share, Not now and Don't
//! ask again; what devices on the network announce, when the user asks;
//! and, while the app is open, an offer when a dev server starts. Nothing
//! is shared until the user shares it, the list stays on this computer
//! and out of logs, and no port is contacted (the client reads the
//! system's socket tables).

use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::gpui::Context;
use noscat_client::{ServiceKind, Suggestion};

use super::{Session, Toast};

/// How often the app looks for a newly started dev server.
const DEV_WATCH: Duration = Duration::from_secs(10);

/// How long the network is asked (DNS-SD).
const NETWORK_WAIT: Duration = Duration::from_secs(4);

/// Programs that run dev servers, and the ports they usually take.
const DEV_PROGRAMS: &[&str] =
    &["node", "deno", "bun", "python", "python3", "ruby", "php", "hugo", "zola", "uvicorn", "gunicorn"];
const DEV_PORTS: &[u16] = &[3000, 3001, 4000, 4200, 4321, 5000, 5173, 5174, 8000, 8080, 8081, 8888];

#[derive(Default)]
pub struct SuggestState {
    /// This computer's suggestions, as last read.
    pub here: Vec<Suggestion>,
    /// What the network announced, after Look on the network.
    pub network: Vec<Suggestion>,
    /// The network is being asked.
    pub looking: bool,
    /// System services are listed too.
    pub all: bool,
    /// Hidden until the app restarts (Not now).
    pub not_now: HashSet<String>,
    /// A suggestion to open the Add service form with (Share, from the
    /// list or an offer); the Services page takes it.
    pub share: Option<Suggestion>,
    /// The dev servers already running when watching began, or offered
    /// since: only one that starts later is offered, once.
    seen: Option<HashSet<String>>,
}

/// What identifies a suggestion across reads: its port and program, or
/// its address on the network.
pub fn key(s: &Suggestion) -> String {
    match s.host {
        Some(ip) => format!("{}", std::net::SocketAddr::new(ip, s.port)),
        None => format!("{} {}", s.port, s.program.as_deref().unwrap_or("")),
    }
}

/// A dev server: a web service a dev tool runs, on a dev tool's port.
fn dev_server(s: &Suggestion) -> bool {
    s.host.is_none()
        && s.kind == ServiceKind::Web
        && !s.system
        && (s.program.as_deref().is_some_and(|p| DEV_PROGRAMS.contains(&p)) || DEV_PORTS.contains(&s.port))
}

impl Session {
    /// Whether a suggestion is hidden (Not now, or Don't ask again).
    pub fn suggestion_hidden(&self, s: &Suggestion) -> bool {
        let k = key(s);
        self.suggest.not_now.contains(&k) || self.settings.never_suggest.contains(&k)
    }

    /// Read this computer's suggestions again (the Services page, while
    /// shown, with its port watch).
    pub fn refresh_suggestions(&mut self, cx: &mut Context<Self>) {
        let all = self.suggest.all;
        self.on_client(cx, move |c| c.suggest_services(all), |s, here, _| s.suggest.here = here);
    }

    /// Show or hide system services.
    pub fn set_suggest_all(&mut self, all: bool, cx: &mut Context<Self>) {
        self.suggest.all = all;
        self.refresh_suggestions(cx);
    }

    /// Ask the network what its devices announce.
    pub fn look_on_network(&mut self, cx: &mut Context<Self>) {
        if self.suggest.looking {
            return;
        }
        self.suggest.looking = true;
        cx.notify();
        self.on_client(
            cx,
            |c| c.suggest_network_services(NETWORK_WAIT),
            |s, found, _| {
                s.suggest.network = found;
                s.suggest.looking = false;
            },
        );
    }

    /// Not now (until the app restarts) or Don't ask again (kept).
    pub fn dismiss_suggestion(&mut self, s: &Suggestion, forever: bool, cx: &mut Context<Self>) {
        let k = key(s);
        if forever {
            if !self.settings.never_suggest.contains(&k) {
                self.settings.never_suggest.push(k);
                if let Err(e) = self.settings.store() {
                    self.last_error = Some(format!("could not save settings: {e}"));
                }
            }
        } else {
            self.suggest.not_now.insert(k);
        }
        cx.notify();
    }

    /// Open the Add service form with a suggestion (on the Services page).
    pub fn share_suggestion(&mut self, s: Suggestion, cx: &mut Context<Self>) {
        self.suggest.share = Some(s);
        self.set_tab(super::Tab::Services, cx);
    }

    /// While the app runs, offer a dev server once when it starts: the
    /// first read only notes what already runs.
    pub(super) fn spawn_dev_watch(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(DEV_WATCH).await;
                let Ok(()) = this.update(cx, |s, cx| {
                    if s.main_window.is_none() {
                        return;
                    }
                    s.on_client(
                        cx,
                        |c| c.suggest_services(false),
                        |s, found, _| {
                            let dev: Vec<Suggestion> = found.into_iter().filter(dev_server).collect();
                            let first = s.suggest.seen.is_none();
                            let seen = s.suggest.seen.get_or_insert_with(HashSet::new);
                            let mut offers = Vec::new();
                            for d in dev {
                                if seen.insert(key(&d)) && !first {
                                    offers.push(d);
                                }
                            }
                            for d in offers {
                                if !s.suggestion_hidden(&d) {
                                    s.toasts.push(Toast::DevServer(d));
                                }
                            }
                        },
                    );
                }) else {
                    break;
                };
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sug(port: u16, program: Option<&str>, kind: ServiceKind) -> Suggestion {
        Suggestion {
            port,
            host: None,
            program: program.map(str::to_string),
            title: String::new(),
            name: String::new(),
            kind,
            warning: None,
            system: false,
            other_user: false,
        }
    }

    #[test]
    fn dev_servers_are_web_services_of_dev_tools() {
        assert!(dev_server(&sug(5173, Some("node"), ServiceKind::Web)));
        assert!(dev_server(&sug(4321, Some("python3"), ServiceKind::Web)), "a dev tool on any port");
        assert!(dev_server(&sug(8080, None, ServiceKind::Web)), "a dev port with no program seen");
        assert!(!dev_server(&sug(5432, Some("postgres"), ServiceKind::Tcp)), "a database is no dev server");
        let mut lan = sug(8080, None, ServiceKind::Web);
        lan.host = Some("192.168.1.5".parse().unwrap());
        assert!(!dev_server(&lan), "only this computer's");
    }

    #[test]
    fn keys_tell_programs_and_addresses_apart() {
        assert_ne!(key(&sug(3000, Some("node"), ServiceKind::Web)), key(&sug(3000, Some("ruby"), ServiceKind::Web)));
        let mut lan = sug(80, None, ServiceKind::Web);
        lan.host = Some("192.168.1.5".parse().unwrap());
        assert_eq!(key(&lan), "192.168.1.5:80");
    }
}
