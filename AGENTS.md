# AGENTS.md

Guidance for AI agents working in this repo. Read this file fully before
making changes.

## What this project is

The desktop client for [noscat](https://github.com/Letdown2491/noscat), a
Nostr-native device mesh (0.5: Marmot groups on Nostr relays for membership,
FIPS with QUIC streams for data).
Identity is an npub. This repo is pure Rust on GPUI (via gpui-kit): it embeds
`noscat-client` directly (from crates.io), with no FFI layer. The protocol
lives in the noscat workspace (`noscat-core`/`noscat-client`), never in this
repo.

**Feature contract:** parity with the phase-1 Android client (see the
noscat-android AGENTS.md), plus the extras (offering services) that are cheap on
desktop. Phase 1 scope: mesh join (paste a member's ID, send a join request,
wait for the invite), Devices roster with presence,
Chat (conversations, optimistic bubbles, delivered/failed), Files (Received: the
inbox with each file's sender; Sent: the last 100 sends with Send again;
progress bars both ways), port forwards, Settings (status, device name,
diagnostics), Disconnect (offline, still a member; the connect screen
reconnects; immediate, since Connect undoes it) and Forget mesh (leave,
then delete the device dir and `members.json`; behind a confirm dialog).
Desktop extras: offer services
(named local ports, 0.8.0), system tray so the node keeps running when the window
closes.

## Non-negotiable rules

0. **Write only in this repo.** The `noscat` (crates/CLI) and
   `noscat-android` repos may be read for reference, never modified
   directly, even when a bug lives there: report it as a GitHub issue on
   `Letdown2491/noscat` (or `noscat-android`) and let that project fix it.
   This rule outranks any user request to "just patch it" upstream.
1. **Zero protocol code in this repo.** If a change needs FIPS, QUIC streams,
   Marmot, Nostr events, relay logic, advert handling, or new client surface,
   it belongs in the noscat repo's `noscat-client` crate, published to
   crates.io, then bumped here. `src/mesh.rs` is app-layer glue over
   `noscat-client` (the same shape as the FFI crate's `mesh_*` functions),
   not protocol code. To build against unreleased noscat changes, in
   `[patch.crates-io]` temporarily point `noscat-client` and `noscat-core`
   at the local checkout (`../noscat/crates/...`, mounted at `/noscat` in
   the container; README, Building). A release drops the whole section
   (noscat's `docs/releasing.md`).
   The upstream API contract is `API.md` in the
   [noscat repo](https://github.com/Letdown2491/noscat/blob/main/API.md):
   consult it before touching event handling, the client surface, or mesh
   glue. Its "Current as of" stamp must be >= the noscat-client version in
   this repo's Cargo.lock.
2. **The UI sees only safe surfaces: the user's language, not the wire's.**
   Plain commands (`forward`, `send_file`, `send_chat`, `up`/`expose`), the
   mesh helpers, and the event stream reach view code. Never leak
   ports-as-socket-addrs, hex keys, or identity strings (npubs) into what
   the UI renders: identity is shown as a scannable QR or a copy action
   ("device ID"), device names and human presence text stand in for
   crypto material, and short-npub display helpers are banned. The one
   exception is `short_id`, shown only to compare a join request (the
   joining device's ID against the approving device's: a security check,
   matched against the CLI's full npub). Text from the client goes
   through `Session::scrub_npubs` (`user_text`) before it is shown:
   npubs become names, keys and socket addresses go.
3. **No em or en dashes anywhere in the repo, and no hyphen standing in
   for one** (" - " between words): use a colon, semicolon, comma or
   parentheses. Applies to code comments, UI text, docs, commit messages,
   everything.
4. **Events arrive on a background thread.** The event pump thread forwards
   `noscat_client::Event` values into the GPUI executor; state mutation only
   happens inside `Session::update` on the main thread. Views never touch the
   client directly, only the `Session` entity.
5. **No blocking client calls on the main thread.** `Client::start`,
   `Client::connect`, the mesh helpers, and `up`/`expose` block for seconds
   (relays, path setup). They run on the background executor; results come
   back as state updates.
6. **Client state survives view churn.** The roster persists to
   `members.json` so startup renders the device list instantly; presence
   ages forward between updates from the client instead of flashing live
   members offline.
7. **GitHub pushes go over SSH** (`git@github.com:...`), not HTTPS.

## Layout

- `src/main.rs`: GPUI bootstrap, window options, tray lifecycle hookup.
  `APP_NAME` ("Noscat") is the name people see: window titles, tray,
  notifications, the launcher entry. `APP_ID` (`noscat-desktop`) is every
  window's Wayland app id and the desktop entry's name
  (`assets/noscat-desktop.desktop`), so docks match windows to it. The
  command, crates, data folders and keyring attributes stay lowercase.
- `src/app.rs`: the root view: the sidebar (header: the noscat mark in
  a ring coloured by the connection, green / amber connecting / red
  offline, with "Connected N of M" from `Session::reach`, other devices
  only, as its tooltip, beside the mesh name from `Client::mesh_name`,
  cached in `Settings::mesh_name` so it shows offline, falling back to the
  device name; clicking it opens Settings. Then the pages with count
  badges for unread chats and join requests, and pinned to the bottom
  Invite a device (`devices::open_pairing_dialog`) and Settings; offline,
  only Settings), a 56 px page header per page (title, plus the page's
  actions live in the pages' own sections), the
  error strip (full text on hover, plus the `ErrorAction` that fixes it:
  Connect or Open Settings), the active tab's view, and the shortcuts
  (Ctrl+1..6 tabs, Escape closes the conversation or the Devices
  editors). It drains `Session::toasts` into window notifications, all bottom
  right (set in `apply_theme`, 72 px up to clear the error strip and the
  chat input): `Toast::Done` confirms an instant action (clipboard shared,
  device invited) and hides itself; `Toast::SendFailed` stays with Try
  again. A send in progress is not a toast: `views/send_status.rs` shows
  it under the device's row and above its conversation's input
  ("Sending photo.jpg · 42%", then "Sent photo.jpg" for
  `SENT_SHOWN_MS`).
- `src/palette.rs`: the fixed status colors (presence, delivery, the blue
  of sent bubbles and badges, which `apply_theme` also makes the theme's
  primary, button and ring colour through `Theme::update` (`switch` is the
  off track, so it stays grey); a
  direct field write skips the component token layer and buttons stay
  white) and per-device avatar colors (hashed from the device ID; no reds
  or pinks). Views use these, never `rgb(...)` literals.
- `src/ui.rs`: the shared type scale and pieces: `page_title` (18
  semibold), `section_label` (12 semibold muted, upper case), `name`
  (medium), `empty_state` (icon, title, hint, optional action), `card`,
  `card_frame` and `row` (the cards of Settings, Services and Join), and
  `logo` (`assets/noscat-round.svg`: the mark on a circle, as both apps
  show it; `assets/noscat.svg`, the rounded square, is the launcher icon).
- `src/state.rs`: the `Session` entity: client lifetime, event pump, roster
  cache (synced from the client on mesh events, when listening starts and
  every 2 minutes; presence refreshed every 30 seconds), chat history, unread
  counts, transfer state, forwards. One teardown, `go_offline`: the client
  is dropped on the background executor (its drop shuts the device down
  and waits seconds), and everything tied to that client ends with it. A
  `generation` counter drops what an older client still sends (events,
  results of calls on it): each client numbers transfers, forwards and
  terminal sessions from 1. `on_client` runs a client call off the main thread and applies its result only for the same client. Events change state in `apply_event`, a pure function that returns the `Effect`s `handle_event` then carries out (sync, notify, clipboard), so its rules are unit tested. Files are written by a saver every second,
  off the UI thread (`state/store.rs`: sealed with the storage key,
  atomic, owner-only; a file that does not load is kept as `.bad`; a
  sealed one the keyring cannot open is `Locked`, left alone and never
  written over). `store::Writer` orders the writes: the quit flush and
  the saver never put an older batch over a newer one, and Forget's
  deletes come after any write under way. `cfg(freedesktop)` (build.rs)
  is Linux and the BSDs: the tray and the keyring.
- `src/mesh.rs`: `create`/`prepare`/`join`/`device_npub`/`members_of`, blocking
  helpers over `noscat_client::Client`: they use the app's running client for
  the mesh directory, or run the device for the call (one device per
  directory; `Client::start` locks it). Call from the background executor
  only.
- `src/state/relays.rs`: how the mesh's devices find each other (0.11.0): `RelayState`, the texts for the Relays row (before the switch), Fallback relay and STUN rows (after it, only while some are left) and for a reachable computer's state ("not confirmed yet" until `Member.reached`), the setup steps with this computer's addresses, and turning the old relays off. Read again on every `Roster`. The switch to built-in relays happens by itself and shows no message (a decision, not an omission).
- `src/paths.rs`: XDG data locations (device dir `device/` with the
  identity, `members.json`, settings, inbox) and load/store helpers.
- `src/views/`: `join` (a computer in no mesh picks Create a mesh or Join a mesh and sees only that one's steps, with Back; joining: step 1 paste the inviting device's pairing code or
  npub, step 2 wait for approval with a countdown and the pairing code (`pairing_code`) to
  compare with the other screen; this device's QR sits under "Inviting from the noscat CLI
  instead?"; a device with a mesh sees Offline with Connect),
  `devices` (sections THIS COMPUTER and OTHER DEVICES; this computer's
  row: Rename, Settings with the name focused (`Session::focus_name`);
  Offer a service, the Services tab. Under each device, its services (a
  link to the Services tab). Other rows: Chat, Send a file, Share my
  clipboard (previews the text before sending) and, on devices that offer
  one, Open a terminal, always visible and on right-click; alone in the mesh, an empty state with
  Invite a device. `open_pairing_dialog` is the shared Invite dialog),
  `chat` (day dividers, messages from one sender within 5 minutes
  grouped, a hover delete icon beside each bubble; a GPUI `list`, so only the messages on screen are laid out, and a change splices in only the items whose fingerprint changed), `files` (file-type
  icons; clicking an inbox file opens it; Show in folder over the
  freedesktop FileManager1 interface and Delete as icon buttons; transfer
  state as an icon plus a word; speed and time left on active transfers),
  `services` (sections that carry their own actions, rows in cards with
  icon actions and a status ring around the icon: This computer, saved
  services with Add service (Where: this computer, or a device on the network at a private address checked with `check_lan_host`; who may use it) and remove with Undo, the ring green while
  something listens on the port (`Session::live_ports`; a LAN service is not probed, its ring stays neutral and Open goes to its address); In the mesh, a
  card per member, Copy and Open for web services, Forward for TCP ones,
  the ring green online and grey offline, a LAN service (port 0) "on its network"; forwards open services by name (`forward_service`); Port forwards, the running ones,
  shown only while any run: a forward starts from a service's Forward,
  nowhere else, its local port starting as the service's, above 1024),
  `settings` (cards: This computer (name with Saved feedback, Show pairing
  code), Network (reachability, port, device keys, and only with something to act on the relays and the mesh's STUN servers as a
  comma-separated `ip:port` field), Access (one summary line and Open Access), Appearance, Storage
  (folders with Open, paths shortened in the middle), Danger zone
  (Disconnect, Forget mesh)). The join view's offline screen shows
  "Connecting to {mesh}..." with a spinner while the client starts.
  Forget is `Session::forget`: `mesh::leave` (30 s; with built-in relays it fails when no other member can be reached),
  drop the client, `mesh::wipe` once `Client::running` is gone. If
  leaving fails, nothing is deleted and Settings also offers Forget anyway (`forget_failed`), which deletes without leaving.
- `scripts/run.sh`: runs the built binary in the dev image, for hosts
  missing a runtime library: Wayland socket, session bus, GPU, fonts, host
  networking, and the real data dir and Downloads. The default (Wayland
  only, no `x11` feature) build also runs directly on this host; the `x11`
  feature needs libxkbcommon-x11, which the host lacks.
- `src/clipboard.rs`: puts a member's shared clipboard on this computer's. On Wayland it uses the data-control protocol (`wl-clipboard-rs`, as `wl-copy` does), since the compositor ignores the toolkit's clipboard from an unfocused window or one in the tray; without that protocol (GNOME, X11, other platforms) it uses GPUI's clipboard.
- `src/tray.rs`: StatusNotifier tray (Linux first): show/hide window, quit.
  The node keeps running when the window closes, like Android's foreground
  service. `tray::set_hosting` turns the icon amber while a member has a
  terminal open here or watches the screen (then its menu also has Stop). Show goes through `views::show_main_window`, which
  finds the main window by `Session::main_window` (terminal windows are
  windows too) or reopens it.
- `src/views/terminal.rs`: the terminal window on a member (0.6). The
  member runs the shell; this side keeps an `alacritty_terminal::Term`
  (grid, escapes, scrollback; Apache 2.0, as Zed uses it), feeds it
  `Event::TerminalOutput`, writes its `PtyWrite` replies back, and paints
  rows with `shape_line` in a `canvas` (Tomorrow Night palette, xterm 256
  colours). `key_bytes` turns GPUI keystrokes into xterm bytes (app cursor
  mode, modifiers); Ctrl+Shift+V pastes (bracketed when asked). Selection
  is the `Term`'s own (`Selection`: drag, double click Semantic, triple
  click Lines, Shift+click extends; `cell_at` maps the pointer to a cell),
  drawn as inverted cells in `snapshot`; Ctrl+Shift+C copies, mouse up
  sets the primary selection and a middle click pastes it (Linux). Escape
  arrives as the app's `Dismiss` action and is sent as ESC. The session
  starts on the first render, once the grid size is known; resizes follow
  the window. Dropping the view drops the `TerminalHandle`, which ends the
  session. Overlays: "Opening a terminal on X", "Waiting for X to
  approve", and the end text with Close.
- `src/screen/` and `native/` (0.12.0): sharing this computer's screen, Linux only (`screen_none.rs` elsewhere). `mod.rs`: `choose` (the desktop portal's prompt, run when the user turns sharing on, never first at a session, since nobody may be at the computer), `Host` (the client's `ScreenHost`) and the session loop: the newest picture waits while the viewer is behind or the rate limit holds, those between are skipped, and a still picture is sent again a few times to sharpen it. `video.rs`: conversion (BT.601), scaling down, the encoder and its bitrate (`Rate`). `native/capture.c`: PipeWire, loaded with `dlopen` when first needed so the app starts without it; it must build with 0.3.48's headers (Ubuntu 22.04, where releases are built) and Alpine's. `native/encode.c`: libvpx, which `build.rs` builds from source with only the VP8 encoder (needs make, perl, nasm). `input.rs`: control, through the virtual pointer and keyboard protocols (niri, wlroots, Hyprland; `takes_input` is false elsewhere, and the Access row for it is hidden; GNOME and KDE need the RemoteDesktop portal, not done), on a thread that takes the session's events first, since the encoding one would hold them up. Text uses the layout's own keys, and a keymap made for the characters it lacks. `uinput.rs`: keys, and text typed with Ctrl, Alt or Super held, come from a keyboard made in the kernel where `/dev/uinput` is writable, since niri checks its own shortcuts only for such (Smithay hands a virtual keyboard's keys straight to the focused window). Its ignored test acts for real: run it only in a throwaway desktop (headless Sway in a container, without `/dev/uinput`, which is the whole computer's), never in the user's. The portal's restore token (`Settings::screen_token`) is good for one session, and each session saves the next.
- `src/views/access.rs`: the Access page (0.10.0), tabs in `ControlState::page` (`AccessPage`): Devices (a list with a summary each; the chosen device, `ControlState::selected`, has its Block switch, its group rules with the rest greyed while blocked, and a checkbox per service read from the service's rule, editable only for chosen devices: a device's page never changes a service's rule), Services (Everyone, Chosen devices with a toggle per device, Nobody), Activity (waiting asks with their answers, open streams with Disconnect and hosted terminals with End, refusals with Open rules and Clear, ended terminal sessions) and Defaults (the group rules for devices without their own; a change that affects any device names them in a confirmation, and Allow for the terminal warns). While sharing the screen is off, its row says so and has Turn on sharing in place of the rule (`rule_control`): the rule alone shares nothing. `Session::open_access(page, device)` opens it from the Services rows, the Devices menu and Settings.
- `src/state/control.rs`: `ControlState` on the session: terminal windows
  by session id (output or exit that beats the start result is held and
  replayed), access asks (`AccessRequest` raises the main window; the
  shell's strip answers with `answer_access`), hosted sessions (the shell's
  strip with End, `end_hosted`), the member watching the screen (`watching`, the strip with Stop, a notification at each start; `set_share_screen` turns sharing on and off), refusals per member (the Devices button
  dims), and the rules, custom set, blocks, service rules, refusals, open streams and STUN list (`refresh_access`; `refresh_activity` for the last two, on `AccessRefused` and an answered ask). `after_start` turns access prompts on: this app
  answers asks, so a member's control can ask instead of being refused.
  Every client call here runs on the background executor.
- `src/state/suggest.rs`: `SuggestState` (0.10.0): this computer's
  suggestions (`suggest_services`, refreshed while Services shows in an
  open window), the network's (`look_on_network`, on request), the
  dev-server toast (a watch that skips while the window is closed) and
  `Settings::never_suggest` (Don't ask again, kept in `settings.json`).
  `control_stopped` resets the look in progress, so it never sticks.
- `src/state/shared.rs`: shared names (0.10.0): `SharedRow` (name, URL,
  the host serving it now), `save_shared` (a rename saves the new name and
  removes the old in one client call, and always answers the form) and
  `remove_shared`. The Services page's Shared names section and form
  (`shared_section`, `shared_form_view`) list hosts no member offers now
  as "(not offered now)", so they can be taken out, and refuse a name
  another shared name has.

## Runtime behavior the app must handle (mirrors the Android phase-1 list)

- Members advertise inside the group every two minutes; a member is online
  while its latest advert is under ten minutes old. The running client
  follows the group live, so the roster comes from `Client::members` and
  updates on `Roster`/`MemberSeen` events; presence ages forward between
  them.
- Connections drop on network change (`Event::TunnelClosed`) and come back
  on the next use. The client watches this machine's addresses itself
  since 0.11.0; the app does nothing on a network change. noscat also retries a failed chat send once on a fresh
  connection.
- Joining: the join screen runs `mesh::join`, which sends the named member a
  join request and waits for the invitation (accepted from that member
  only). The temporary device it runs is dropped before `start_node`, which
  frees the directory. A pairing code with `?relay=` (a private mesh) joins
  through those relays alone: `mesh::join` starts the device with them as
  `ClientConfig::join_relays`, so nothing of it (not even its key package)
  reaches the public relays. Inviting is approving a join request (see
  below).
- Creating a mesh (0.11.1): `mesh::create` starts the device for the call with no outside relays and `Session::mesh_created` brings the node up on the Devices page. The mesh is there even if that start fails, so `in_mesh` is set first and the screen then offers Connect, never a second mesh.
- File transfers complete asynchronously: `send_file` returns the
  transfer id at once; `TransferStarted`, `TransferProgress` (both
  directions) and the outcome arrive as events carrying that id, and
  `Session` matches them by id only against this run's (`live`) entries,
  since ids restart with each client. Inbound files land in the inbox
  automatically (node mode receives them).
- A rename in Settings goes to the running client (`set_device_name`,
  blocking, so on the background executor) and members see it within
  seconds; `MemberSeen` carries each member's current name and updates
  the roster at once.
- Join requests (`Event::JoinRequest`) wait in `Session::join_requests`
  and show on the Devices page with the pairing code the asker's screen
  shows too (`JoinRequest.code`; the short ID when there is none); Approve invites
  on the background executor. A desktop notification goes out for each
  new request, for chat messages not on screen in a focused window, and
  for files received while the window is unfocused (`notify-rust`, off the
  UI thread).
- Chats persist in `chats.json` (500 per conversation); Forget deletes it.
- Settings > Reachable from the internet (`Settings::reachable`) starts the
  client with `reachable: Some(None)` (public address by STUN) on the fixed
  UDP port 41641; toggling it restarts a running device in the same mode
  (`Session::set_reachable`). The app cannot check the router forward.
- Presence dots (`DeviceEntry::presence`): green = `connected` (a direct
  link or live connection, from the client's `Member.connected`; never
  saved), amber = advert fresh but no connection ("online, can't
  connect"), grey = offline. `Session::presence_of` reads amber as
  `Presence::Connecting` ("connecting...", grey) for `CONNECT_GRACE`
  (45 s) after the client starts, since the first dial round is still
  running. The client re-dials online members every
  30 s while running (backing off to 10 minutes for one it cannot reach)
  and emits `Roster` on every connection change.
- `keystore::init` runs first in `main`: a 32-byte storage key from the
  Secret Service keyring (created there on first use) goes to
  `noscat_client::set_storage_key`, sealing `identity.nsec`,
  `mesh-state.json`, `mesh-history.json`, `access.json`, `services.json`,
  `url-names.json`, `shared-services.json` and `activity.json`; plain
  files migrate. No keyring: plain files, as
  before. Sealed files whose key cannot be read: the key is never
  replaced, the device refuses to start, Settings says why. Settings >
  Network > Device keys shows which.
- Chat is asynchronous: the optimistic bubble is marked delivered on
  `ChatDelivered` (the member acknowledged it), and failure surfaces as
  `ChatFailed`. A failed message offers Try again (the failed bubble goes,
  the text is sent as a new message) and Delete; any message can be
  deleted (hover icon). Nothing is resent automatically: the member may have it.
- Order: the device list keeps noscat's members() order (this device,
  then by name, then unnamed; presence never reorders). The chat list
  shows every member, latest conversation first, then device order.
- `Event::Stopped` means a part of the running device died (the services
  proxy, stdio); the UI surfaces it. The device itself keeps running.
- Services (0.8.0) need no mode: `up` serves this computer's saved
  services and starts the client's `*.localhost` proxy, and adding or
  removing one is a client call (`Session::add_service`,
  `remove_service`), no restart. `Session::services` and `mesh_services`
  are refreshed after a start and on `Event::ServicesChanged`. There is no
  expose mode any more (it was `RunMode::Expose`, a bridge to one local
  service). A restart (reachable toggled) goes through
  `Session::restart`, which sets `restarting` so the shell keeps the tabs
  instead of flashing the connect screen.
- Files dropped on a device row (Devices) or an open conversation (Chat)
  are sent to that device (`ExternalPaths`).

## Conventions

- The product's name is **Noscat**: in UI text, launcher entries,
  notifications and prose in docs. `noscat` stays lowercase where it is an
  identifier: the command (`noscat up`), crates, packages, app ids, data
  folders, the `noscat:` pairing scheme, and code formatting in docs.
- Single binary crate, edition 2024, MIT.
- CI runs `cargo fmt --check` (`rustfmt.toml`: width 120), `cargo clippy --all-targets -- -D warnings` and `cargo test`; run all three in the container before committing (`rustup component add rustfmt clippy` first).
- Commit messages: imperative, no em dashes.
- Keep dependency count small and pinned by the lockfile so builds are
  reproducible from a clean checkout.
- When noscat releases, bump `noscat-client`/`noscat-core` together (they
  version-lock in the upstream workspace).
- Work on `main`; commit and push there. Tag `vX.Y.Z` only when the user
  calls a release complete: a `v*` tag push runs the release workflow
  (both Linux binaries, notes generated from the commits).
- Packages: after the release job, `packages.yml` attaches a deb and an rpm (nfpm, `packaging/nfpm.yaml`, around the x11 binary taken from the release's own tarball, so they run exactly what was released) and an Alpine apk (`packaging/build-apk.sh` builds the tag's source on Alpine, since Alpine is musl). The build signs with a throwaway key and never sees the real one, since it runs every dependency's build script; `packaging/sign-apk.sh`, in a fresh container with the packaging folder read-only, swaps in the signature of the `APK_SIGN_PRIVATE_KEY` secret (the private half of `packaging/apk/noscat-desktop.rsa.pub`, the only secret the release passes to `packages.yml`) and checks it with `apk verify`. Never replace that key casually, since people trust it once. rustup-init and the Rust version are pinned in `build-apk.sh`. To add packages to an existing release, run `gh workflow run packages.yml -f tag=vX.Y.Z` from `main`. Runtime libraries the binary loads itself (Wayland, EGL, Vulkan) and the DejaVu fonts are declared by hand in both files: a new library the app loads must be added there too.
