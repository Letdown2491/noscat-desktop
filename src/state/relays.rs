//! How this mesh's devices find each other (0.11.0): the mesh's own
//! devices are its relays, or it waits for that and uses the relays it
//! had. Plus what Settings needs to help make this computer reachable.

use gpui_kit::gpui::Context;
use noscat_client::{OwnAddress, RelayStatus};

use super::{DeviceEntry, Session, Toast};

#[derive(Default)]
pub struct RelayState {
    /// `None` until the running client said.
    pub status: Option<RelayStatus>,
    /// Where this computer is, once someone opened the setup steps.
    pub address: Option<OwnAddress>,
    /// Looking for the address (a few seconds).
    pub looking: bool,
}

/// "a", "a and b", "a, b and c".
fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// Settings' Relays row while the mesh has not switched: its value and what
/// it waits for. `name` turns an npub into a name.
pub fn relay_text(s: &RelayStatus, members: usize, name: impl Fn(&str) -> String) -> (String, String) {
    let value = match s.outside.len() {
        0 => "None".into(),
        1 => "1 relay".to_string(),
        n => format!("{n} relays"),
    };
    let waiting: Vec<String> = s.waiting_for.iter().map(|n| name(n)).collect();
    let what = if !waiting.is_empty() {
        format!(
            "Devices take over as relays once all of them run Noscat 0.11 or newer. Waiting for {}.",
            list(&waiting)
        )
    } else if members < 2 {
        "Devices take over as relays once this mesh has more than one.".into()
    } else if !s.reached {
        "Devices take over as relays once one that the internet can reach is confirmed.".into()
    } else {
        "The devices are taking over as relays.".into()
    };
    (value, what)
}

/// Settings' Fallback relay row, title and text: only after the switch, and
/// only while the mesh still lists relays from before. A mesh without has
/// nothing to say about relays.
pub fn fallback_text(s: &RelayStatus) -> Option<(&'static str, &'static str)> {
    if !s.built_in || s.outside.is_empty() {
        return None;
    }
    let one = s.outside.len() == 1;
    let title = if one { "Fallback relay" } else { "Fallback relays" };
    Some((
        title,
        match (s.last_resort, one) {
            (true, true) => "None of your devices answers right now, so this computer is asking it.",
            (true, false) => "None of your devices answers right now, so this computer is asking them.",
            (false, true) => "Your devices don't need it anymore. It's asked only if none of them answers.",
            (false, false) => {
                "Your devices don't need these anymore. They're asked only if none of your devices answers."
            }
        },
    ))
}

/// Under the "Reachable from the internet" switch: how this computer is
/// doing, or whether the mesh needs it. `me` is this computer's npub.
pub fn reach_text(on: bool, roster: &[DeviceEntry], me: Option<&str>, name: impl Fn(&str) -> String) -> String {
    let mine = |d: &&DeviceEntry| Some(d.npub.as_str()) == me;
    if on {
        return if roster.iter().find(mine).is_some_and(|d| d.reached) {
            "Confirmed: a device on another network got through to this computer.".into()
        } else {
            "Not confirmed yet. That takes another device on a different network, such as a phone on mobile data."
                .into()
        };
    }
    let others: Vec<&DeviceEntry> = roster.iter().filter(|d| !mine(d) && d.reached).collect();
    if others.is_empty() && roster.iter().any(|d| !mine(&d) && d.reachable) {
        return "Lets devices on other networks find each other through this computer. Your mesh has one set up for this, but it isn't confirmed yet.".into();
    }
    match others.as_slice() {
        [] => "Lets devices on other networks find each other through this computer. Your mesh has no such device yet."
            .into(),
        [one] => format!(
            "Lets devices on other networks find each other through this computer. Only {} does that now: with a second one, they stay connected while it is off.",
            name(&one.npub)
        ),
        _ => "Lets devices on other networks find each other through this computer. Your mesh has enough of these."
            .into(),
    }
}

/// The setup steps, with this computer's address when it is known.
pub fn setup_text(address: Option<&OwnAddress>) -> String {
    let keep = "Keep this computer running: devices elsewhere connect through it, using this connection's upload.";
    match address {
        Some(a) if a.direct => format!(
            "This computer is directly on the internet, so there is no router to set up. If it has a firewall, allow UDP port {}. {keep}",
            noscat_client::DEFAULT_LISTEN_PORT
        ),
        a => {
            let to = a.and_then(|a| a.local).map_or("this computer".to_string(), |l| format!("this computer, {l}"));
            format!("On your router, forward UDP port {} to {to}. {keep}", noscat_client::DEFAULT_LISTEN_PORT)
        }
    }
}

