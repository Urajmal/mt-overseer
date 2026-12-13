# MT Overseer

A Windows desktop app, written in Rust with [egui](https://github.com/emilk/egui), for managing MikroTik RouterOS devices across multiple clients.

## Status

**Done**
- Clients, each with its own list of devices
- Device passwords stored in Windows Credential Manager (never in the data file)
- Connection test showing identity, RouterOS version, board and uptime, run in parallel across devices
- RouterOS v6 and v7: REST (HTTP/HTTPS, v7) or binary API (8728 / API-SSL 8729, v6 + v7)
- Connection label per device (WireGuard, Public IP, …)
- "Enable HTTPS / API-SSL" button: creates a self-signed certificate, enables www-ssl or api-ssl (limited to the same addresses as www/api/winbox) and switches the device to it

**Planned**
- [x] WiFi tab: read and bulk-change SSID, passkey, country, 2.4/5 GHz frequency (new `wifi` and legacy `wireless` packages)
- [ ] RouterOS package update (`/system/package/update`)
- [ ] RouterBOARD firmware upgrade (`/system/routerboard`)
- [ ] NTP client (`/system/ntp/client`)
- [ ] Cloud: enable it and show the DDNS address (`/ip/cloud`)
- [ ] IP services: enable or disable Telnet, SSH, FTP, Winbox, API… (`/ip/service`)

## Router requirements

The app uses the **RouterOS v7 REST API**, which needs the web service enabled on each router:

```
/ip service enable www-ssl   # HTTPS (recommended; requires a certificate)
/ip service enable www       # plain HTTP (trusted networks only)
```

Self-signed certificates are accepted.

## Build

Requirements: [Rust](https://rustup.rs) and Visual Studio Build Tools with the **Desktop development with C++** workload.

```powershell
cargo run              # debug build
cargo build --release  # target\release\mt-overseer.exe
```

Client and device data is stored in `%APPDATA%\mt-overseer\clients.json`.

## Download and manual

Get `mt-overseer.exe` from [Releases](https://github.com/Urajmal/mt-overseer/releases). The app checks for new releases itself (Settings). User manual: [docs/MT-Overseer-Manual.pdf](docs/MT-Overseer-Manual.pdf).

## License

[MIT](LICENSE) (c) 2026 Urajmal
