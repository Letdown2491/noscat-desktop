//! The `Session` entity: the desktop counterpart of the Android app's
//! `ClientHolder`. Owns the running `noscat_client::Client`, the event pump
//! into GPUI, and everything the tabs read: roster cache, chat history,
//! unread counts, transfer state, forwards.
//!
//! Threading rules (see AGENTS.md): events arrive on a pump thread and are
//! funneled into `Session::handle_event` on the main thread; blocking client
//! calls run on the background executor and come back as state updates.

pub mod control;
pub mod relays;
pub mod shared;
mod store;
pub mod suggest;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;

use gpui_kit::gpui::{Context, WeakEntity};
use noscat_client::{Client, ClientConfig, Event, IdentitySource};

use crate::app::Tab;
use crate::mesh::MeshMember;
use crate::paths::{self, Settings, ThemePref};

/// Apply an appearance preference. System re-reads the desktop's light or
/// dark mode; the other two pin the mode. Persisted separately in settings.
pub fn apply_theme(pref: ThemePref, window: Option<&mut gpui_kit::gpui::Window>, cx: &mut gpui_kit::gpui::App) {
    use gpui_kit::component::{Theme, ThemeMode};
    match pref {
        ThemePref::System => Theme::sync_system_appearance(window, cx),
        ThemePref::Light => Theme::change(ThemeMode::Light, window, cx),
        ThemePref::Dark => Theme::change(ThemeMode::Dark, window, cx),
    }
    // Toasts sit bottom right (bottom center was centered on the whole
    // window, sidebar included, so it sat off the page's middle), high
    // enough to clear the error strip and the chat input row. Set with
    // every theme change so a theme switch cannot reset it.
    // One accent across the app: primary buttons, the send button,
    // switches and focus rings use the same blue as sent bubbles and
    // badges (the stock dark theme's primary is near white).
    // Through `Theme::update`: components read a token layer that only
    // follows the color fields when edited this way (a direct write left
    // buttons white). Buttons carry their own primary colors too.
    Theme::update(cx, |theme| {
        use crate::palette::{blue, blue_active, blue_hover, on_color};
        theme.primary = blue();
        theme.primary_hover = blue_hover();
        theme.primary_active = blue_active();
        theme.primary_foreground = on_color();
        theme.button_primary = blue();
        theme.button_primary_hover = blue_hover();
        theme.button_primary_active = blue_active();
        theme.button_primary_foreground = on_color();
        theme.ring = blue();
        // `switch` is the off track; on already uses `primary`.
        let toasts = &mut theme.notification;
        toasts.placement = gpui_kit::gpui::Anchor::BottomRight;
        toasts.margins.bottom = gpui_kit::gpui::px(72.);
        toasts.margins.right = gpui_kit::gpui::px(16.);
    });
}

/// One device in the roster: mesh membership enriched with advert name and
/// presence, aged forward across flaky relay fetches.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DeviceEntry {
    pub npub: String,
    pub name: Option<String>,
    /// Seconds since the advert was last seen, from the freshest sync.
    pub last_seen_secs: Option<u64>,
    /// Monotonic timestamp (millis) of the last sync that saw this device,
    /// used to age presence forward between syncs.
    pub synced_at_ms: u64,
    /// Reachable from the internet, per its latest advert.
    #[serde(default)]
    pub reachable: bool,
    /// A member on another network got through to it. Live state only.
    #[serde(skip)]
    pub reached: bool,
    /// Data can reach it now (a direct link or a live connection). Live
    /// state only: never saved, false until the running device says so.
    #[serde(skip)]
    pub connected: bool,
    /// It offers this computer a terminal, per its latest advert.
    #[serde(default)]
    pub control: bool,
    /// It shows this computer its screen, and takes control too, likewise.
    #[serde(default)]
    pub screen: bool,
    #[serde(default)]
    pub screen_control: bool,
    /// Still joining or never joined (from the mesh, not presence).
    #[serde(default, with = "member_state")]
    pub state: crate::mesh::MemberState,
}

/// `MemberState` in `members.json` (the client's type has no serde).
pub(crate) mod member_state {
    use crate::mesh::MemberState;
    pub fn serialize<S: serde::Serializer>(s: &MemberState, ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(match s {
            MemberState::Active => "active",
            MemberState::Pending => "pending",
            MemberState::NeverJoined => "never_joined",
        })
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(de: D) -> Result<MemberState, D::Error> {
        let s: String = serde::Deserialize::deserialize(de)?;
        Ok(match s.as_str() {
            "pending" => MemberState::Pending,
            "never_joined" => MemberState::NeverJoined,
            _ => MemberState::Active,
        })
    }
}

/// What a device's dot says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// Connected: data reaches it now.
    Connected,
    /// Its advert is fresh but nothing connects: on another network with
    /// no meeting point, or a firewall in the way.
    Unreachable,
    /// No recent advert.
    Offline,
    /// Online, and this device only just started: the first connection
    /// attempts are still running, so amber would be a false alarm.
    Connecting,
}

impl Presence {
    /// The dot color: green, amber, grey.
    pub fn color(self) -> gpui_kit::gpui::Hsla {
        match self {
            Presence::Connected => crate::palette::success(),
            Presence::Unreachable => crate::palette::amber(),
            Presence::Offline | Presence::Connecting => crate::palette::offline(),
        }
    }
}

impl DeviceEntry {
    pub fn display_name(&self) -> String {
        match &self.name {
            Some(n) => n.clone(),
            // Never a piece of the npub (AGENTS.md rule 2).
            None => "Unnamed device".to_string(),
        }
    }

    /// Online = an advert arrived within the presence window (ten
    /// minutes; members advertise every two). Absent = not seen yet.
    pub fn online(&self) -> bool {
        self.age_secs().is_some_and(|age| age < PRESENCE_TTL_SECS)
    }

    /// Seconds since the last advert, now: the age the last sync reported
    /// plus the time since that sync (presence ages forward between syncs,
    /// and across restarts through the cached roster).
    pub fn age_secs(&self) -> Option<u64> {
        let since_sync = now_ms().saturating_sub(self.synced_at_ms) / 1000;
        self.last_seen_secs.map(|secs| secs.saturating_add(since_sync))
    }

    /// Connected beats everything; a fresh advert without a connection is
    /// "online but unreachable".
    pub fn presence(&self) -> Presence {
        if self.connected {
            Presence::Connected
        } else if self.online() {
            Presence::Unreachable
        } else {
            Presence::Offline
        }
    }

    /// Human presence line for the device row: "connected", "online, can't
    /// connect", otherwise how long ago it was seen.
    pub fn presence_text(&self) -> String {
        match self.state {
            crate::mesh::MemberState::Pending if !self.connected => return "joining (invitation sent)".to_string(),
            crate::mesh::MemberState::NeverJoined => {
                return "never joined: join again from that device".to_string();
            }
            _ => {}
        }
        match self.presence() {
            Presence::Connected => return "connected".to_string(),
            Presence::Unreachable => return "online, can't connect".to_string(),
            Presence::Offline | Presence::Connecting => {}
        }
        // Offline means the advert is at least ten minutes old.
        match self.age_secs() {
            None => "never seen".to_string(),
            Some(age) if age < 60 * 60 => format!("last seen {}m ago", age / 60),
            Some(age) if age < 60 * 60 * 24 => format!("last seen {}h ago", age / (60 * 60)),
            Some(age) => format!("last seen {}d ago", age / (60 * 60 * 24)),
        }
    }
}

/// One chat bubble. Outbound messages are optimistic: `state` moves from
/// sending to sent when no failure arrives, and to failed on `ChatFailed`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ChatMessage {
    pub outbound: bool,
    pub text: String,
    pub state: MessageState,
    pub at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MessageState {
    Sending,
    Sent,
    /// The member acknowledged it (`Event::ChatDelivered`): the message is
    /// in their hands.
    Delivered,
    Failed,
}

/// A file transfer, inbound or outbound, live or finished. Persisted in
/// `transfers.json`: the Sent list, and the sender of each received file.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Transfer {
    /// The client's transfer id. Ids restart with every client, so events
    /// only ever match a `live` entry.
    pub id: u64,
    /// Started by the running client (not loaded from history).
    #[serde(skip)]
    pub live: bool,
    pub peer: String,
    /// The file name as sent.
    pub name: String,
    /// Source file of a send; the final file of a finished receive.
    pub path: Option<PathBuf>,
    pub outbound: bool,
    pub sent: u64,
    pub total: u64,
    pub state: TransferState,
    /// When it started (ms since the epoch).
    pub at_ms: u64,
    /// When it finished, failed or stopped (ms since the epoch): a send
    /// shows "Sent" on its device's row for a moment after this.
    #[serde(default)]
    pub ended_at_ms: Option<u64>,
}

/// How long a finished send stays on its device's row.
pub const SENT_SHOWN_MS: u64 = 4000;

