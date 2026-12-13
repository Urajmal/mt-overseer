# MT Overseer: project notes for Claude

A Windows desktop app (Rust + egui/eframe 0.38) for managing MikroTik RouterOS devices for many clients.
Repo: github.com/Urajmal/mt-overseer (private), branch `main`. The user has a limited token budget, so keep replies short and do one feature per session.

## Owner's setup
- Mixed **RouterOS v6 and v7**.
- Some routers are behind the user's MikroTik WireGuard hub (192.168.2.x), reached with plain HTTP/API through the tunnel.
- Many routers have a **public IP**. Winbox 8291 is allowed only from the user's IP. For the app they use HTTPS (www-ssl) or API-SSL, also limited to that IP.
- Newer RouterOS 7 renamed the `/ip service` setting `address` to `available-from`; handle both.
- RouterOS signs a `tls-server` certificate only with a CA: create a local CA first, then sign the server certificate with `ca=`.

## Architecture (src/)
- `main.rs`: window setup.
- `app.rs`: all UI. Clients panel on the left (`egui::Panel::left`), devices on the right with **Overview** and **WiFi** tabs; dialogs for device edit, WiFi bulk change, rename and confirm. UI events become an `Action` enum, applied after drawing. Router work runs in threads via `OverseerApp::run()`, and results come back as `Msg` over an mpsc channel.
- `routeros.rs`: `RouterOs` client. A single `call(method, path, body)` API in REST style works over **both transports**:
  - REST (`/rest/...`, v7) via reqwest blocking + native-tls (schannel). Self-signed certificates are accepted.
  - Binary API (8728 / API-SSL 8729, v6 + v7) via `api.rs`. GET → `print`, PATCH `menu/*id` → `set`, POST `menu/cmd` → command. `!trap` maps to status 400.
  - `list_optional()` returns `None` when a menu or package doesn't exist.
  - It contains: `info()`, WiFi (`wifi_interfaces`, `apply_wifi`: both the new `/interface/wifi` and legacy `/interface/wireless` packages, with legacy passkeys in security profiles), `switch_to_secure()` (CA + certificate + www-ssl/api-ssl, then reconnects and verifies), `check_updates()`, `install_update()` (download, polls status until "Downloaded", then reboot; refuses a major version change) and `upgrade_firmware()` (`/system/routerboard/upgrade` + reboot). `reboot()` ignores errors because the connection drops.
- `api.rs`: RouterOS API protocol (length-prefixed words, login including the pre-6.43 MD5 challenge). Has a fake-router unit test.
- `model.rs`: `Store` of `Client { devices: Vec<Device> }`, saved as JSON in `%APPDATA%\mt-overseer\clients.json` (atomic write). `Device` has `https` + `api` flags (`Proto`), an optional `port` and a free-text `connection` label. New fields need `#[serde(default)]`.
- `secrets.rs`: device passwords in Windows Credential Manager (keyring v3); never in JSON.
- `log.rs`: persistent activity log (status messages, tests, update checks, WiFi changes).

## egui 0.38 notes (the API changed recently)
- `eframe::App::ui(&mut self, ui, frame)` replaces `update`. Panels are `egui::Panel::left/right/top/bottom(...).show(root_ui, ..)`, and side width is set with `default_size`/`size_range`.
- Close menus with `ui.close()`.
- In a side panel, don't use a bare `ui.with_layout(right_to_left)`: it takes the full height. Use `allocate_ui_with_layout(vec2(w, row_h), ...)`. Never size a widget wider than `available_width()`, or the panel grows on every frame.

## Build / run / ship
- Tools: `%USERPROFILE%\.cargo\bin` (may not be on PATH in the shell; prefix it), Git at `C:\Program Files\Git\cmd`, `gh` at `C:\Program Files\GitHub CLI\gh.exe`. Python is not installed.
- `cargo test` (9 tests), then `cargo build --release` → `target\release\mt-overseer.exe`, the file the user runs.
- Before rebuilding, the running exe must be closed (`taskkill /IM mt-overseer.exe /F`); tell the user it was closed.
- Commits: author Urajmal with the GitHub noreply email (set in repo config); end messages with the Co-Authored-By line. Push to `origin main` after each finished feature.

## Status
Done: clients/devices, connection test, v6 + v7 (REST/API), WiFi tab (read + bulk change), connection label, Overview per-device "Connect" button (Test all / Test selected at the top), Enable HTTPS/API-SSL button, Updates window (check; cache in `updates.json`; per-device Install (download + reboot, same major only) and Firmware (upgrade + reboot) buttons with confirm; RSC (`/export file=`) and BACKUP (`/system/backup/save`) buttons save `identity-YYYYMMDD-HHMM` (PC local time) in the router's Files, under `flash/` when present, then download it to `Documents\MT Overseer Backups\<client>\` via `/file/read` (7.13+ only, size-checked; no FTP); a Backup column shows a green tick for the last downloaded `.backup` (stored in `updates.json`)), Log window (lined Date | Time | Message table with filter; status-bar Log button or click the message; last 1000 lines in `%APPDATA%\mt-overseer\log.txt`).

Next (agreed plan):
1. ~~**Updates window**~~ (done), checking only: one table of all devices from all clients with installed vs latest RouterOS (`/system/package/update/check-for-updates`, plus a fallback of fetching MikroTik's newest-version files per channel from the PC), RouterBOARD firmware (`/system/routerboard`), status colors, filters, parallel checks (~10 at a time), cached results with "last checked".
2. **Updating:** ~~update now + firmware upgrade per device~~ (done, buttons in the Updates window; not yet tested on a real router). Still to do: backup before updating, download + scheduled reboot, bulk updates in a safe order. Back up first, update one test device first, update devices behind the WireGuard hub before the hub, never auto-upgrade v6 → v7.
3. Later: NTP client, Cloud (enable + show DDNS name), IP services on/off (Telnet, SSH, …).
