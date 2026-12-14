# MT Overseer: project notes for Claude

A Windows desktop app (Rust + egui/eframe 0.38) for managing MikroTik RouterOS devices for many clients.
Repo: github.com/Urajmal/mt-overseer (**public**, MIT license in `LICENSE`), branch `main`. Never commit real router IPs, client names or credentials. The user has a limited token budget, so keep replies short and do one feature per session.

## Owner's setup
- Mixed **RouterOS v6 and v7**.
- Some routers are behind the user's MikroTik WireGuard hub (192.168.2.x), reached with plain HTTP/API through the tunnel.
- Many routers have a **public IP**. Winbox 8291 is allowed only from the user's IP. For the app they use HTTPS (www-ssl) or API-SSL, also limited to that IP.
- Newer RouterOS 7 renamed the `/ip service` setting `address` to `available-from`; handle both.
- RouterOS signs a `tls-server` certificate only with a CA: create a local CA first, then sign the server certificate with `ca=`.
- FTP is disabled on the routers: never rely on it.

## Architecture (src/)
- `main.rs`: window setup.
- `app.rs`: all UI. Clients panel on the left (`egui::Panel::left`), devices on the right with **Overview**, **WiFi** and **Basic** tabs; dialogs for device edit, rename and confirm. `run()` takes any `FnOnce` as `done`, so a closure can carry extra data into the `Msg`. UI events become an `Action` enum, applied after drawing. Router work runs in threads via `OverseerApp::run()`, and results come back as `Msg` over an mpsc channel.
- `routeros.rs`: `RouterOs` client. A single `call(method, path, body)` API in REST style works over **both transports**:
  - REST (`/rest/...`, v7) via reqwest blocking + native-tls (schannel). Self-signed certificates are accepted.
  - Binary API (8728 / API-SSL 8729, v6 + v7) via `api.rs`. GET → `print`, PATCH `menu/*id` → `set`, POST `menu/cmd` → command. `!trap` maps to status 400.
  - `list_optional()` returns `None` when a menu or package doesn't exist.
  - It contains: `info()`, WiFi (`wifi_interfaces` reads both the new `/interface/wifi` and legacy `/interface/wireless` packages, with band + standard (`channel.band`, else the radio's `bands`), width, mode, SSID, country (inline value first, then the channel/configuration profile); `set_wifi_iface(iface, WifiEdit)` patches SSID/country/disabled on one interface, legacy country in lower case), `switch_to_secure()` (CA + certificate + www-ssl/api-ssl, then reconnects and verifies), `check_updates()`, `install_update()` (download, polls status until "Downloaded", then reboot; refuses a major version change) and `upgrade_firmware()` (`/system/routerboard/upgrade` + reboot). Backups: `backup_rsc()`, `backup_binary()` (return router file name + size), `download_file()` (`/file/read` in 32 KiB chunks; `Ok(None)` below 7.13). REST chunks are parsed byte-exact by `json_bytes_field()`; the API returns raw bytes in `Reply.data`. `reboot()` ignores errors because the connection drops.
- `app/basic.rs` (child module of app): Basic tab. `BasicJob` (Ntp, ResetDrift, Cloud, CloudRead, Services, Logging, Script, User, Romon) runs via `run_basic()` (one thread per ticked device, jobs in order on one connection; `Msg::Basic` per job, `Msg::CloudDns`, `Msg::BasicDone`). Feedback box = `basic_feed` (also logged). Form values persist in `Store.basic` (`BasicPreset`); the preset user's password is in Credential Manager under `secrets::BASIC_USER_KEY`, never in JSON or source. Router side: `set_ntp` (v7 `servers`, v6 `server-dns-names`), `reset_ntp_drift` (v7 only), `set_cloud`, `cloud_dns_name`, `disable_services` (never the service the app connects over), `set_logging` (memory-lines + rules critical/info/error/warning → memory), `set_si_script` (`SI_SCRIPT` + scheduler weekly 03:00), `set_user` (group full; skipped if it is the app's login user), `enable_romon`.
- `api.rs`: RouterOS API protocol (length-prefixed words, login including the pre-6.43 MD5 challenge). Words are read as bytes; `Reply.data` keeps the raw `=data=` value (binary-safe). Has a fake-router unit test.
- `model.rs`: `Store` of `Client { devices: Vec<Device> }`, saved as JSON in `%APPDATA%\mt-overseer\clients.json` (atomic write). `Device` has `https` + `api` flags (`Proto`), an optional `port` and a free-text `connection` label. New fields need `#[serde(default)]`. `UpdateCache` (`updates.json`) holds update checks and `backups` (last downloaded `.backup` per device).
- `secrets.rs`: device passwords in Windows Credential Manager (keyring v3); never in JSON.
- `selfupdate.rs`: app version (`CARGO_PKG_VERSION`), `AUTHOR`, `LICENSE`, `REPO`. `check()` reads GitHub `releases/latest`; `install()` downloads the `mt-overseer.exe` asset, renames the running exe to `*.old.exe` and puts the new one in place; `restart()`; `cleanup()` removes the `.old.exe` at start. Only works while the repo/releases are public (private → 404, shown as grey circle).
- `theme.rs`: muted light theme (`theme::apply` at start-up) and status colors `GREEN`/`AMBER`/`RED`/`BLUE`/`TINT`. Fonts are read at runtime from `C:\Windows\Fonts` (Segoe UI body, Segoe UI Semibold headings = family `semibold`, Cascadia Mono/Consolas monospace, Segoe UI Symbol fallback), never bundled; falls back to egui fonts.
- `log.rs`: `Log` (last 1000 lines in `%APPDATA%\mt-overseer\log.txt`, `YYYY-MM-DD HH:MM:SS  message`, errors prefixed `ERROR `; the file is trimmed at 1200 lines).

## egui 0.38 notes (the API changed recently)
- Overview and Updates tables are `egui_extras::TableBuilder` via `resizable_table()` (resizable columns, `vscroll(false)` inside `tinted_table`'s ScrollArea). Column widths and the window size/position persist through eframe `persistence` (`persist_window`, app_id `mt-overseer`; egui_extras `serde` feature). The WiFi tab is the same kind of table (`wifi_table()`, a free function so it can borrow `self.wifi` mutably).
- `eframe::App::ui(&mut self, ui, frame)` replaces `update`. Panels are `egui::Panel::left/right/top/bottom(...).show(root_ui, ..)`, and side width is set with `default_size`/`size_range`.
- Close menus with `ui.close()`.
- In a side panel, don't use a bare `ui.with_layout(right_to_left)`: it takes the full height. Use `allocate_ui_with_layout(vec2(w, row_h), ...)`. Never size a widget wider than `available_width()`, or the panel grows on every frame.

## Build / run / ship
- Tools: `%USERPROFILE%\.cargo\bin` (may not be on PATH in the shell; prefix it), Git at `C:\Program Files\Git\cmd`, `gh` at `C:\Program Files\GitHub CLI\gh.exe`. Python is not installed.
- `cargo test` (10 tests), then `cargo build --release` → `target\release\mt-overseer.exe`, the file the user runs.
- Before rebuilding, the running exe must be closed (`taskkill /IM mt-overseer.exe /F`); tell the user it was closed.
- Commits: author Urajmal with the GitHub noreply email (set in repo config); end messages with the Co-Authored-By line. Push to `origin main` after each finished feature.

## Status
Done:
- Clients/devices, v6 + v7 (REST/API), connection label, Enable HTTPS/API-SSL button.
- Overview: per-device **Connect w/ Winbox** (runs `winbox <host> <user> <password>`, port 8291; path in `Store.winbox_path`, auto-found under Program Files/home, right-click to set). Tables (Overview, WiFi, Updates) use `tinted_table()` (Log uses `table_tint()` + `log_row` paints every row): tinted background, rows on panel color. **HTTPS** button: after www-ssl is verified it also disables plain `www` (API-SSL leaves `api` on). Updates window shows just "Timeout" for timed-out checks (`update_error_label`; full error on hover and in the log). Client list shows the device count right-aligned (`client_row`).
- Overview: per-device **Connect** button (reads identity/version/uptime, `Action::Test`); **Test all** / **Test selected** at the top.
- Header after the client name: the **connected device** (`OverseerApp.connected`, the device of the open client that last answered Connect, or HTTPS/API-SSL) with a green "● Online". `switch_client()` disconnects on a client change: drops `connected`, the old client's status and WiFi data, logs it. Router jobs use short per-job connections, so nothing stays open.
- WiFi tab: **Read all** / **Read selected** fills one row per interface (`WifiRow`: router values + edited values): Device, Interface, Band + standard, Channel width, Mode, SSID (text box), Country (drop-down; virtual interfaces follow the master), State (enabled tick + running dot), and a per-row **Push** that is active only when that row changed (`WifiRow::edit()`, SSID 1–32 chars). The old bulk "Change WiFi" dialog (passkey, frequency) was removed. Not yet tested on a real router.
- Updates window: check (cache in `updates.json`), per-device **Install** (download + reboot, same major only) and **Firmware** (upgrade + reboot) with confirm (not yet tested on a real router).
- Backups in the Updates window: **RSC** (`/export file=`) and **BACKUP** (`/system/backup/save`) save `identity-YYYYMMDD-HHMM` (PC local time) in the router's Files (under `flash/` when that folder exists). On RouterOS 7.13+ the file is then downloaded to `Documents\MT Overseer Backups\<client>\` and its size is checked; older routers keep it on the router only (shown as a notice, not an error). **No FTP** (the user has FTP disabled). The **Backup** column shows a green tick + age for the last downloaded `.backup` only (`UpdateCache.backups`). **Backups folder** button opens the folder. Binary `.backup` download over REST is not yet verified on a real router.
- Log: every status-bar message (logged once via `last_logged`), connection tests, update checks, WiFi changes and secure-access failures. Opened from the status-bar **Log** button or by clicking the message. The window is a lined Date | Time | Message table (painted rows, `show_rows`, errors red, filter box). The last 1000 lines are kept in `%APPDATA%\mt-overseer\log.txt` across restarts.

- Clients header: **Exit** button after ⚙ (ViewportCommand::Close, so layout is saved).
- **Basic** tab: sections NTP (+ Reset drift), Cloud (+ DNS names), IP services, Logging, SI address-list script, User, RoMON, each with its own Push; **Push all** (confirm; services last) bottom right; feedback box. Not yet tested on a real router.
- **Settings** window (⚙ next to Updates, or the version circle bottom-left): About (author, source link, license), app updates (status circle: green up to date / orange available / blue installed, restart needed / grey not checked or failed; Check now, Download and install, Restart now, "Check at start-up" = `Store.auto_update_check`), Winbox path, data locations.
- User manual: `docs/manual.html` → `docs/MT-Overseer-Manual.pdf` (render with headless Edge: `msedge --headless=new --no-pdf-header-footer --print-to-pdf=<out> file:///<html>`), plus `docs/MT-Overseer.nfo` (ASCII). Keep both in step with features (currently describe v0.3.0, incl. resizable columns and remembered layout). After changing them, re-render the PDF and attach both to the latest release: `gh release upload vX.Y.Z docs\MT-Overseer-Manual.pdf docs\MT-Overseer.nfo --clobber`.
- Releases published: v0.2.0 (first public), v0.3.0 (theme, fonts, resizable columns, window memory), v0.3.1 (latest: static C runtime via `.cargo/config.toml`, so no VC++ Redistributable is needed).
- Releasing an app update: bump `version` in Cargo.toml, build, then `gh release create vX.Y.Z target\release\mt-overseer.exe --title vX.Y.Z --notes "..."` (asset name must be `mt-overseer.exe`).

Next (agreed plan):
1. ~~**Updates window**~~ (done), checking only: one table of all devices from all clients with installed vs latest RouterOS (`/system/package/update/check-for-updates`, plus a fallback of fetching MikroTik's newest-version files per channel from the PC), RouterBOARD firmware (`/system/routerboard`), status colors, filters, parallel checks (~10 at a time), cached results with "last checked".
2. **Updating:** ~~update now + firmware upgrade per device~~ and ~~manual RSC/BACKUP~~ (done). Still to do: automatic backup before updating, download + scheduled reboot, bulk updates in a safe order. Back up first, update one test device first, update devices behind the WireGuard hub before the hub, never auto-upgrade v6 → v7.
3. ~~NTP client, Cloud, IP services~~ (done in the Basic tab).
