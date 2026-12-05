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
    /// Save a shared name (new, or replacing one by that name); with
    /// `renamed`, the old name goes once the new one is saved. `done`
    /// gets the error text for the form, `None` on success, and is called
    /// whatever happens, so the form never stays "Saving...".
    pub fn save_shared(
        &mut self,
        service: SharedService,
        renamed: Option<String>,
        cx: &mut Context<Self>,
        done: impl FnOnce(Option<String>, &mut gpui_kit::gpui::App) + 'static,
    ) {
        let Some(client) = self.client.clone() else {
            done(Some("Connect first: shared names are saved by the running device".into()), cx);
            return;
        };
        let name = service.name.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    client.set_shared_service(service)?;
                    if let Some(old) = renamed {
                        client.remove_shared_service(&old)?;
                    }
                    Ok::<_, noscat_client::ClientError>(rows(&client))
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                match res {
                    Ok(rows) => {
                        s.shared = rows;
                        s.toasts.push(Toast::Done(format!("{name} is ready to open")));
                        done(None, cx);
                    }
                    Err(e) => done(Some(s.scrub_npubs(&e.to_string())), cx),
                }
                cx.notify();
            });
        })
        .detach();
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
                let res = c.remove_shared_service(&name).map(|_| ()).map_err(|e| e.to_string());
                (res, rows(c))
            },
            |s, (res, rows), _| {
                s.shared = rows;
                if let Err(e) = res {
                    s.last_error = Some(format!("Couldn't forget the shared name: {}", s.scrub_npubs(&e)));
                }
            },
        );
    }
}
