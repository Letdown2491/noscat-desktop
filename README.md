# Noscat for desktop

The Linux desktop app for [Noscat](https://github.com/Letdown2491/noscat),
which joins your devices into one private, end-to-end encrypted mesh with
no account and no root. With it you can:

- chat, send files (drag and drop works) and share your clipboard,
- open other devices' web services in your browser, and forward their
  other ports,
- offer this computer's own services to your devices by name,
- open terminals on your other computers, and host them here, with a rule
  for each device about what it may do,
- see and control the screen of a phone or another computer, and share this
  one's (Wayland),
- keep it all running from the tray when the window is closed.

<p align="center">
  <img src="docs/devices.png" alt="The Devices page: this computer, then the other devices in the mesh, each with Chat, Send a file and Share my clipboard, and Open a terminal where a device offers one">
</p>
<p align="center">
  <img src="docs/chat.png" width="49%" alt="The Chat page: the devices on the left and a conversation with a phone on the right">
  <img src="docs/services.png" width="49%" alt="The Services page before any are added: this computer's services with Add service, then the mesh's">
</p>

Status: early development. Version 0.12.0 runs Noscat 0.12.0.

## Install

Download the package for your system from the [latest release](https://github.com/Letdown2491/noscat-desktop/releases/latest), then install it with your package manager. The packages are for x86_64 and work in both Wayland and Xorg sessions; your package manager installs the libraries they need.

| System | Package | Install command |
|---|---|---|
| Debian 12 or newer, Ubuntu 22.04 or newer | `noscat-desktop_<version>_amd64.deb` | `sudo apt install ./noscat-desktop_<version>_amd64.deb` |
| Fedora | `noscat-desktop-<version>-1.x86_64.rpm` | `sudo dnf install ./noscat-desktop-<version>-1.x86_64.rpm` |
| Fedora Atomic (Silverblue, Kinoite) | the same rpm | `rpm-ostree install ./noscat-desktop-<version>-1.x86_64.rpm`, then restart |
| openSUSE | the same rpm | `sudo zypper install --allow-unsigned-rpm ./noscat-desktop-<version>-1.x86_64.rpm` |
| Alpine | `noscat-desktop-<version>-r0-x86_64.apk` | see below |

The Alpine package is signed. As root, trust its key once, then install it:

```
wget -O /etc/apk/keys/noscat-desktop.rsa.pub https://github.com/Letdown2491/noscat-desktop/releases/latest/download/noscat-desktop.rsa.pub
apk add ./noscat-desktop-<version>-r0-x86_64.apk
```

If you installed Noscat from a release archive before, remove that copy first: `rm -f ~/.local/bin/noscat-desktop ~/.local/share/applications/noscat-desktop.desktop ~/.local/share/icons/hicolor/scalable/apps/noscat-desktop.svg`. Its launcher entry would otherwise hide the package's. Your device and mesh stay as they are.

### Other distributions

Each release also has two archives: `noscat-desktop-...` for Wayland, and `noscat-desktop-x11-...` for Xorg, which also needs libxkbcommon-x11. For the Wayland build, in the folder you downloaded it to:

```
mkdir noscat-desktop
tar -xzf noscat-desktop-v*-x86_64-linux.tar.gz -C noscat-desktop
cd noscat-desktop
install -Dm755 noscat-desktop ~/.local/bin/noscat-desktop
install -Dm644 noscat.svg ~/.local/share/icons/hicolor/scalable/apps/noscat-desktop.svg
mkdir -p ~/.local/share/applications
sed "s|^Exec=.*|Exec=$HOME/.local/bin/noscat-desktop|" noscat-desktop.desktop \
  > ~/.local/share/applications/noscat-desktop.desktop
```

Noscat is now in your app launcher. For the Xorg build, the archive and the program in it are named `noscat-desktop-x11`; use that name in the `tar` line and as the first file in the first `install` line. To build it yourself, see [Building](#building).

## Creating a mesh

On your first device, press **Create a mesh**, give it a name and press **Create**. That is all: there is no account and no server. The Devices page then offers **Invite a device**, which shows the pairing code your phone scans and other computers paste.

## Joining a mesh

Press **Join a mesh**, then:

1. On a device in the mesh, show its pairing code: **Invite a device** in the apps, or `noscat mesh qr` on a CLI device.
2. Paste the whole code into the app's join screen and press **Request to join** (or Enter). The app asks that device to let it in, shows a short code such as `QQG6-HG29`, and waits up to two minutes, with a countdown; if time runs out, **Keep waiting** asks again.
3. On that device, check that the request shows the same short code, then approve it: Approve on the apps' Devices tab; on a CLI running `noscat up` in a terminal, type the `invite npub1...` line it prints; on a CLI running as a service, run `noscat mesh requests` and answer y. The app connects by itself.

Once this computer is in the mesh, it approves join requests too: a device that pastes or scans this computer's code shows up on the Devices tab with Approve and Decline. Approve it only if both screens show the same short code.

For devices on different networks to connect, one member must be reachable from the internet (Settings > Reachable from the internet, or a server running `noscat up --reachable`); on one LAN, devices find each other directly.

## Relays

Since 0.11.0 the mesh's devices are its relays, so it needs no other server and there is nothing to set up. A mesh made before 0.11.0 switches by itself once every device is updated and one that the internet can reach is confirmed; until then Settings > Network says which devices it waits for. Keep your own noscat-relay running until then. After the switch it shows there as a **Fallback relay**, asked only when none of your devices answers, and **Remove** stops using it for good. A device on an older version cannot join any more: update it first.

## Devices and chat

The sidebar's header names the mesh; the ring around the Noscat mark is the
connection (green connected, amber connecting, red offline; hover it for
how many devices are connected). **Invite a device**, at the bottom of the
sidebar, shows this computer's pairing code as a QR, with Copy.

The Devices page lists **This computer** (with **Rename** and **Offer a
service**) and then **Other devices** by name; being online never moves a
device. Another device's row has Chat, Send a file and
Share my clipboard (which shows what is on the clipboard before sending it),
and, on devices that offer one, Open a terminal; all also on right-click. Drop files on a device's row to send them to
it; the row shows the send's progress and then "Sent". A send that fails
shows a message at the bottom of the window with **Try again**. The Chat
tab shows every member on the left, latest conversation first, and the open
conversation on the right, with a divider for each day and messages from one
sender grouped; it follows new messages unless you scrolled up
to read, and files dropped on it go to that device.
A message the other device never acknowledged is marked "not delivered"
with **Try again** (sends the text again as a new message) and **Delete**;
hovering over any message shows a delete button beside it. Nothing is resent automatically,
since the other device may have received it. When this computer's network
changes (Wi-Fi to Ethernet, a hotspot, a VPN), the app notices within a few
seconds and tells Noscat, so connections recover quickly.

## Terminals, screens and access

**Open a terminal** on a device's row opens a window titled with the
device's name, running its user's shell on that device. The device may ask
its owner first ("Waiting for ... to approve"). Closing the window ends the
session. If a device refused, its terminal button dims and says why.

When another device asks for a terminal on this computer, a strip across
the top of the window (brought forward, or reopened from the tray) asks
**Allow once**, **Always allow** or **Deny**; unanswered, it is refused
after a minute. While a device has a terminal open here, a strip names it
with **End**, and the tray icon turns amber.

**See its screen** (the screen button on a device's row) opens a window with the live screen of a device that shares it: a phone with **Share this phone's screen** on, or another computer with **Share this screen**. That device may ask its owner first; a phone asks every time. **Take control** asks for its mouse and keyboard, or for taps and typing on a phone. While you have control, what you type in the window goes to that device, Escape included, and **Just watch** gives control back. Closing the window ends the session. While the two devices can't connect directly, the bar says **Through** and the name of the device that passes the session on; it can't see the picture, but all of the session's data goes through it, up to 4.4 GB an hour in our tests with everything on the screen moving.

**Share this screen** (Settings, Linux) lets your other devices ask to see this computer's screen. It is off until you turn it on, and your desktop then asks which screen to share. A device that wants to look asks first, in the same strip as a terminal does; under Access you can let a chosen device look without asking, but never every device at once. While one is watching, a strip names it with **Stop**, the tray icon turns amber, and a notification tells you when it starts. One device can watch at a time. On niri, Sway, Hyprland and other desktops with virtual mouse and keyboard support, a watching device can also ask to control the screen. That is a permission of its own, asked separately (**Control this screen** under Access, shown while sharing is on), because a device in control can do anything you can. The strip says when one is, with **Stop control**. On niri, its own shortcuts (Super and a key) work from the other device only if your user may write to `/dev/uinput`, as some distributions set up for game controllers. On GNOME and KDE devices can only look, for now. Sharing needs PipeWire and a desktop portal, which nearly every Wayland desktop has.

The **Access** page (in the sidebar, with a badge while a request waits) decides who may do what to this computer, in four tabs. **Devices** lists the other devices with a summary each; choose one to set what it may do (send things, open a terminal, see this screen, control it, use services; allow, ask or block), which of this computer's services it may use, and **Block**, which refuses everything from it without removing it from the mesh and keeps its rules for when you unblock it. **Use the defaults** drops a device's own rules. **Services** sets who may use each service: everyone, chosen devices or nobody. **Activity** lists waiting requests, what is open now (with Disconnect or End) and what was refused in the last 7 days. **Defaults** sets the rules for devices without their own, and names the devices a change affects before making it. Allowing a terminal warns first: a device with one can do anything you can here. The rules stay on this computer; no other device sees them. Settings shows a one-line summary with **Open Access**, and a device's menu on the Devices page has **Access for this device** and **Block**.

## Presence

Each device's dot says whether data can reach it: **green**, connected now;
**amber**, it is online (its announcements arrive) but nothing can connect to
it, usually because it is on another network and no member is reachable
(hover the line for what to do); **grey**, offline. For the first 45 seconds
after connecting, devices still being reached read "connecting..." in grey
rather than amber.

## Disconnect and Forget

Both sit in the Danger zone at the bottom of Settings (whose other cards are
This computer, Network, Access, Appearance and Storage). **Disconnect**
takes this computer offline but keeps it in the mesh; connect again from the
start screen. **Forget mesh** (after a confirmation) asks the other
members to remove it, then deletes its identity and mesh data here (received
files stay); to come back, join again as a new device. If no other device can be reached, nothing is deleted, and Settings also offers **Forget anyway**: the others then list this computer until you remove it on one of them.

## Services

**This computer** lists the services this computer offers the mesh: a port
on this computer with a name (`grafana` on port 3000), web or TCP. **Add
service** names one and who may use it (chosen devices to start with, everyone or nobody). It can also be a device on your network, such as a printer or a NAS, at its address and port: a private IP address only (`192.168.x`, `10.x`, `172.16` to `172.31`, `169.254.x` or IPv6 `fc00::/7`), never a name, so DNS cannot redirect it. Members reach it through this computer, and the device sees this computer's address, not theirs, so reserve its address on your router; the trash icon stops offering it (with Undo, which brings its rule back too). They are served whenever Noscat is connected; each row says who may use it, and its shield icon opens the Access page's Services tab. The ring around a service's icon is green while something
listens on its port and amber while nothing does (members would get an
error page).

**In the mesh** has a card per device with its services (also listed under
each device on the Devices page); the ring is green while the device is
online and grey while it is offline. A web service has **Copy address** and
**Open**, which opens it in the browser at an address like
`http://grafana.home-server.localhost:7080` (Noscat serves those addresses on
this computer while it is connected; the browser sends `*.localhost` here by
itself). A TCP service (SSH, a database) has **Forward**. A device's services on its network show as "on its network"; they open the same way, and members on Noscat before 0.10.0 do not see them.

**Suggested** lists programs on this computer that could be shared, named by program or port (PostgreSQL, a Vite dev server, "Unknown service on port 8123"). **Share...** opens Add service filled in, for chosen devices; nothing is shared until you add it. **Not now** hides one until Noscat restarts, and **Don't ask again** for good. Noscat reads the system's list of listening ports and never contacts one; its own ports, admin APIs (Docker, Caddy) and debugging ports are never suggested, and services that often have no login (Redis, MongoDB, Ollama) carry a warning. **Show system services** adds the rest, and **Look on the network** adds what devices on your network announce, such as printers, to offer as services on the network. While Noscat is open, a dev server that starts is offered once.

**Shared names** give one name to a web app several devices run, such as a photo library on two servers: `http://photos.shared.localhost:7080` opens the first device that answers, chosen in order in **New shared name**, and stays with it until it cannot be reached, then moves to the next and stays there. The devices share no data, so moving may need a new sign-in, and each of them can receive the site's login cookies: choose only devices you trust with that login. The name stays on this computer.

A **port forward** makes a port on this computer reach one of a device's
services, for programs other than a browser (`ssh -p 8022 localhost`, a
database client): start one with a service's **Forward**; the port starts
as the service's own (above 1024: 22 becomes 8022). **Port forwards** lists
the running ones, with Copy address and Stop (with Undo).

## Keyboard

Ctrl+1 to Ctrl+6 switch between Devices, Chat, Files, Services, Access and Settings. Escape closes the open conversation, or the clipboard
preview on the Devices page. Enter sends a message, saves the device name,
starts a forward and requests a join.

In a terminal window every key goes to the remote shell, Escape included;
Ctrl+Shift+V pastes and the mouse wheel scrolls back. Drag to select
(double click selects a word, triple click a line, Shift+click extends) and
Ctrl+Shift+C copies; as in other Linux terminals, a selection is also the
primary selection, which a middle click pastes.

## Data locations

Everything lives under the XDG data dir (`~/.local/share/noscat-desktop` on
Linux):

- `device/`: this app's device: `identity.nsec` (its own Noscat identity,
  mode 0600, generated on first run, separate from the CLI's so the desktop
  app is its own device), the mesh state (`mesh-state.json`, its rollback
  history `mesh-history.json`, and `relay-sync.json`), this computer's
  saved services (`services.json`), the URL names the services proxy has
  seen (`url-names.json`, so an old device name redirects for 30 days),
  the shared names (`shared-services.json`), the Activity page's refusals
  (`activity.json`, the last 7 days) and a `lock` file (one running device
  per directory).
  Membership is what lets other devices reach it.
- `members.json`: the cached member list so startup renders instantly.
- `settings.json`: device name and options, including **Reachable from
  the internet** (Settings): this computer becomes the mesh's meeting point
  for devices on other networks, like `noscat up --reachable`. It binds UDP
  41641, which the router must forward to it; a second reachable device
  keeps the others connected while this one is off. Suggestions you answered with Don't ask again are kept
  here too (as program names and, for network devices, their address and
  port), owner-only but not encrypted.
- `device/identity.nsec`, `device/mesh-state.json`,
  `device/mesh-history.json`, `device/access.json`,
  `device/services.json`, `device/url-names.json`,
  `device/shared-services.json` and `device/activity.json` are encrypted with a
  key kept in the desktop keyring (GNOME Keyring, KWallet, KeePassXC);
  without a keyring they stay plain, and Settings says which.
- `device/access.json`: the Access page, the rules for what each device
  may do to this computer (encrypted like the identity when a keyring is
  there). `device/terminal.log`: when each device opened and ended a
  terminal here. `device/screen.log`: each screen session, here or on
  another device: how long it lasted, its route and how much data it took.
- `chats.json`: chat history, the newest 500 messages per conversation.
  Forget mesh deletes it. Like `transfers.json` and `members.json`, it is
  encrypted with the keyring's key when there is one, and owner-only.
  A file that does not load is kept beside it as `<name>.bad`. With the
  keyring locked the encrypted files are left as they are (nothing is
  saved over them that run), and the app says so.
- `transfers.json`: the Files history: the last 100 sends, and the sender
  of each of the last 500 received files. Forget mesh deletes it.
- Inbound files land in `~/Downloads/noscat` (or `inbox/` under the data dir
  when Downloads is unavailable).

## Building

Built with GPUI (through gpui-kit) in pure Rust. It embeds the
`noscat-client` crate directly (from crates.io), so there is no protocol code here. [AGENTS.md](AGENTS.md) describes the code in detail.

Plain cargo works wherever a Rust toolchain exists (on Linux with the
fontconfig, freetype, xkbcommon, xcb, Wayland, Vulkan and PipeWire development
packages installed, and make, perl and nasm for the video encoder):

```
cargo build --release
```

On atomic (bootc) hosts there is no toolchain; build in the container like the
other Noscat projects:

```
podman build -t localhost/noscat-desktop-dev -f containers/noscat-desktop-dev.containerfile containers/
podman run --rm -v noscat-desktop-cargo-home:/usr/local/cargo:z -v "$PWD:/work:Z" \
  -w /work localhost/noscat-desktop-dev sh -c "cargo check"
```

Build the binary the same way with `sh -c "cargo build --release"`.

To try unreleased Noscat changes, in `Cargo.toml`'s `[patch.crates-io]` temporarily point `noscat-client` and `noscat-core` at a Noscat checkout beside this one (`../noscat/crates/...`), and mount it in the container:

```
podman run --rm -v noscat-desktop-cargo-home:/usr/local/cargo:z -v "$PWD:/work:Z" \
  -v "$PWD/../noscat:/noscat:z" -w /work localhost/noscat-desktop-dev sh -c "cargo build --release"
```

## Running

The default build is Wayland only and needs nothing beyond a normal desktop
(libxkbcommon, libxcb, Vulkan), so it runs straight from the build directory:

```
target/release/noscat-desktop
```

Xorg sessions need `cargo build --release --features x11`, which also needs
libxkbcommon-x11 at run time (a Wayland-only machine without it cannot start
that build). Releases ship both: `noscat-desktop` (Wayland) and
`noscat-desktop-x11`. The deb, rpm and Alpine packages hold the x11 build and depend on libxkbcommon-x11.

To install your own build, with an entry in the app launcher:

```
install -Dm755 target/release/noscat-desktop ~/.local/bin/noscat-desktop
install -Dm644 assets/noscat.svg ~/.local/share/icons/hicolor/scalable/apps/noscat-desktop.svg
sed "s|^Exec=.*|Exec=$HOME/.local/bin/noscat-desktop|" assets/noscat-desktop.desktop \
  > ~/.local/share/applications/noscat-desktop.desktop
```

The app prints nothing unless `RUST_LOG` is set: `RUST_LOG=info
noscat-desktop` (or `RUST_LOG=noscat_core=debug` for how a start or a
connection goes) logs the client to the terminal, for diagnosing.

If the host lacks a runtime library, `scripts/run.sh` runs the app inside the
dev image instead (`scripts/run.sh debug` for a debug build). It passes in the
Wayland socket, session bus, GPU and fonts, uses host networking, and keeps app
data in `~/.local/share/noscat-desktop` and received files in
`~/Downloads/noscat` as a native install would. Ctrl+C quits.

## Layout

- `src/state.rs`: the session: owns the running `noscat_client::Client`,
  the event pump into GPUI, the roster cache, chat history, unread counts,
  and transfer state. This is the desktop counterpart of the Android app's
  `ClientHolder`.
- `src/mesh.rs`: mesh helpers (create, prepare, join, members, leave, wipe), the Rust-to-Rust
  counterpart of the upstream `noscat-ffi` crate's `mesh_*` functions.
- `src/views/`: one module per tab: Devices, Chat, Files, Services (this
  computer's services, the mesh's, port forwards), Settings, and the mesh join flow; plus
  the terminal window (`terminal.rs`) and the window for another device's
  screen (`screen.rs`).
- `src/state/control.rs`: terminals, access rules and access asks.
- `src/state/suggest.rs` and `src/state/shared.rs`: the Services page's
  suggestions and shared names.
- `scripts/run.sh`: runs the built app in the dev container, for hosts
  missing a runtime library (see Running).

## License

MIT
