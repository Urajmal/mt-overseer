# MT Overseer

A Windows desktop app, written in Rust with [egui](https://github.com/emilk/egui), for managing MikroTik RouterOS devices across multiple clients.

## Status

**v0.1: foundation**
- Clients, each with its own list of devices
- Device passwords stored in Windows Credential Manager (never in the data file)
- Connection test showing identity, RouterOS version, board and uptime, run in parallel across devices

**Planned**
- [ ] WiFi settings per client or device: SSID, country, frequency, passkey (`/interface/wifi`, with legacy `/interface/wireless`)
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
