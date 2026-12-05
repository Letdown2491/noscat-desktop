//! Backup hosts (0.10.0): names served by the first of several members'
//! web services that answers, at `<name>.shared.localhost`. Kept on this
//! computer by the client; the Services page lists and edits them.

use gpui_kit::gpui::Context;
use noscat_client::{SharedHost, SharedService};

use super::{Session, Toast};

/// A shared name as the Services page shows it.
#[derive(Debug, Clone)]
pub struct SharedRow {
    pub service: SharedService,
    /// Its address while the proxy runs.
    pub url: Option<String>,
    /// The host it is with now, once one answered.
    pub serving: Option<SharedHost>,
}

/// Read every shared name with its address and host (on the client's
/// thread).
pub(super) fn rows(c: &noscat_client::Client) -> Vec<SharedRow> {
    c.shared_services()
        .into_iter()
        .map(|service| SharedRow { url: c.shared_url(&service.name), serving: c.shared_host(&service.name), service })
        .collect()
}

impl Session {
    /// Save a shared name (new, or replacing one by that name). `done`
    /// gets the error text for the form, `None` on success.
    pub fn save_shared(
        &mut self,
        service: SharedService,
        cx: &mut Context<Self>,
        done: impl FnOnce(Option<String>, &mut gpui_kit::gpui::App) + 'static,
    ) {
        let name = service.name.clone();
        self.on_client(
            cx,
            move |c| c.set_shared_service(service).map(|()| rows(c)),
            move |s, res, cx| match res {
                Ok(rows) => {
                    s.shared = rows;
                    s.toasts.push(Toast::Done(format!("{name} is ready to open")));
                    done(None, cx);
                }
                Err(e) => done(Some(s.scrub_npubs(&e.to_string())), cx),
            },
        );
    }

    /// Read the shared names again: which host serves each changes when
    /// a browser opens one (the Services page, while shown).
    pub fn refresh_shared(&mut self, cx: &mut Context<Self>) {
        self.on_client(cx, rows, |s, rows, _| s.shared = rows);
    }

    /// Forget a shared name.
    pub fn remove_shared(&mut self, name: String, cx: &mut Context<Self>) {
        self.on_client(
            cx,
            move |c| {
                let _ = c.remove_shared_service(&name);
                rows(c)
            },
            |s, rows, _| s.shared = rows,
        );
    }
}