/// Text from the client (errors, mostly) as the UI may show it (AGENTS.md
/// rule 2): an npub anywhere becomes the device's name (`name_of`, else
/// "another device"), 64 hex digits (a key) become "a key", and a socket
/// address (`127.0.0.1:7080`, `[::1]:7080`) becomes "port 7080".
pub fn user_text(text: &str, name_of: impl Fn(&str) -> Option<String>) -> String {
    const BECH32: &str = "qpzry9x8gf2tvdw0s3jn54khce6mua7l";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let boundary = !out.ends_with(|p: char| p.is_ascii_alphanumeric() || p == '.');
        if let Some(tail) = rest.strip_prefix("npub1") {
            let n = tail.chars().take_while(|c| BECH32.contains(*c)).count();
            if n >= 20 {
                let npub = &rest[..5 + n];
                out.push_str(&name_of(npub).unwrap_or_else(|| "another device".into()));
                rest = &rest[5 + n..];
                continue;
            }
        }
        if boundary {
            let hex = rest.chars().take_while(char::is_ascii_hexdigit).count();
            if hex >= 64 {
                out.push_str("a key");
                rest = &rest[hex..];
                continue;
            }
            if let Some((len, port)) = socket_addr_at(rest) {
                out.push_str(&format!("port {port}"));
                rest = &rest[len..];
                continue;
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// A socket address at the start of `s`: its length and port.
fn socket_addr_at(s: &str) -> Option<(usize, u16)> {
    let (host_len, ok) = if let Some(v6) = s.strip_prefix('[') {
        let end = v6.find(']')?;
        (end + 2, v6[..end].parse::<std::net::Ipv6Addr>().is_ok())
    } else {
        let end = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
        (end, s[..end].parse::<std::net::Ipv4Addr>().is_ok())
    };
    if !ok {
        return None;
    }
    let digits = s[host_len..].strip_prefix(':')?;
    let n = digits.chars().take_while(char::is_ascii_digit).count();
    let port = digits[..n].parse::<u16>().ok()?;
    Some((host_len + 1 + n, port))
}

/// The short form of an npub that join screens and approve prompts show
/// to compare: "npub1abcdefg...uvwxyz" (rule 2's one exception, see
/// AGENTS.md).
pub fn short_id(npub: &str) -> String {
    if npub.len() > 20 { format!("{}...{}", &npub[..12], &npub[npub.len() - 6..]) } else { npub.to_string() }
}

/// A device asking to join the mesh.
#[derive(Debug, Clone)]
pub struct JoinRequest {
    pub npub: String,
    /// The name it gave, if any; anyone can claim any name, so the Devices
    /// page shows the code next to it to compare with the joining screen.
    pub name: Option<String>,
    /// The code the joining device shows.
    pub code: String,
    /// Approve was clicked and the invite is going out.
    pub approving: bool,
    /// When it last asked: requests expire like the client's own window.
    pub asked: std::time::Instant,
}

/// Join requests are shown this long after the device last asked (the
/// client keeps them 15 minutes too).
const JOIN_REQUEST_TTL: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// At most this many are shown: anyone who knows this device's ID can ask.
const JOIN_REQUESTS_MAX: usize = 16;
/// One notification for new join requests at most this often.
const JOIN_NOTIFY_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// Sent entries kept in the history.
pub const SENT_KEEP: usize = 100;
/// Received entries kept (only to name the sender of inbox files).
const RECEIVED_KEEP: usize = 500;

/// Messages kept per conversation in `chats.json`.
const CHAT_KEEP: usize = 500;

fn load_chats() -> Result<BTreeMap<String, Vec<ChatMessage>>, store::Locked> {
    let mut c: BTreeMap<String, Vec<ChatMessage>> = store::load(&paths::chats_file())?;
    // A send that never resolved before the app stopped did not go out.
    for m in c.values_mut().flatten() {
        if m.state == MessageState::Sending {
            m.state = MessageState::Failed;
        }
    }
    Ok(c)
}

/// Show a desktop notification. Off the UI thread: it talks to the
/// notification daemon over D-Bus, and a missing daemon must not stall.
fn notify(title: String, body: String) {
    std::thread::spawn(move || {
        let mut n = notify_rust::Notification::new();
        n.appname(crate::APP_NAME).summary(&title).body(&body);
        // Freedesktop only (notify-rust has no hints on macOS or Windows):
        // ties the notification to the launcher entry's name and icon.
        #[cfg(all(unix, not(target_os = "macos")))]
        n.hint(notify_rust::Hint::DesktopEntry(crate::APP_ID.into()));
        let _ = n.show();
    });
}

fn load_transfers() -> Result<Vec<Transfer>, store::Locked> {
    let mut v: Vec<Transfer> = store::load(&paths::transfers_file())?;
    // Whatever was running when the app last stopped did not finish.
    for t in &mut v {
        if t.state == TransferState::Active {
            t.state = TransferState::Failed;
        }
    }
    Ok(v)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TransferState {
    Active,
    Done,
    /// The receive ended without a verified whole file (client 0.4.1's
    /// `Event::TransferPartial`): the kept `.noscat-part` is a resume
    /// seed, not a usable file. Never shown as done.
    Partial,
    Failed,
    /// Cancelled by this side (`cancel_transfer`): the receiver keeps its
    /// resumable partial, and a later send of the same file resumes.
    Cancelled,
}

/// A live port forward: `localhost:port` is the peer's service. `id` is the
/// client's handle for `cancel_forward`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Forward {
    pub id: u64,
    pub peer: String,
    pub local_port: u16,
    /// The member's service it reaches, by name; `None` for its default
    /// service.
    #[serde(default)]
    pub service: Option<String>,
    /// The member's port it reaches (0: its default service), so Undo
    /// after Stop can start it again.
    #[serde(default)]
    pub remote_port: u16,
}

/// How the connection is running. `up` node mode covers chat, inbound
/// files, presence and this computer's services (0.8.0 serves them
/// whenever the device runs: there is no separate expose mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    Stopped,
    Node,
}

/// How long after starting an online member without a connection reads
/// "connecting": the client dials every 30 s, so one full round.
const CONNECT_GRACE: std::time::Duration = std::time::Duration::from_secs(45);

/// A member counts as online while its latest advert is this fresh
/// (noscat-core's presence window).
const PRESENCE_TTL_SECS: u64 = 600;

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// The session entity. One instance lives for the whole app run; views hold
/// `Entity<Session>` and re-render on notifications.
pub struct Session {
    client: Option<Client>,
    pub mode: RunMode,
    /// The active tab; lives here so device rows and conversations can
    /// switch tabs (the Android app navigates between fragments the same
    /// way: a device row opens its chat).
    pub tab: Tab,
    /// The conversation currently open in the Chat tab, if any.
    pub active_chat: Option<String>,
    pub my_npub: Option<String>,
    /// What the pairing QR encodes: `noscat:<npub>`, plus the mesh's relays
    /// when it is private (from the running client; `None` before it runs).
    pub pairing_uri: Option<String>,
    /// The UDP port the node actually bound (ephemeral, from the
    /// Listening event); shown in diagnostics and cleared on stop.
    pub listen_port: Option<u16>,
    pub settings: Settings,
    pub roster: Vec<DeviceEntry>,
    /// Conversations keyed by peer npub, oldest message first.
    pub conversations: BTreeMap<String, Vec<ChatMessage>>,
    /// Unread counts keyed by peer npub.
    pub unread: BTreeMap<String, usize>,
    pub transfers: Vec<Transfer>,
    pub forwards: Vec<Forward>,
    /// Devices asking to join (they scanned or copied this device's ID),
    /// waiting for Approve or Decline on the Devices page.
    pub join_requests: Vec<JoinRequest>,
    /// The window has focus; messages for the open conversation then need
    /// no notification. Kept by the app shell.
    pub window_active: bool,
    /// Last error text to surface in the connection chip and diagnostics.
    pub last_error: Option<String>,
    /// This computer's saved services (0.8.0).
    pub services: Vec<noscat_client::Service>,
    /// Every member's services with the URL that opens each here, members
    /// in roster order (this computer's own included).
    pub mesh_services: Vec<noscat_client::MeshService>,
    /// Names served by backup hosts (0.10.0).
    pub shared: Vec<shared::SharedRow>,
    /// The port the client's services proxy listens on (`None` while it
    /// is not running): this computer's own services' addresses.
    pub proxy_port: Option<u16>,
    /// Ports of this computer's services that something listens on (a
    /// loopback connect answered), checked every few seconds: a service
    /// with nothing behind it shows as not running.
    pub live_ports: std::collections::HashSet<u16>,
    /// The action that fixes `last_error`, with the error text it belongs
    /// to: the shell offers it only while that error is the one showing.
    pub error_action: Option<(ErrorAction, String)>,
    /// Short confirmations for actions that otherwise happen silently
    /// (a file sent, the clipboard shared, a device invited). The shell
    /// drains them into window notifications.
    pub toasts: Vec<Toast>,
    /// Settings should focus the device name field (the You row's Rename).
    pub focus_name: bool,
    /// A forget (leave, then wipe the device) is running.
    pub forgetting: bool,
    /// The last try to forget could not leave: Settings also offers to go
    /// ahead without telling the other members.
    pub forget_failed: bool,
    /// A start is running in the background; blocks
    /// duplicate starts.
    pub starting: bool,
    /// A running device is being restarted (reachable toggled): the shell
    /// keeps showing the tabs meanwhile
    /// instead of flashing the connect screen.
    pub restarting: bool,
    /// When the running client started: online members without a
    /// connection read "connecting" rather than amber for a short while.
    pub connected_at: Option<std::time::Instant>,
    /// Terminals, access rules and the asks waiting on the user (0.6).
    pub control: control::ControlState,
    /// The mesh's relays, and this computer's address (0.11.0).
    pub relays: relays::RelayState,
    /// Suggested services (0.10.0).
    pub suggest: suggest::SuggestState,
    /// The main window (terminal windows are separate), so an access
    /// request can bring it forward.
    pub main_window: Option<gpui_kit::gpui::AnyWindowHandle>,
    /// This device is in a mesh: the tabs show instead of the join
    /// screen. From the member cache at start, then from the running
    /// client (a lost or unreadable cache does not make it look unjoined).
    pub in_mesh: bool,
    /// Counts client runs: whatever an older client sends (events, results
    /// of calls made on it) is dropped once this moved on, since the new
    /// client reuses its transfer, forward and session ids.
    generation: u64,
    /// Files with changes the saver has not written yet.
    unsaved: Unsaved,
    /// Files sealed with a key this run lacks (the keyring locked): never
    /// written over, so their contents survive until it opens again.
    locked: Unsaved,
    /// Writes the files in order, from the saver and on quit.
    writer: std::sync::Arc<store::Writer>,
    /// Batches taken so far, and Forgets done (see [`store::Batch`]).
    save_seq: u64,
    save_epoch: u64,
    /// When the last join request notification went out.
    join_notified: Option<std::time::Instant>,
}

/// Which of the app's files changed since the saver last ran.
#[derive(Default, Clone, Copy)]
struct Unsaved {
    chats: bool,
    transfers: bool,
    roster: bool,
}

impl Session {
    /// A session from what was saved, with nothing running: no client,
    /// timers or saver (those are [`Session::new`]'s).
    fn from_saved(
        settings: Settings,
        my_npub: Option<String>,
        last_error: Option<String>,
        roster: Vec<DeviceEntry>,
        conversations: BTreeMap<String, Vec<ChatMessage>>,
        transfers: Vec<Transfer>,
        locked: Unsaved,
    ) -> Self {
        Self {
            client: None,
            mode: RunMode::Stopped,
            tab: Tab::Devices,
            active_chat: None,
            my_npub,
            pairing_uri: None,
            listen_port: None,
            settings,
            roster,
            conversations,
            unread: BTreeMap::new(),
            transfers,
            forwards: Vec::new(),
            join_requests: Vec::new(),
            window_active: true,
            last_error,
            services: Vec::new(),
            mesh_services: Vec::new(),
            shared: Vec::new(),
            proxy_port: None,
            live_ports: Default::default(),
            error_action: None,
            toasts: Vec::new(),
            focus_name: false,
            forgetting: false,
            forget_failed: false,
            starting: false,
            restarting: false,
            connected_at: None,
            control: control::ControlState::default(),
            suggest: suggest::SuggestState::default(),
            relays: relays::RelayState::default(),
            main_window: None,
            in_mesh: false,
            generation: 0,
            unsaved: Unsaved::default(),
            locked,
            writer: std::sync::Arc::default(),
            save_seq: 0,
            save_epoch: 0,
            join_notified: None,
        }
    }

    pub fn new(cx: &mut Context<Self>) -> Self {
        let settings = Settings::load();
        let mut locked = Unsaved::default();
        let roster: Vec<DeviceEntry> = store::load(&paths::roster_file()).unwrap_or_else(|_| {
            locked.roster = true;
            Vec::new()
        });
        let conversations = load_chats().unwrap_or_else(|_| {
            locked.chats = true;
            BTreeMap::new()
        });
        let transfers = load_transfers().unwrap_or_else(|_| {
            locked.transfers = true;
            Vec::new()
        });
        // The mesh state is there once the device joined (or got ready to):
        // a start then does no harm, and the cache may be lost.
        let has_state = paths::mesh_dir().join("mesh-state.json").exists();
        // The one identity: the mesh dir's identity.nsec. The join screen
        // shows its npub, the key package publishes under it, and the
        // client runs on it, so an invite for the shown npub always
        // reaches the running device.
        let (my_npub, mut last_error) = match crate::mesh::device_npub(&paths::mesh_dir()) {
            Ok(npub) => (Some(npub), None),
            Err(e) => (None, Some(format!("identity: {e}"))),
        };
        if last_error.is_none() && (locked.chats || locked.transfers || locked.roster) {
            last_error = Some(
                "Saved chats and history are encrypted and the keyring could not open them. They are kept as they are; unlock the keyring and restart Noscat to see them."
                    .into(),
            );
        }
        let mut session = Self::from_saved(settings, my_npub, last_error, roster, conversations, transfers, locked);
        // Until the client says (sync_roster): the cached roster, or a
        // locked one (sealed, so there was a mesh to cache). A lost cache
        // is corrected once the auto-connect below has the device running.
        session.in_mesh = !session.roster.is_empty() || session.locked.roster;
        session.sync_roster(cx);
        session.spawn_sync_timer(cx);
        session.spawn_port_watch(cx);
        session.spawn_dev_watch(cx);
        session.spawn_presence_timer(cx);
        session.spawn_saver(cx);
        // Whatever the saver has not written yet goes out on quit.
        cx.on_app_quit(|s, _| {
            // Waits for a write under way; an older batch still to come
            // is dropped by the writer.
            let batch = s.take_unsaved();
            s.writer.write(batch);
            async {}
        })
        .detach();
        // Auto-connect, like the Android foreground service coming up on
        // boot: a device in a mesh goes straight to node mode.
        if (session.in_mesh || has_state) && session.my_npub.is_some() {
            session.start_node(cx);
        }
        session
    }

    /// Write changed files every second, off the UI thread: a chat or a
    /// transfer changes them many times a second, and each save serializes
    /// the whole file.
    fn spawn_saver(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                let Ok((batch, writer)) = this.update(cx, |s, _| (s.take_unsaved(), s.writer.clone())) else { break };
                if !batch.jobs.is_empty() {
                    cx.background_executor().spawn(async move { writer.write(batch) }).await;
                }
            }
        })
        .detach();
    }

    /// The changed files' contents, clearing the marks.
    fn take_unsaved(&mut self) -> store::Batch {
        let mut u = std::mem::take(&mut self.unsaved);
        u.chats &= !self.locked.chats;
        u.transfers &= !self.locked.transfers;
        u.roster &= !self.locked.roster;
        let mut jobs = Vec::new();
        if u.chats {
            let trimmed: BTreeMap<&String, &Vec<ChatMessage>> =
                self.conversations.iter().filter(|(_, v)| !v.is_empty()).collect();
            if let Ok(json) = serde_json::to_vec(&trimmed) {
                jobs.push((paths::chats_file(), json));
            }
        }
        if u.transfers
            && let Ok(json) = serde_json::to_vec(&self.transfers)
        {
            jobs.push((paths::transfers_file(), json));
        }
        if u.roster
            && let Ok(json) = serde_json::to_vec(&self.roster)
        {
            jobs.push((paths::roster_file(), json));
        }
        self.save_seq += 1;
        store::Batch { epoch: self.save_epoch, seq: self.save_seq, jobs }
    }

    /// Refresh the roster every two minutes for the life of the app, like
    /// the Android ClientHolder's sync timer.
    fn spawn_sync_timer(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(120)).await;
                let _ = this.update(cx, |s, cx| s.sync_roster(cx));
            }
        })
        .detach();
    }

    /// Which of this computer's services answer on loopback, only while
    /// the Services tab is on screen (each look is a connect to every
    /// service, which a server like sshd logs): at once when the tab
    /// opens, then every 5 seconds, slowing to every 30 while nothing
    /// changes.
    fn spawn_port_watch(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut wait = PORT_WATCH_FAST;
            let mut next = std::time::Instant::now();
            let mut was_shown = false;
            loop {
                let Ok((shown, ports)) = this.update(cx, |s, _| {
                    // On screen, focused or not (a terminal beside it may be
                    // starting the server being watched).
                    // Ports on this computer: a LAN service's is on its device.
                    let ports = s.services.iter().filter(|s| s.host.is_none()).map(|s| s.port).collect::<Vec<u16>>();
                    (s.tab == Tab::Services && s.main_window.is_some(), ports)
                }) else {
                    break;
                };
                if shown && !was_shown {
                    wait = PORT_WATCH_FAST;
                    next = std::time::Instant::now();
                }
                was_shown = shown;
                if shown && std::time::Instant::now() >= next {
                    if !ports.is_empty() {
                        let live = cx.background_executor().spawn(async move { listening(&ports) }).await;
                        let _ = this.update(cx, |s, cx| {
                            if s.live_ports == live {
                                wait = (wait * 2).min(PORT_WATCH_SLOW);
                            } else {
                                wait = PORT_WATCH_FAST;
                                s.live_ports = live;
                                cx.notify();
                            }
                        });
                    }
                    // Suggested services follow on the same beat.
                    let _ = this.update(cx, |s, cx| {
                        s.refresh_suggestions(cx);
                        s.refresh_shared(cx);
                    });
                    next = std::time::Instant::now() + wait;
                }
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
            }
        })
        .detach();
    }

    /// Presence ticks every 30 seconds, for the life of the app: the dot
    /// follows the advert watcher's live feed (members that stop
    /// advertising fall out of "online" when their advert's hour is up).
    /// A tick with no client does nothing. Old join requests go too.
    fn spawn_presence_timer(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(30)).await;
                let Ok(()) = this.update(cx, |s, cx| {
                    let before = s.join_requests.len();
                    s.join_requests.retain(|r| r.approving || r.asked.elapsed() < JOIN_REQUEST_TTL);
                    // Toasts queue while no window drains them.
                    trim_front(&mut s.toasts, TOASTS_QUEUED);
                    if s.join_requests.len() != before {
                        cx.notify();
                    }
                    s.refresh_presence(cx);
                    // Activity's "Open now" changes as members come and
                    // go; kept current while it shows.
                    if s.tab == Tab::Access
                        && s.control.page == crate::state::control::AccessPage::Activity
                        && s.main_window.is_some()
                    {
                        s.refresh_activity(cx);
                    }
                }) else {
                    break;
                };
            }
        })
        .detach();
    }

    /// Start node mode: adverts sent, member streams accepted, inbound files
    /// land in the inbox, chat and presence work. This is the `noscat up`
    /// shape and what the app runs in by default once connected.
    pub fn start_node(&mut self, cx: &mut Context<Self>) {
        if self.mode == RunMode::Node || self.starting {
            return;
        }
        self.schedule_start(cx);
    }

    /// This computer just started a mesh called `name`: bring it up on the
    /// Devices page, which offers to invite the next device.
    pub fn mesh_created(&mut self, name: String, cx: &mut Context<Self>) {
        // Should the start fail, the screen offers Connect, not a second mesh.
        self.in_mesh = true;
        self.settings.mesh_name = Some(name);
        let _ = self.settings.store();
        self.set_tab(Tab::Devices, cx);
        self.start_node(cx);
    }

    /// Kick off a start on the background executor: `Client::start` and the
    /// up/expose calls block for seconds on relay fetches, and the main
    /// thread never blocks (AGENTS.md). The result lands as a state update.
    fn schedule_start(&mut self, cx: &mut Context<Self>) {
        self.starting = true;
        // A disconnect while this start runs wins: its client is dropped.
        let generation = self.generation;
        cx.notify();
        let config = ClientConfig {
            // Same identity the mesh helpers use: one device, one npub.
            identity: IdentitySource::File(paths::mesh_dir().join("identity.nsec")),
            mesh_dir: Some(paths::mesh_dir()),
            device_name: Some(self.settings.device_name.clone()),
            // Port 0 = the OS picks a free UDP port (the real bound port
            // comes back in the Listening event). Several noscat nodes can
            // share a machine (a CLI node beside the desktop app, and
            // later one per app), and peers dial whatever the advert
            // carries, so a fixed port buys nothing. A reachable device
            // needs the fixed port the router forwards: 41641.
            listen: Some(
                if self.settings.reachable { "0.0.0.0:41641" } else { "0.0.0.0:0" }
                    .parse()
                    .expect("static listen addr"),
            ),
            // Reachable: the public address is learned by STUN.
            reachable: self.settings.reachable.then_some(None),
            ..Default::default()
        };
        cx.spawn(async move |this, cx| {
            let started = cx
                .background_executor()
                .spawn(async move {
                    let outcome: anyhow::Result<(Client, String, Receiver<Event>, RunMode)> = async {
                        let mut client = Client::start(config)?;
                        let events: Receiver<Event> = client.events().expect("fresh client has events");
                        let npub = client.npub().to_string();
                        // `up` also starts the services proxy: members'
                        // web services open in the browser here.
                        client.up(paths::inbox_dir(), None)?;
                        Ok((client, npub, events, RunMode::Node))
                    }
                    .await;
                    outcome
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.generation != generation {
                    // Superseded (a disconnect, or a newer start that owns
                    // the flags now): only the client goes.
                    if let Ok((client, ..)) = started {
                        cx.background_executor().spawn(async move { drop(client) }).detach();
                    }
                    cx.notify();
                    return;
                }
                s.starting = false;
                s.restarting = false;
                match started {
                    Ok((client, npub, events, mode)) => {
                        s.client = Some(client);
                        s.my_npub = Some(npub);
                        s.mode = mode;
                        s.pump_events(events, cx);
                        s.after_start(cx);
                        s.refresh_services(cx);
                        s.connected_at = Some(std::time::Instant::now());
                        // Re-render when the grace ends, so a member still
                        // unreachable then turns amber.
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(CONNECT_GRACE + std::time::Duration::from_secs(1)).await;
                            let _ = this.update(cx, |_, cx| cx.notify());
                        })
                        .detach();
                    }
                    Err(e) => {
                        let text = e.to_string();
                        // The common cause on desktop: a leftover `noscat
                        // up` (CLI node) holding UDP 41641. Name the fix,
                        // not the errno.
                        if text.contains("already in use") {
                            s.last_error = Some(
                                "Another Noscat device is already running on this \
                                 machine and holds the network port. Quit it \
                                 (look for a terminal running `noscat up`), \
                                 then connect again."
                                    .into(),
                            );
                        } else {
                            s.last_error = Some(text);
                        }
                        // Sealed device files without their key: the fix
                        // is in Settings (which says why). Anything else:
                        // try again.
                        let action = match crate::keystore::status() {
                            crate::keystore::Storage::Locked(_) => ErrorAction::OpenSettings,
                            _ => ErrorAction::Connect,
                        };
                        s.error_action = s.last_error.clone().map(|e| (action, e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Switch tabs.
    pub fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        if tab == Tab::Access {
            self.refresh_access(cx);
        }
        // Back on a conversation that stayed open: it is read now.
        if tab == Tab::Chat
            && let Some(peer) = &self.active_chat
        {
            self.unread.remove(peer);
        }
        cx.notify();
    }

    /// Turn "reachable from the internet" on or off. Saved, and a running
    /// device restarts in the same mode to bind the new port.
    pub fn set_reachable(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.settings.reachable == on || self.starting {
            return;
        }
        self.settings.reachable = on;
        if let Err(e) = self.settings.store() {
            self.last_error = Some(format!("could not save settings: {e}"));
        }
        if self.mode == RunMode::Stopped {
            cx.notify();
            return;
        }
        self.restart(cx);
    }

    /// Drop the running client, wait for it to release the device dir and
    /// its port, then start again.
    fn restart(&mut self, cx: &mut Context<Self>) {
        self.go_offline(cx);
        self.restarting = true;
        self.starting = true;
        let generation = self.generation;
        cx.notify();
        cx.spawn(async move |this, cx| {
            // The dropped client releases the device dir and its port.
            cx.background_executor()
                .spawn(async move {
                    for _ in 0..50 {
                        if Client::running(&paths::mesh_dir()).is_none() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                // A disconnect meanwhile wins (and cleared the flags).
                if s.generation != generation {
                    return;
                }
                s.starting = false;
                s.start_node(cx);
            });
        })
        .detach();
    }

    /// Go offline: drop the client (stops the runtime and all tasks). The
    /// device stays a member; connecting again resumes it.
    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.go_offline(cx);
    }

    /// Stop the running client and clear everything that belonged to it.
    /// The one teardown (disconnect, restart, forget).
    ///
    /// The client shuts down in its drop, waiting seconds on its tasks and
    /// relays: that runs on the background executor, not here. The next
    /// client numbers its transfers, forwards and terminal sessions from 1
    /// again, so the old ones end now: a send still running is failed, the
    /// forwards go, terminal windows say the connection was lost, and
    /// anything the old client still sends is dropped (`generation`).
    fn go_offline(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        // A start under way is superseded: its result is dropped, so it
        // must not keep the app "connecting".
        self.starting = false;
        self.restarting = false;
        if let Some(client) = self.client.take() {
            cx.background_executor().spawn(async move { drop(client) }).detach();
        }
        self.control_stopped(cx);
        self.pairing_uri = None;
        self.relays = relays::RelayState::default();
        self.mode = RunMode::Stopped;
        self.listen_port = None;
        self.proxy_port = None;
        self.connected_at = None;
        self.mesh_services.clear();
        self.forwards.clear();
        for d in &mut self.roster {
            d.connected = false;
            d.reached = false;
        }
        let now = now_ms();
        let mut ended = false;
        for t in self.transfers.iter_mut().filter(|t| t.live) {
            t.live = false;
            if t.state == TransferState::Active {
                t.state = TransferState::Failed;
                t.ended_at_ms = Some(now);
            }
            ended = true;
        }
        if ended {
            self.persist_transfers();
        }
        cx.notify();
    }

    /// Leave the mesh for good: the other members remove this device, then
    /// the device directory (identity and mesh state) and the cached roster
    /// are deleted, so joining again starts as a new device. Received files
    /// stay. If leaving fails (no relay reachable), nothing is deleted, and
    /// `anyway` deletes without leaving: the members left still list this
    /// computer until one removes it.
    pub fn forget(&mut self, anyway: bool, cx: &mut Context<Self>) {
        if self.forgetting {
            return;
        }
        self.forgetting = true;
        self.forget_failed = false;
        cx.notify();
        let dir = paths::mesh_dir();
        cx.spawn(async move |this, cx| {
            let left = cx
                .background_executor()
                .spawn({
                    let dir = dir.clone();
                    async move { if anyway { Ok(()) } else { crate::mesh::leave(&dir, 30) } }
                })
                .await;
            if let Err(e) = left {
                let _ = this.update(cx, |s, cx| {
                    s.forgetting = false;
                    s.forget_failed = true;
                    s.last_error = Some(format!(
                        "Could not leave the mesh ({e}). Nothing was deleted. Try again when another device is online, or forget it anyway."
                    ));
                    cx.notify();
                });
                return;
            }
            // Stop the device before deleting its directory (wipe waits
            // for the dropped client to let go of it).
            let _ = this.update(cx, |s, cx| s.go_offline(cx));
            let wiped = cx
                .background_executor()
                .spawn({
                    let dir = dir.clone();
                    async move { crate::mesh::wipe(&dir) }
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.forgetting = false;
                s.in_mesh = false;
                // Nothing left to save: the files go, after any write under
                // way, and no batch from before this is written after.
                s.unsaved = Unsaved::default();
                s.locked = Unsaved::default();
                s.save_epoch += 1;
                let (writer, epoch) = (s.writer.clone(), s.save_epoch);
                let files = [paths::roster_file(), paths::chats_file(), paths::transfers_file()];
                cx.background_executor().spawn(async move { writer.forget(epoch, &files) }).detach();
                s.roster.clear();
                s.conversations.clear();
                s.unread.clear();
                s.active_chat = None;
                s.transfers.clear();
                s.forwards.clear();
                s.join_requests.clear();
                s.services.clear();
                s.mesh_services.clear();
                s.listen_port = None;
                s.tab = Tab::Devices;
                s.settings.mesh_name = None;
                // Another mesh's devices were never agreed to.
                s.settings.share_screen = false;
                s.settings.screen_token = None;
                let _ = s.settings.store();
                // The next join runs on a new identity (created now so the
                // join screen can show it).
                s.my_npub = crate::mesh::device_npub(&dir).ok();
                s.last_error = wiped.err().map(|e| {
                    format!("Left the mesh, but could not delete the device data: {e}")
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Rename this device: saved for the next start, and the running
    /// client tells the members now (they see it within seconds).
    pub fn set_device_name(&mut self, name: String, cx: &mut Context<Self>) {
        if name.is_empty() || name == self.settings.device_name {
            return;
        }
        self.settings.device_name = name.clone();
        if let Err(e) = self.settings.store() {
            self.last_error = Some(format!("could not save settings: {e}"));
        }
        if let Some(client) = self.client.clone() {
            // Blocking: it publishes the advert.
            cx.background_executor().spawn(async move { client.set_device_name(&name) }).detach();
        }
        cx.notify();
    }

    /// Persist the appearance preference. Applying it needs the window
    /// (theme changes refresh every window), so the view calls
    /// `state::apply_theme` from its listener.
    pub fn set_theme(&mut self, pref: ThemePref, cx: &mut Context<Self>) {
        if self.settings.theme == pref {
            return;
        }
        self.settings.theme = pref;
        if let Err(e) = self.settings.store() {
            self.last_error = Some(format!("could not save settings: {e}"));
        }
        cx.notify();
    }

    /// Send a chat message. Optimistic: the bubble goes in at once as
    /// "sending"; `ChatDelivered` or `ChatFailed` settles it.
    pub fn send_chat(&mut self, peer: &str, text: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let message =
            ChatMessage { outbound: true, text: text.to_string(), state: MessageState::Sending, at_ms: now_ms() };
        self.conversations.entry(peer.to_string()).or_default().push(message);
        self.persist_chats();
        client.send_chat(peer, text);
        cx.notify();
    }

    /// Send a message that was not delivered again: the failed one goes
    /// and its text is sent as a new message. Never automatic: "not
    /// delivered" can mean the member got it but the acknowledgement was
    /// lost.
    pub fn retry_chat(&mut self, peer: &str, index: usize, cx: &mut Context<Self>) {
        if self.client.is_none() {
            return;
        }
        let Some(messages) = self.conversations.get_mut(peer) else { return };
        if messages.get(index).is_none_or(|m| !m.outbound || m.state != MessageState::Failed) {
            return;
        }
        let text = messages.remove(index).text;
        self.send_chat(peer, &text, cx);
    }

    /// Remove one message from this device's history (only here).
    pub fn delete_chat(&mut self, peer: &str, index: usize, cx: &mut Context<Self>) {
        let Some(messages) = self.conversations.get_mut(peer) else { return };
        if index < messages.len() {
            messages.remove(index);
            self.persist_chats();
            cx.notify();
        }
    }

    /// Send a file. Progress and outcome arrive as events.
    pub fn send_file(&mut self, peer: &str, path: PathBuf, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let total = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let id = client.send_file(path.clone(), peer);
        self.transfers.push(Transfer {
            id,
            live: true,
            peer: peer.to_string(),
            name,
            path: Some(path),
            outbound: true,
            sent: 0,
            total,
            state: TransferState::Active,
            at_ms: now_ms(),
            ended_at_ms: None,
        });
        self.persist_transfers();
        cx.notify();
    }

    /// Pick a file (the system dialog, off the UI thread) and send it.
    pub fn pick_and_send_file(&mut self, peer: &str, cx: &mut Context<Self>) {
        let peer = peer.to_string();
        cx.spawn(async move |this, cx| {
            let picked = cx.background_executor().spawn(async move { rfd::FileDialog::new().pick_file() }).await;
            if let Some(path) = picked {
                let _ = this.update(cx, |s, cx| s.send_file(&peer, path, cx));
            }
        })
        .detach();
    }

    /// Stop an active send; the receiver keeps its partial, so sending the
    /// same file again resumes.
    pub fn cancel_send(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        if let Some(t) = self.transfers.iter().find(|t| t.live && t.id == id && t.outbound)
            && let Some(path) = t.path.clone()
        {
            client.cancel_transfer(&t.peer, &path);
        }
        cx.notify();
    }

    /// Send a finished (failed, stopped or done) entry's file again.
    pub fn resend(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(t) = self.transfers.get(index).cloned() else { return };
        if let (true, Some(path)) = (t.outbound, t.path) {
            self.send_file(&t.peer, path, cx);
        }
    }

    /// Clear the Sent history (active sends stay).
    pub fn clear_sent(&mut self, cx: &mut Context<Self>) {
        self.transfers.retain(|t| !t.outbound || t.state == TransferState::Active);
        self.persist_transfers();
        cx.notify();
    }

    /// Save the history, keeping the newest [`SENT_KEEP`] sends and
    /// [`RECEIVED_KEEP`] receives.
    fn persist_transfers(&mut self) {
        self.unsaved.transfers = true;
        for (outbound, keep) in [(true, SENT_KEEP), (false, RECEIVED_KEEP)] {
            let n = self.transfers.iter().filter(|t| t.outbound == outbound).count();
            let mut drop = n.saturating_sub(keep);
            self.transfers.retain(|t| {
                if drop > 0 && t.outbound == outbound && t.state != TransferState::Active {
                    drop -= 1;
                    false
                } else {
                    true
                }
            });
        }
    }

    /// Save the chats, keeping the newest [`CHAT_KEEP`] per conversation
    /// (in memory too: a long run must not grow without end).
    fn persist_chats(&mut self) {
        for v in self.conversations.values_mut() {
            trim_front(v, CHAT_KEEP);
        }
        self.unsaved.chats = true;
    }

    /// The live entry for a client transfer id.
    fn live_transfer(&mut self, id: u64) -> Option<&mut Transfer> {
        self.transfers.iter_mut().rev().find(|t| t.live && t.id == id)
    }

    /// A device's dot and presence line as this session sees it: online
    /// but unconnected members read "connecting" during the first
    /// [`CONNECT_GRACE`] after starting, not amber.
    pub fn presence_of(&self, d: &DeviceEntry) -> (Presence, String) {
        let fresh = self.connected_at.is_some_and(|t| t.elapsed() < CONNECT_GRACE);
        match d.presence() {
            Presence::Unreachable if fresh => (Presence::Connecting, "connecting...".to_string()),
            p => (p, d.presence_text()),
        }
    }

    /// Other devices connected now, and other devices in the mesh.
    pub fn reach(&self) -> (usize, usize) {
        let others = self.roster.iter().filter(|d| Some(&d.npub) != self.my_npub.as_ref());
        let (mut up, mut all) = (0, 0);
        for d in others {
            all += 1;
            up += d.connected as usize;
        }
        (up, all)
    }

    /// The roster display name for a peer, or "device".
    pub fn peer_name(&self, npub: &str) -> String {
        self.roster.iter().find(|d| d.npub == npub).map(|d| d.display_name()).unwrap_or_else(|| "device".to_string())
    }

    /// A message as the UI may show it: npubs anywhere become the
    /// device's name, keys and socket addresses go (see [`user_text`]).
    pub fn scrub_npubs(&self, text: &str) -> String {
        user_text(text, |npub| self.roster.iter().find(|d| d.npub == npub).map(DeviceEntry::display_name))
    }

    /// Client error text as a human reads it: the wire's jargon becomes a
    /// sentence about what to check.
    fn human_reason(error: &str) -> String {
        let lower = error.to_lowercase();
        if lower.contains("handshake") {
            "no secure handshake: the device may be offline or out of reach".into()
        } else if lower.contains("malformed") {
            "the reply did not make sense".into()
        } else if lower.contains("timeout") || lower.contains("timed out") {
            "it did not respond in time".into()
        } else {
            error.to_string()
        }
    }

    /// Forward a local TCP port to one of a member's services (SSH, a
    /// database, or a web one for a non-browser client). `forward_port`
    /// returns the id the confirming `Event::ForwardStopped` carries.
    pub fn add_service_forward(
        &mut self,
        peer: &str,
        service: &noscat_client::Service,
        local_port: u16,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        // By name, so a member's LAN services work too.
        let id = client.forward_service(peer, format!("127.0.0.1:{local_port}").parse().unwrap(), service);
        self.forwards.push(Forward {
            id,
            peer: peer.to_string(),
            local_port,
            service: Some(service.name.clone()),
            remote_port: service.port,
        });
        cx.notify();
    }

    /// Read this computer's services and every member's again (after a
    /// start, on `ServicesChanged`, after an add or remove).
    pub fn refresh_services(&mut self, cx: &mut Context<Self>) {
        self.on_client(
            cx,
            |c| ((c.services(), c.mesh_services(), c.proxy_port()), shared::rows(c)),
            |s, ((own, all, proxy), shared), _| {
                s.services = own;
                s.mesh_services = all;
                s.proxy_port = proxy;
                s.shared = shared;
            },
        );
    }

    /// Offer a local port to members by name. `done` gets the error text
    /// for the form (a bad name, a taken port), `None` on success.
    pub fn add_service(
        &mut self,
        service: noscat_client::Service,
        access: Option<noscat_client::ServiceAccess>,
        cx: &mut Context<Self>,
        done: impl FnOnce(Option<String>, &mut gpui_kit::gpui::App) + 'static,
    ) {
        let Some(client) = self.client.clone() else {
            done(Some("Connect first".into()), cx);
            return;
        };
        cx.spawn(async move |this, cx| {
            let name = service.name.clone();
            let res =
                cx.background_executor().spawn(async move { client.add_service_with(service, access.as_ref()) }).await;
            let _ = this.update(cx, |s, cx| {
                if res.is_ok() {
                    s.toasts.push(Toast::Done(format!("Members now see {name}")));
                }
                s.refresh_services(cx);
                s.refresh_access(cx);
                done(res.err().map(|e| s.scrub_npubs(&e.to_string())), cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Stop offering a service; the toast offers Undo (adding it again).
    pub fn remove_service(&mut self, service: noscat_client::Service, cx: &mut Context<Self>) {
        let name = service.name.clone();
        // Removing drops its rule; Undo puts it back with the service.
        let rule = self.control.service_rules.get(&name).cloned();
        self.on_client(
            cx,
            move |c| c.remove_service(&name),
            |s, res, cx| {
                match res {
                    Ok(_) => s.toasts.push(Toast::ServiceRemoved(service, rule)),
                    Err(e) => s.last_error = Some(format!("could not remove the service: {e}")),
                }
                s.refresh_services(cx);
            },
        );
    }

    /// Stop a forward: the accept loop ends, live connections finish. The
    /// row stays until the confirming `Event::ForwardStopped` arrives.
    /// Stop a forward; the toast offers Undo (the same forward again: open
    /// connections through it are gone either way).
    pub fn stop_forward(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(client) = self.client.clone() {
            client.cancel_forward(id);
            if let Some(f) =
                self.forwards.iter().find(|f| f.id == id).filter(|f| f.service.is_some() || f.remote_port != 0)
            {
                self.toasts.push(Toast::ForwardStopped(f.clone()));
            }
            cx.notify();
        }
    }

    /// Share the local clipboard text with a peer.
    pub fn send_clipboard(&mut self, peer: &str, text: &str, cx: &mut Context<Self>) {
        if let Some(client) = self.client.clone() {
            client.send_clipboard(peer, text);
            self.toasts.push(Toast::Done(format!("Clipboard sent to {}", self.peer_name(peer))));
            cx.notify();
        }
    }
    /// Open the conversation for `peer` (clears unread).
    pub fn open_conversation(&mut self, peer: &str, cx: &mut Context<Self>) {
        self.unread.remove(peer);
        cx.notify();
    }

    /// Dismiss the last error once the user has seen it (the X on the
    /// error line in Settings). Errors otherwise stick forever and read
    /// as current when stale.
    pub fn clear_error(&mut self, cx: &mut Context<Self>) {
        self.last_error = None;
        self.error_action = None;
        cx.notify();
    }

    /// Refresh the roster from the running client, which follows the mesh
    /// live (joins and removals while this device was offline arrive when
    /// it reconnects). Names and presence come from in-group adverts.
    /// Invite a device that asked to join. Blocking work on the background
    /// executor; the request goes when the invite succeeds.
    pub fn approve_join(&mut self, npub: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let Some(r) = self.join_requests.iter_mut().find(|r| r.npub == npub) else { return };
        if r.approving {
            return;
        }
        r.approving = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let target = npub.clone();
            let res = cx.background_executor().spawn(async move { client.invite(&target) }).await;
            let _ = this.update(cx, |s, cx| {
                match res {
                    Ok(invited) => {
                        let who = s
                            .join_requests
                            .iter()
                            .find(|r| r.npub == npub)
                            .and_then(|r| r.name.clone())
                            .filter(|n| !n.trim().is_empty())
                            .unwrap_or_else(|| "The device".into());
                        s.toasts.push(Toast::Done(if invited.welcome_accepted {
                            format!("Invited {who}; it connects in a moment")
                        } else {
                            format!("Added {who}; its invitation hasn't gone out yet and is retried while Noscat runs")
                        }));
                        s.join_requests.retain(|r| r.npub != npub);
                        s.sync_roster(cx);
                    }
                    Err(e) => {
                        if let Some(r) = s.join_requests.iter_mut().find(|r| r.npub == npub) {
                            r.approving = false;
                        }
                        s.last_error = Some(format!("invite failed: {}", Self::human_reason(&e.to_string())));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Ignore a join request. The device can ask again.
    pub fn decline_join(&mut self, npub: &str, cx: &mut Context<Self>) {
        self.join_requests.retain(|r| r.npub != npub);
        cx.notify();
    }

    /// Read the pairing code to show it: the request of the device that
    /// scans it then comes here.
    pub fn open_pairing(&mut self, cx: &mut Context<Self>) {
        self.pairing_uri = None;
        self.on_client(cx, |c| c.open_pairing(), |s, uri, _| s.pairing_uri = Some(uri));
    }

    pub fn sync_roster(&mut self, cx: &mut Context<Self>) {
        // The running device is always caught up (it follows the group
        // live); with none running there is nothing newer than the cached
        // roster, and starting a device here would race `start_node` for
        // the mesh directory.
        self.on_client(
            cx,
            |c| (crate::mesh::members_of(c), c.pairing_uri(), c.mesh_name(), c.in_mesh()),
            |s, (members, uri, mesh_name, in_mesh), cx| {
                s.in_mesh = in_mesh;
                s.apply_members(members);
                // A device that joined has no rules here yet: without
                // them its Access page would say "Loading..." for good.
                if s.roster
                    .iter()
                    .any(|d| Some(&d.npub) != s.my_npub.as_ref() && !s.control.rules.contains_key(&d.npub))
                {
                    s.refresh_access(cx);
                }
                s.pairing_uri = Some(uri);
                s.refresh_relays(cx);
                // Kept in settings so the sidebar names the mesh offline.
                if mesh_name.is_some() && mesh_name != s.settings.mesh_name {
                    s.settings.mesh_name = mesh_name;
                    let _ = s.settings.store();
                }
            },
        );
    }

    /// Pull liveness from the client's own advert watcher (0.4.1): `up`
    /// already watches advert refreshes live, so the dot stops being a
    /// two-minute-old relay poll. `None` from the watcher only means "not
    /// seen since the watcher started": the previous value ages forward,
    /// never backward.
    pub fn refresh_presence(&mut self, cx: &mut Context<Self>) {
        // The member list carries presence and connection state together.
        self.sync_roster(cx);
    }

    /// Merge a fresh member list into the roster, aging forward: a member
    /// whose fetch came back empty keeps the old name and last-seen. The
    /// member list itself is the device's local group state (not a relay
    /// fetch), so a member absent from it truly left or was removed: the
    /// row goes.
    fn apply_members(&mut self, members: Vec<MeshMember>) {
        let now = now_ms();
        // Departed members (removed by another member, left on their own) are
        // gone from the group; keep the list from haunting the UI. The
        // list is the device's local group state, not a flaky relay fetch,
        // so absence is truth.
        self.roster.retain(|d| members.iter().any(|m| m.npub == d.npub));
        // Let in by another device: nothing left to approve here.
        self.join_requests.retain(|r| r.approving || !members.iter().any(|m| m.npub == r.npub));
        for m in members {
            if let Some(existing) = self.roster.iter_mut().find(|d| d.npub == m.npub) {
                if m.name.is_some() {
                    existing.name = m.name;
                }
                if m.last_seen_secs.is_some() {
                    existing.last_seen_secs = m.last_seen_secs;
                    existing.synced_at_ms = now;
                    existing.reachable = m.reachable;
                }
                existing.reached = m.reached;
                existing.connected = m.connected;
                existing.state = m.state;
                if m.last_seen_secs.is_some() {
                    existing.control = m.control;
                    existing.screen = m.screen;
                    existing.screen_control = m.screen_control;
                }
            } else {
                self.roster.push(DeviceEntry {
                    npub: m.npub,
                    name: m.name,
                    last_seen_secs: m.last_seen_secs,
                    synced_at_ms: now,
                    reachable: m.reachable,
                    reached: m.reached,
                    connected: m.connected,
                    control: m.control,
                    screen: m.screen,
                    screen_control: m.screen_control,
                    state: m.state,
                });
            }
        }
        // The order every noscat UI uses: this device first, then by
        // name (case-insensitive), then devices with no name yet, ties by
        // npub. Presence never reorders the list (the dot shows it).
        let me = self.my_npub.clone();
        self.roster.sort_by(|a, b| {
            let key = |d: &DeviceEntry| {
                let name = d.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(str::to_lowercase);
                (Some(&d.npub) != me.as_ref(), name.is_none(), name, d.npub.clone())
            };
            key(a).cmp(&key(b))
        });
        self.persist_roster();
    }

    fn persist_roster(&mut self) {
        self.unsaved.roster = true;
    }

    /// Run `work` on the running client off the main thread (client calls
    /// block), then `apply` its result here and redraw, unless the client
    /// changed meanwhile: a disconnect or a restart makes the result stale,
    /// and the next client reuses ids. Nothing happens without a client.
    pub(crate) fn on_client<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Client) -> T + Send + 'static,
        apply: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let Some(client) = self.client.clone() else { return };
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let out = cx.background_executor().spawn(async move { work(&client) }).await;
            let _ = this.update(cx, |s, cx| {
                if s.generation == generation {
                    apply(s, out, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Apply an event and carry out what it asks of the app. Called on the
    /// main thread.
    fn handle_event(&mut self, ev: Event, cx: &mut Context<Self>) {
        for effect in self.apply_event(ev) {
            match effect {
                Effect::SyncRoster => self.sync_roster(cx),
                Effect::RefreshServices => self.refresh_services(cx),
                Effect::RefreshPresence => self.refresh_presence(cx),
                Effect::Control(ev) => self.control_event(ev, cx),
                Effect::Clipboard(text) => crate::clipboard::put(text, cx),
                Effect::Notify { title, body } => notify(title, body),
                Effect::RepaintAfter(after) => {
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(after).await;
                        let _ = this.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                }
            }
        }
        cx.notify();
    }

    /// The one place state mutates from events: a pure function of the
    /// session and the event (no GPUI, no I/O), so it is unit tested. What
    /// it needs done beyond the state comes back as [`Effect`]s.
    fn apply_event(&mut self, ev: Event) -> Vec<Effect> {
        let mut effects = Vec::new();
        match ev {
            Event::Listening { npub, addr } => {
                self.my_npub = Some(npub);
                self.listen_port = Some(addr.port());
                self.last_error = None;
                // The listener is the sync trigger: an earlier sync saw
                // nothing on the relays.
                effects.push(Effect::SyncRoster);
            }
            Event::AccessRequest { .. }
            | Event::AccessResolved { .. }
            | Event::AccessRefused { .. }
            | Event::TerminalWaiting { .. }
            | Event::TerminalOpened { .. }
            | Event::TerminalClosed { .. }
            | Event::TerminalOutput { .. }
            | Event::TerminalExited { .. }
            | Event::ScreenWaiting { .. }
            | Event::ScreenOpened { .. }
            | Event::ScreenInput { .. }
            | Event::ScreenClosed { .. }
            | Event::ScreenInputEnded { .. } => {
                effects.push(Effect::Control(ev));
            }
            Event::TunnelUp { .. } => {}
            Event::TunnelClosed { .. } => {}
            Event::MeshJoined { .. } | Event::Roster { .. } => effects.push(Effect::SyncRoster),
            Event::ServicesChanged => effects.push(Effect::RefreshServices),
            Event::MemberSeen { peer, name } => {
                // The advert carries the member's current name: a rename
                // shows everywhere now, not at the next roster sync.
                if let Some(name) = name.filter(|n| !n.trim().is_empty())
                    && let Some(d) = self.roster.iter_mut().find(|d| d.npub == peer)
                    && d.name.as_deref() != Some(name.as_str())
                {
                    d.name = Some(name);
                    self.persist_roster();
                }
                effects.push(Effect::RefreshPresence);
            }
            Event::MeshChangeUndone => {
                self.last_error = Some(
                    "Another device changed the mesh at the same moment and won; \
                     try again."
                        .into(),
                );
            }
            Event::MeshLeft => {
                self.in_mesh = false;
                self.forget_failed = false;
                self.roster.clear();
                self.persist_roster();
                self.last_error = Some("This device is no longer in the mesh.".into());
            }
            Event::JoinRequest { peer, name, code } => {
                // A member already, or asked before: nothing new to show
                // (keep the newest name).
                if !self.roster.iter().any(|d| d.npub == peer) {
                    let now = std::time::Instant::now();
                    if let Some(r) = self.join_requests.iter_mut().find(|r| r.npub == peer) {
                        r.name = name;
                        r.code = code;
                        r.asked = now;
                    } else {
                        // Anyone who knows this device's ID can ask: the
                        // list is bounded (the oldest unapproved goes) and
                        // so are the notifications.
                        if self.join_requests.len() >= JOIN_REQUESTS_MAX
                            && let Some(i) = self.join_requests.iter().position(|r| !r.approving)
                        {
                            self.join_requests.remove(i);
                        }
                        if self.join_notified.is_none_or(|t| t.elapsed() >= JOIN_NOTIFY_EVERY) {
                            self.join_notified = Some(now);
                            let who =
                                name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "A device".into());
                            effects.push(Effect::Notify {
                                title: format!("{who} wants to join your mesh"),
                                body: "Approve or decline on the Devices page.".into(),
                            });
                        }
                        self.join_requests.push(JoinRequest { npub: peer, name, code, approving: false, asked: now });
                    }
                }
            }
            Event::ChatMessage { peer, text } => {
                self.conversations.entry(peer.clone()).or_default().push(ChatMessage {
                    outbound: false,
                    text,
                    state: MessageState::Sent,
                    at_ms: now_ms(),
                });
                self.persist_chats();
                // Unread only when that conversation is not on screen; a
                // notification unless the user is looking at it.
                let on_screen = self.tab == Tab::Chat && self.active_chat.as_deref() == Some(peer.as_str());
                if !(on_screen && self.window_active) {
                    let text = self.conversations[&peer].last().map(|m| m.text.clone()).unwrap_or_default();
                    effects.push(Effect::Notify { title: self.peer_name(&peer), body: text });
                }
                if !on_screen {
                    *self.unread.entry(peer).or_default() += 1;
                }
            }
            Event::ChatDelivered { peer } => {
                // The member acknowledged it: the newest outbound
                // message still pending is in their hands.
                if let Some(messages) = self.conversations.get_mut(&peer)
                    && let Some(last) = messages
                        .iter_mut()
                        .rev()
                        .find(|m| m.outbound && matches!(m.state, MessageState::Sending | MessageState::Sent))
                {
                    last.state = MessageState::Delivered;
                }
                self.persist_chats();
            }
            Event::ChatFailed { peer, error } => {
                if let Some(messages) = self.conversations.get_mut(&peer)
                    && let Some(last) = messages
                        .iter_mut()
                        .rev()
                        .find(|m| m.outbound && matches!(m.state, MessageState::Sending | MessageState::Sent))
                {
                    last.state = MessageState::Failed;
                }
                self.persist_chats();
                self.last_error = Some(self.scrub_npubs(&format!(
                    "could not chat with {}: {}",
                    self.peer_name(&peer),
                    Self::human_reason(&error)
                )));
            }
            Event::TransferStarted { id, peer, name, size, incoming, path } => {
                if let Some(t) = self.live_transfer(id) {
                    t.total = size;
                    t.name = name;
                } else {
                    self.transfers.push(Transfer {
                        id,
                        live: true,
                        peer,
                        name,
                        path,
                        outbound: !incoming,
                        sent: 0,
                        total: size,
                        state: TransferState::Active,
                        at_ms: now_ms(),
                        ended_at_ms: None,
                    });
                    self.persist_transfers();
                }
            }
            Event::TransferProgress { id, sent, total, .. } => {
                if let Some(t) = self.live_transfer(id) {
                    t.sent = sent;
                    t.total = total;
                }
            }
            Event::TransferDone { id, path, peer } => {
                // A finished send, or a received file (its final name).
                let mut received = false;
                if let Some(t) = self.live_transfer(id) {
                    received = !t.outbound;
                    t.path = Some(path.clone());
                    t.state = TransferState::Done;
                    t.sent = t.total;
                    t.ended_at_ms = Some(now_ms());
                }
                // Take the row's "Sent" down when its moment is over.
                if !received {
                    effects.push(Effect::RepaintAfter(std::time::Duration::from_millis(SENT_SHOWN_MS + 100)));
                }
                if received && !self.window_active {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    effects.push(Effect::Notify {
                        title: format!("Received {name}"),
                        body: format!("from {}", self.peer_name(&peer)),
                    });
                }
                self.persist_transfers();
            }
            Event::TransferPartial { id, path, .. } => {
                // The receive ended without a verified whole file: what is
                // on disk is a `.noscat-part` resume seed, not the file.
                if let Some(t) = self.live_transfer(id) {
                    t.path = Some(path);
                    t.state = TransferState::Partial;
                    t.ended_at_ms = Some(now_ms());
                }
                self.persist_transfers();
            }
            Event::TransferCancelled { id, .. } => {
                // Our own cancel (a later send of the same file resumes).
                if let Some(t) = self.live_transfer(id) {
                    t.state = TransferState::Cancelled;
                    t.ended_at_ms = Some(now_ms());
                }
                self.persist_transfers();
            }
            Event::TransferFailed { id, error, .. } => {
                let mut failed_send = None;
                if let Some(t) = self.live_transfer(id) {
                    t.state = TransferState::Failed;
                    t.ended_at_ms = Some(now_ms());
                    if t.outbound {
                        failed_send = t.path.clone().map(|path| (t.peer.clone(), t.name.clone(), path));
                    }
                }
                self.persist_transfers();
                // A failed send toasts with Try again; a failed receive
                // goes to the error strip.
                match failed_send {
                    Some((peer, name, path)) => self.toasts.push(Toast::SendFailed { peer, name, path }),
                    None => {
                        self.last_error =
                            Some(self.scrub_npubs(&format!("file transfer failed: {}", Self::human_reason(&error))))
                    }
                }
            }
            Event::Clipboard { peer, text } => {
                // The peer shared their clipboard: put it on ours.
                effects.push(Effect::Clipboard(text));
                self.conversations.entry(peer).or_default();
            }
            Event::ForwardStopped { id, error } => {
                // The confirming end of a cancel, or a failure: either way
                // the row goes. A failed bind or accept explains itself.
                let peer = self.forwards.iter().find(|f| f.id == id).map(|f| f.peer.clone());
                self.forwards.retain(|f| f.id != id);
                if let (Some(e), Some(peer)) = (error, peer) {
                    self.last_error = Some(self.scrub_npubs(&format!(
                        "the forward to {} stopped unexpectedly: {}",
                        self.peer_name(&peer),
                        Self::human_reason(&e)
                    )));
                }
            }
            Event::Stopped { what, error } => {
                // A part of the running device stopped (the services proxy,
                // stdio); the device itself keeps running.
                let what = match what {
                    "services proxy" => "the services proxy",
                    other => other,
                };
                self.last_error = Some(self.scrub_npubs(&match error {
                    Some(e) => format!("{what} stopped unexpectedly: {}", Self::human_reason(&e)),
                    None => format!("{what} stopped unexpectedly"),
                }));
                if self.mode == RunMode::Stopped {
                    self.error_action = self.last_error.clone().map(|e| (ErrorAction::Connect, e));
                }
            }
        }
        effects
    }
}

/// What applying an event asks of the app beyond its state.
#[derive(Debug)]
enum Effect {
    SyncRoster,
    RefreshServices,
    RefreshPresence,
    /// A terminal or access event, for [`Session::control_event`].
    Control(Event),
    /// Put a member's shared clipboard on this computer's.
    Clipboard(String),
    /// A desktop notification.
    Notify {
        title: String,
        body: String,
    },
    /// Draw again after this long (a "Sent" label's moment is over).
    RepaintAfter(std::time::Duration),
}

/// A short message the shell shows as a toast (bottom right).
#[derive(Debug, Clone)]
pub enum Toast {
    /// A confirmation that goes away by itself.
    Done(String),
    /// A send failed: stays until dismissed, with Try again.
    SendFailed { peer: String, name: String, path: PathBuf },
    /// A service was removed: Undo offers it again.
    ServiceRemoved(noscat_client::Service, Option<noscat_client::ServiceAccess>),
    /// The user stopped a forward: Undo starts it again.
    ForwardStopped(Forward),
    /// A dev server started while the app is open: Share offers it.
    DevServer(noscat_client::Suggestion),
}

/// What fixes an error, offered next to it in the shell's error strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorAction {
    /// Start the device again (it stopped, or starting failed).
    Connect,
    /// The answer is in Settings (the device keys cannot be unsealed).
    OpenSettings,
}

/// Toasts kept while no window shows them.
const TOASTS_QUEUED: usize = 8;

/// The port watch's pace while the Services tab is on screen.
const PORT_WATCH_FAST: std::time::Duration = std::time::Duration::from_secs(5);
const PORT_WATCH_SLOW: std::time::Duration = std::time::Duration::from_secs(30);

/// Drop the oldest entries of `v` past `keep`.
pub fn trim_front<T>(v: &mut Vec<T>, keep: usize) {
    let extra = v.len().saturating_sub(keep);
    if extra > 0 {
        v.drain(..extra);
    }
}

/// The ports among `ports` that accept a connection on loopback.
fn listening(ports: &[u16]) -> std::collections::HashSet<u16> {
    let timeout = std::time::Duration::from_millis(300);
    ports
        .iter()
        .copied()
        .filter(|p| std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], *p).into(), timeout).is_ok())
        .collect()
}

impl Session {
    /// Spawn the pump: a std thread blocks on the client's mpsc channel and
    /// forwards events into an async channel; a spawned task hops each event
    /// onto the main thread through this entity's update.
    fn pump_events(&mut self, events: Receiver<Event>, cx: &mut Context<Self>) {
        let generation = self.generation;
        let (tx, rx) = async_channel::unbounded::<Event>();
        std::thread::Builder::new()
            .name("noscat-events".into())
            .spawn(move || {
                for ev in events {
                    if tx.send_blocking(ev).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn event pump");
        cx.spawn(async move |this: WeakEntity<Session>, cx| {
            while let Ok(ev) = rx.recv().await {
                // An older client's events (its shutdown fails its sends)
                // must not touch the new client's ids; dropping the
                // receiver ends the pump thread at its next event.
                let current = this.update(cx, |session, cx| {
                    let current = session.generation == generation;
                    if current {
                        session.handle_event(ev, cx);
                    }
                    current
                })?;
                if !current {
                    break;
                }
            }
            anyhow::Ok(())
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Session {
        Session::from_saved(
            Settings::default(),
            Some(me()),
            None,
            Vec::new(),
            BTreeMap::new(),
            Vec::new(),
            Unsaved::default(),
        )
    }

    fn me() -> String {
        format!("npub1{}", "m".repeat(58))
    }

    fn peer() -> String {
        format!("npub1{}", "p".repeat(58))
    }

    fn started(id: u64, incoming: bool) -> Event {
        Event::TransferStarted {
            id,
            peer: peer(),
            name: format!("f{id}"),
            size: 10,
            incoming,
            path: (!incoming).then(|| PathBuf::from(format!("/tmp/f{id}"))),
        }
    }

    /// Ids restart with each client: an event goes to the live transfer
    /// with that id, never to a finished one from an earlier run.
    #[test]
    fn transfer_events_find_the_live_transfer() {
        let mut s = session();
        s.apply_event(started(1, false));
        s.apply_event(Event::TransferDone { id: 1, peer: peer(), path: "/tmp/f1".into() });
        // A new client run: its transfers are numbered from 1 again.
        for t in &mut s.transfers {
            t.live = false;
        }
        s.apply_event(started(1, true));
        assert_eq!(s.transfers.len(), 2);
        s.apply_event(Event::TransferProgress { id: 1, peer: peer(), path: "/tmp/x".into(), sent: 4, total: 10 });
        assert_eq!((s.transfers[0].sent, s.transfers[0].state), (10, TransferState::Done), "the old one is left alone");
        assert_eq!(s.transfers[1].sent, 4);
        // A received file notifies (the window is not active) and takes its
        // final name; a sent one asks for a repaint when "Sent" ends.
        s.window_active = false;
        let fx = s.apply_event(Event::TransferDone { id: 1, peer: peer(), path: "/tmp/in/f1".into() });
        assert!(matches!(&fx[..], [Effect::Notify { title, .. }] if title == "Received f1"), "{fx:?}");
        assert_eq!(s.transfers[1].path.as_deref(), Some(std::path::Path::new("/tmp/in/f1")));
        s.apply_event(started(2, false));
        let fx = s.apply_event(Event::TransferDone { id: 2, peer: peer(), path: "/tmp/f2".into() });
        assert!(matches!(&fx[..], [Effect::RepaintAfter(_)]), "{fx:?}");
        // An event for no live transfer changes nothing.
        s.apply_event(Event::TransferFailed { id: 9, peer: peer(), path: None, error: "x".into() });
        assert!(s.transfers.iter().all(|t| t.state == TransferState::Done));
    }

    /// A failed send toasts with Try again; a failed receive goes to the
    /// error strip.
    #[test]
    fn failed_transfers_toast_or_show_an_error() {
        let mut s = session();
        s.apply_event(started(1, false));
        s.apply_event(Event::TransferFailed { id: 1, peer: peer(), path: None, error: "timed out".into() });
        assert!(matches!(&s.toasts[..], [Toast::SendFailed { name, .. }] if name == "f1"));
        assert!(s.last_error.is_none());
        s.apply_event(started(2, true));
        s.apply_event(Event::TransferFailed { id: 2, peer: peer(), path: None, error: "timed out".into() });
        assert_eq!(s.toasts.len(), 1);
        assert!(s.last_error.as_deref().is_some_and(|e| e.starts_with("file transfer failed")), "{:?}", s.last_error);
    }

    fn outbound(s: &mut Session, text: &str, state: MessageState) {
        s.conversations.entry(peer()).or_default().push(ChatMessage {
            outbound: true,
            text: text.into(),
            state,
            at_ms: 0,
        });
    }

    /// An ack marks the newest outbound message still pending; a failure
    /// marks it failed and says why, by name, without the npub.
    #[test]
    fn chat_acks_mark_the_newest_pending_message() {
        let mut s = session();
        outbound(&mut s, "one", MessageState::Delivered);
        outbound(&mut s, "two", MessageState::Sending);
        outbound(&mut s, "three", MessageState::Sending);
        s.apply_event(Event::ChatDelivered { peer: peer() });
        let states = |s: &Session| s.conversations[&peer()].iter().map(|m| m.state).collect::<Vec<_>>();
        assert_eq!(states(&s), [MessageState::Delivered, MessageState::Sending, MessageState::Delivered]);
        s.apply_event(Event::ChatFailed { peer: peer(), error: format!("no route to {}", peer()) });
        assert_eq!(states(&s), [MessageState::Delivered, MessageState::Failed, MessageState::Delivered]);
        let e = s.last_error.clone().unwrap();
        assert!(e.starts_with("could not chat with") && !e.contains("npub1"), "{e}");
        // An ack from someone with no conversation creates none.
        s.apply_event(Event::ChatDelivered { peer: me() });
        assert!(!s.conversations.contains_key(&me()));
    }

    /// A failed try in one mesh says nothing about the next one.
    #[test]
    fn leaving_the_mesh_takes_back_forget_anyway() {
        let mut s = session();
        s.forget_failed = true;
        s.apply_event(Event::MeshLeft);
        assert!(!s.forget_failed && !s.in_mesh);
    }

    /// An incoming message counts as unread and notifies unless its
    /// conversation is on screen in the active window.
    #[test]
    fn incoming_chat_is_unread_unless_on_screen() {
        let mut s = session();
        let fx = s.apply_event(Event::ChatMessage { peer: peer(), text: "hi".into() });
        assert!(matches!(&fx[..], [Effect::Notify { body, .. }] if body == "hi"));
        assert_eq!(s.unread[&peer()], 1);
        s.tab = Tab::Chat;
        s.active_chat = Some(peer());
        let fx = s.apply_event(Event::ChatMessage { peer: peer(), text: "again".into() });
        assert!(fx.is_empty(), "{fx:?}");
        assert_eq!(s.unread[&peer()], 1);
        assert_eq!(s.conversations[&peer()].len(), 2);
    }

    /// A part of the device stopping says so; while stopped, Connect is
    /// offered beside it.
    #[test]
    fn stopped_shows_what_stopped() {
        let mut s = session();
        s.mode = RunMode::Node;
        s.apply_event(Event::Stopped { what: "services proxy", error: Some("address in use".into()) });
        assert_eq!(s.last_error.as_deref(), Some("the services proxy stopped unexpectedly: address in use"));
        assert!(s.error_action.is_none());
        s.mode = RunMode::Stopped;
        s.apply_event(Event::Stopped { what: "stdio", error: None });
        assert_eq!(s.last_error.as_deref(), Some("stdio stopped unexpectedly"));
        assert!(matches!(s.error_action, Some((ErrorAction::Connect, _))));
    }

    /// Join requests: members and repeat askers add nothing, and the
    /// list is bounded.
    #[test]
    fn join_requests_are_bounded_and_deduplicated() {
        let mut s = session();
        let n = |i: usize| format!("npub1{i:058}");
        let fx = s.apply_event(Event::JoinRequest { peer: n(0), name: Some("phone".into()), code: "K7QM-2XPA".into() });
        assert!(matches!(&fx[..], [Effect::Notify { title, .. }] if title == "phone wants to join your mesh"));
        let fx =
            s.apply_event(Event::JoinRequest { peer: n(0), name: Some("phone 2".into()), code: "K7QM-2XPA".into() });
        assert!(fx.is_empty());
        assert_eq!((s.join_requests.len(), s.join_requests[0].name.as_deref()), (1, Some("phone 2")));
        for i in 1..JOIN_REQUESTS_MAX + 5 {
            s.apply_event(Event::JoinRequest { peer: n(i), name: None, code: "K7QM-2XPA".into() });
        }
        assert_eq!(s.join_requests.len(), JOIN_REQUESTS_MAX);
        assert_eq!(s.join_requests.last().unwrap().npub, n(JOIN_REQUESTS_MAX + 4), "the newest stays");
    }

    #[test]
    fn trim_front_keeps_the_newest() {
        let mut v: Vec<u32> = (0..10).collect();
        trim_front(&mut v, 3);
        assert_eq!(v, vec![7, 8, 9]);
        trim_front(&mut v, 5);
        assert_eq!(v, vec![7, 8, 9]);
    }

    #[test]
    fn user_text_hides_identities_keys_and_addresses() {
        let npub = format!("npub1{}", "q".repeat(58));
        let named = |n: &str| (n == npub).then(|| "laptop".to_string());
        assert_eq!(user_text(&format!("no route to {npub}"), named), "no route to laptop");
        assert_eq!(user_text(&format!("(peer={npub}) gone"), named), "(peer=laptop) gone");
        let other = format!("npub1{}", "p".repeat(58));
        assert_eq!(user_text(&format!("{other}: refused"), named), "another device: refused");
        assert_eq!(user_text(&format!("key {} bad", "ab".repeat(32)), named), "key a key bad");
        assert_eq!(user_text("127.0.0.1:7080: address in use", named), "port 7080: address in use");
        assert_eq!(user_text("bind [::1]:7080 failed", named), "bind port 7080 failed");
        // Not addresses or keys: versions, times, short hex, plain words.
        let plain = "noscat 0.8.0 at 12:30, id ab12, npub1short";
        assert_eq!(user_text(plain, named), plain);
    }

    #[test]
    fn short_ids() {
        let npub = format!("npub1{}", "q".repeat(58));
        let short = short_id(&npub);
        assert_eq!(short.len(), 12 + 3 + 6);
        assert!(short.starts_with("npub1qqqqqqq") && short.contains("..."));
        assert_eq!(short_id("short"), "short");
    }

    // What the app stored before keeps loading: an older transfers.json
    // or chats.json must not turn into a `.bad` file and an empty history.
    #[test]
    fn stored_records_keep_their_shape() {
        let t: Vec<Transfer> = serde_json::from_str(&serde_json::to_string(&Vec::<Transfer>::new()).unwrap()).unwrap();
        assert!(t.is_empty());
        let chats: BTreeMap<String, Vec<ChatMessage>> =
            serde_json::from_str(r#"{"npub1x":[{"outbound":true,"text":"hi","state":"Sending","at_ms":1}]}"#).unwrap();
        assert_eq!(chats["npub1x"][0].text, "hi");
    }
}