/// Settings' STUN row. After the switch the devices ask each other, so it
/// shows only while servers are set, to take them out.
pub fn stun_text(s: &RelayStatus, set: bool) -> Option<&'static str> {
    if !s.built_in {
        Some(
            "How the mesh's devices learn their public address, as ip:port, separated by commas. Shared with every member. Empty: public servers, or none in a private mesh.",
        )
    } else {
        set.then_some("No longer needed: your devices tell each other their public address. Clear the field and save to stop using these.")
    }
}

impl Session {
    pub fn refresh_relays(&mut self, cx: &mut Context<Self>) {
        self.on_client(cx, |c| c.relay_status(), |s, status, _| s.relays.status = Some(status));
    }

    /// Find this computer's addresses for the setup steps. It asks the
    /// network, so only when someone opens them.
    pub fn find_address(&mut self, cx: &mut Context<Self>) {
        if self.relays.looking || self.client.is_none() {
            return;
        }
        self.relays.looking = true;
        self.on_client(
            cx,
            |c| c.own_address(),
            |s, address, _| {
                s.relays.looking = false;
                s.relays.address = Some(address);
            },
        );
    }

    /// Forget the relays the mesh had before its devices took over.
    pub fn drop_last_resort(&mut self, cx: &mut Context<Self>) {
        self.on_client(
            cx,
            |c| c.set_mesh_relays(&[]),
            |s, done, cx| {
                match done {
                    Ok(()) => s.toasts.push(Toast::Done("The fallback relay is removed.".into())),
                    Err(e) => s.last_error = Some(format!("Couldn't remove the fallback relay: {e}")),
                }
                s.refresh_relays(cx);
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(npub: &str, reachable: bool, reached: bool) -> DeviceEntry {
        DeviceEntry {
            npub: npub.into(),
            name: None,
            last_seen_secs: None,
            synced_at_ms: 0,
            reachable,
            reached,
            connected: false,
            control: false,
            screen: false,
            screen_control: false,
            state: Default::default(),
        }
    }

    #[test]
    fn the_relays_row_names_who_the_mesh_waits_for() {
        let name = |n: &str| n.to_uppercase();
        let mut s = RelayStatus {
            outside: vec!["wss://r".into()],
            waiting_for: vec!["a".into(), "b".into(), "c".into()],
            ..Default::default()
        };
        let (value, what) = relay_text(&s, 4, name);
        assert_eq!(value, "1 relay");
        assert!(what.ends_with("Waiting for A, B and C."), "{what}");
        s.waiting_for.clear();
        assert!(relay_text(&s, 4, name).1.contains("the internet can reach"));
    }

    #[test]
    fn after_the_switch_only_what_is_left_over_shows() {
        let mut s = RelayStatus { outside: vec!["wss://r".into()], ..Default::default() };
        assert_eq!(fallback_text(&s), None);
        assert!(stun_text(&s, false).is_some());
        s.built_in = true;
        assert_eq!(fallback_text(&s).unwrap().0, "Fallback relay");
        assert!(fallback_text(&s).unwrap().1.starts_with("Your devices don't need it"));
        s.outside.push("wss://q".into());
        assert_eq!(fallback_text(&s).unwrap().0, "Fallback relays");
        s.last_resort = true;
        assert!(fallback_text(&s).unwrap().1.ends_with("asking them."));
        assert!(stun_text(&s, true).is_some());
        s.outside.clear();
        assert_eq!(fallback_text(&s), None);
        assert_eq!(stun_text(&s, false), None);
    }

    #[test]
    fn reachable_is_confirmed_only_by_another_device() {
        let name = |n: &str| n.to_string();
        let mut all = vec![device("me", true, false), device("server", true, true)];
        assert!(reach_text(true, &all, Some("me"), name).starts_with("Not confirmed"));
        all[0].reached = true;
        assert!(reach_text(true, &all, Some("me"), name).starts_with("Confirmed"));
        assert!(reach_text(false, &all, Some("me"), name).contains("Only server"));
        all[1].reached = false;
        assert!(reach_text(false, &all, Some("me"), name).contains("isn't confirmed yet"));
        all.remove(1);
        assert!(reach_text(false, &all, Some("me"), name).contains("no such device yet"));
    }

    #[test]
    fn the_steps_name_this_computers_address() {
        assert!(setup_text(None).contains("to this computer."));
        let home = OwnAddress { public: None, direct: false, local: Some("192.168.1.5".parse().unwrap()) };
        assert!(setup_text(Some(&home)).contains("41641 to this computer, 192.168.1.5."));
        assert!(setup_text(Some(&OwnAddress { direct: true, ..home })).contains("no router"));
    }
}
