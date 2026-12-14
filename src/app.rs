//! The main window: clients on the left, the selected client's devices on the right.

use crate::log::Log;
use crate::model::{now_secs, BackupRecord, Client, Device, Proto, Store, UpdateCache, UpdateCheck};
use crate::routeros::{DeviceInfo, RouterOs, UpdateInfo, WifiEdit, WifiIface};
use crate::secrets;
use crate::selfupdate::{self, Release};
use eframe::egui::{self, Align2, Color32, RichText, TextEdit};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};

use crate::theme::{AMBER, BLUE, GREEN};
use egui_extras::{Column, TableBuilder};

mod basic;
use basic::{BasicJob, FeedLine};

/// How many routers are checked for updates at the same time.
const PARALLEL_CHECKS: usize = 10;

const COUNTRIES: &[&str] = &[
    "Slovenia", "Croatia", "Austria", "Italy", "Germany", "Hungary", "Serbia",
    "Bosnia and Herzegovina", "Montenegro", "Switzerland", "France", "Spain",
    "Netherlands", "Belgium", "Poland", "Czech Republic", "Slovakia",
    "United Kingdom", "Ireland", "United States", "Canada",
];

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Overview,
    Wifi,
    Basic,
}

const CONNECTIONS: &[&str] = &["WireGuard", "Public IP", "LAN", "Back To Home"];

enum Status {
    Checking,
    Working(String),
    Online(DeviceInfo),
    Failed(String),
}

enum WifiState {
    Loading,
    Loaded(Vec<WifiRow>),
    Failed(String),
}

enum ApplyState {
    Applying,
    Done(String),
    Failed(String),
}

/// One WiFi interface as read from the router, plus the values being edited in the table.
struct WifiRow {
    iface: WifiIface,
    ssid: String,
    country: String,
    enabled: bool,
    push: Option<ApplyState>,
}

impl WifiRow {
    fn new(iface: WifiIface) -> Self {
        Self {
            ssid: iface.ssid.clone(),
            country: iface.country.clone(),
            enabled: !iface.disabled,
            iface,
            push: None,
        }
    }

    /// What differs from the router. Country follows the master on virtual interfaces.
    fn edit(&self) -> WifiEdit {
        let i = &self.iface;
        WifiEdit {
            ssid: (self.ssid != i.ssid).then(|| self.ssid.clone()),
            country: (!i.is_virtual() && !self.country.eq_ignore_ascii_case(&i.country))
                .then(|| self.country.clone()),
            disabled: (self.enabled == i.disabled).then_some(!self.enabled),
        }
    }

    /// Marks a pushed change as the router's state.
    fn pushed(&mut self, e: &WifiEdit) {
        if let Some(s) = &e.ssid {
            self.iface.ssid = s.clone();
        }
        if let Some(c) = &e.country {
            self.iface.country = c.clone();
        }
        if let Some(d) = e.disabled {
            self.iface.disabled = d;
            if d {
                self.iface.running = false;
            }
        }
    }
}

/// A finished RSC / BACKUP job.
struct BackupDone {
    note: String,
    /// Local path of a downloaded `.backup` file.
    downloaded: Option<String>,
}

/// Results coming back from background worker threads.
enum Msg {
    Info(Device, Result<DeviceInfo, String>),
    Wifi(Device, Result<Vec<WifiIface>, String>),
    /// Device, interface name, the change sent, result.
    WifiPushed(Device, String, WifiEdit, Result<String, String>),
    Secured(Device, Result<(Device, DeviceInfo, String), String>),
    Updates(Device, Result<UpdateInfo, String>),
    Upgraded(Device, Result<String, String>),
    BackedUp(Device, Result<BackupDone, String>),
    AppRelease(Result<Release, String>),
    AppInstalled(Result<(), String>),
    Basic(Device, &'static str, Result<String, String>),
    CloudDns(String, String),
    BasicDone,
}

/// State of the app's own update check (the circle in the status bar).
enum AppUpdate {
    Idle,
    Checking,
    UpToDate(Release),
    Available(Release),
    Installing(Release),
    Installed(Release),
    Failed(String),
}

struct DeviceEditor {
    client_id: String,
    device: Device,
    port_text: String,
    password: String,
    is_new: bool,
    error: Option<String>,
}

enum Confirm {
    DeleteClient(String),
    DeleteDevice { client_id: String, device_id: String },
    Secure(Device),
    InstallUpdate(Device, String),
    UpgradeFirmware(Device, String),
    PushAll(Vec<Device>),
}

/// A RouterOS update or firmware upgrade started from the Updates window.
enum Upgrade {
    Running(&'static str),
    Done(Result<String, String>),
}

/// Things the UI asked for; applied after drawing to keep borrows simple.
enum Action {
    SelectClient(String),
    AddClient,
    StartRename(String),
    AddDevice(String),
    EditDevice(String, Device),
    Ask(Confirm),
    Test(Vec<Device>),
    ReadWifi(Vec<Device>),
    PushWifi(Device, WifiIface, WifiEdit),
    SetSelected(Vec<String>, bool),
    OpenUpdates,
    OpenLog,
    Winbox(Device),
    SetWinboxPath,
    OpenSettings,
    DismissError,
    Basic(Vec<Device>, Vec<BasicJob>),
}

pub struct OverseerApp {
    store: Store,
    /// Set when the data file existed but could not be read: never overwrite it then.
    save_blocked: bool,
    error: Option<String>,
    selected_client: Option<String>,
    selected_devices: HashSet<String>,
    /// The device of the open client that last answered Connect.
    connected: Option<String>,
    tab: Tab,
    status: HashMap<String, Status>,
    wifi: HashMap<String, WifiState>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    new_client_name: String,
    rename: Option<(String, String)>,
    editor: Option<DeviceEditor>,
    confirm: Option<Confirm>,
    /// A success message for the status bar.
    notice: Option<String>,
    updates_open: bool,
    updates_view: UpdatesView,
    update_cache: UpdateCache,
    /// Devices waiting for an update check, and ids queued or running.
    update_queue: VecDeque<Device>,
    update_pending: HashSet<String>,
    update_active: usize,
    upgrades: HashMap<String, Upgrade>,
    log: Log,
    log_open: bool,
    log_filter: String,
    /// The status-bar message last written to the log, to log each one once.
    last_logged: Option<String>,
    /// Open "Winbox path" dialog with the text being edited.
    winbox_dialog: Option<String>,
    settings_open: bool,
    app_update: AppUpdate,
    basic_feed: VecDeque<FeedLine>,
    basic_running: usize,
    cloud_dns: HashMap<String, String>,
    basic_pass: String,
    basic_show_pass: bool,
}

impl OverseerApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = channel();
        let (store, error, save_blocked) = match Store::load() {
            Ok(s) => (s, None, false),
            Err(e) => (
                Store::default(),
                Some(format!("{e}. Changes will not be saved until this is fixed.")),
                true,
            ),
        };
        crate::theme::apply(&cc.egui_ctx);
        let selected_client = store.clients.first().map(|c| c.id.clone());
        let mut app = Self {
            store,
            save_blocked,
            error,
            selected_client,
            selected_devices: HashSet::new(),
            connected: None,
            tab: Tab::Overview,
            status: HashMap::new(),
            wifi: HashMap::new(),
            tx,
            rx,
            new_client_name: String::new(),
            rename: None,
            editor: None,
            confirm: None,
            notice: None,
            updates_open: false,
            updates_view: UpdatesView::default(),
            update_cache: UpdateCache::load(),
            update_queue: VecDeque::new(),
            update_pending: HashSet::new(),
            update_active: 0,
            upgrades: HashMap::new(),
            log: Log::load(),
            log_open: false,
            log_filter: String::new(),
            last_logged: None,
            winbox_dialog: None,
            settings_open: false,
            app_update: AppUpdate::Idle,
            basic_feed: VecDeque::new(),
            basic_running: 0,
            cloud_dns: HashMap::new(),
            basic_pass: secrets::get_password(secrets::BASIC_USER_KEY).ok().flatten().unwrap_or_default(),
            basic_show_pass: false,
        };
        selfupdate::cleanup();
        if app.store.auto_update_check {
            app.check_app_update(&cc.egui_ctx);
        }
        app
    }

    fn check_app_update(&mut self, ctx: &egui::Context) {
        if matches!(self.app_update, AppUpdate::Checking | AppUpdate::Installing(_)) {
            return;
        }
        self.app_update = AppUpdate::Checking;
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Msg::AppRelease(selfupdate::check()));
            ctx.request_repaint();
        });
    }

    fn install_app_update(&mut self, ctx: &egui::Context, r: Release) {
        self.app_update = AppUpdate::Installing(r.clone());
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Msg::AppInstalled(selfupdate::install(&r)));
            ctx.request_repaint();
        });
    }

    fn save(&mut self) {
        if self.save_blocked {
            return;
        }
        if let Err(e) = self.store.save() {
            self.error = Some(format!("Could not save: {e}"));
        }
    }

    fn client_mut(&mut self, id: &str) -> Option<&mut Client> {
        self.store.clients.iter_mut().find(|c| c.id == id)
    }

    /// Runs `job` against one router in its own thread so a slow router never blocks the UI.
    fn run<T: Send + 'static>(
        &self,
        ctx: &egui::Context,
        device: Device,
        job: impl FnOnce(&RouterOs) -> Result<T, String> + Send + 'static,
        done: impl FnOnce(Device, Result<T, String>) -> Msg + Send + 'static,
    ) {
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = secrets::get_password(&device.id)
                .and_then(|pw| RouterOs::new(&device, pw.unwrap_or_default()))
                .and_then(|ros| job(&ros));
            let _ = tx.send(done(device, result));
            ctx.request_repaint();
        });
    }

    fn read_wifi(&mut self, ctx: &egui::Context, devices: Vec<Device>) {
        for d in devices {
            self.wifi.insert(d.id.clone(), WifiState::Loading);
            self.run(ctx, d, |ros| ros.wifi_interfaces(), Msg::Wifi);
        }
    }

    fn handle(&mut self, ctx: &egui::Context, msg: Msg) {
        match msg {
            Msg::Info(d, r) => {
                match &r {
                    Ok(i) => self.log.add(&format!("{}: online, {} {} RouterOS {}", d.name, i.identity, i.board, i.version)),
                    Err(e) => self.log.add(&format!("ERROR {}: connection test failed: {e}", d.name)),
                }
                let s = match r {
                    Ok(info) => {
                        if self.in_selected_client(&d.id) {
                            self.connected = Some(d.id.clone());
                        }
                        Status::Online(info)
                    }
                    Err(e) => {
                        if self.connected.as_deref() == Some(d.id.as_str()) {
                            self.connected = None;
                        }
                        Status::Failed(e)
                    }
                };
                self.status.insert(d.id, s);
            }
            Msg::Wifi(d, r) => {
                let s = match r {
                    Ok(list) => WifiState::Loaded(list.into_iter().map(WifiRow::new).collect()),
                    Err(e) => WifiState::Failed(e),
                };
                self.wifi.insert(d.id, s);
            }
            Msg::Secured(d, r) => match r {
                Ok((secure, info, note)) => {
                    // Switch the stored device to the secure protocol.
                    for c in &mut self.store.clients {
                        if let Some(existing) = c.devices.iter_mut().find(|x| x.id == d.id) {
                            existing.https = secure.https;
                            existing.port = secure.port;
                        }
                    }
                    self.save();
                    if self.in_selected_client(&d.id) {
                        self.connected = Some(d.id.clone());
                    }
                    self.status.insert(d.id.clone(), Status::Online(info));
                    self.notice = Some(format!("{}: {note}. Device switched to {}.", d.name, secure.display_addr()));
                }
                Err(e) => {
                    self.log.add(&format!("ERROR {}: enabling secure access failed: {e}", d.name));
                    self.status.insert(d.id, Status::Failed(e));
                }
            },
            Msg::Updates(d, r) => {
                self.update_active = self.update_active.saturating_sub(1);
                self.update_pending.remove(&d.id);
                self.upgrades.remove(&d.id);
                match &r {
                    Ok(u) => self.log.add(&format!(
                        "{}: update check: installed {}, latest {}{}",
                        d.name,
                        u.installed,
                        u.latest.as_deref().unwrap_or("?"),
                        match (&u.fw_current, &u.fw_upgrade) {
                            (Some(c), Some(up)) if u.firmware_pending() => format!(", firmware {c} → {up}"),
                            _ => String::new(),
                        }
                    )),
                    Err(e) => self.log.add(&format!("ERROR {}: update check failed: {e}", d.name)),
                }
                self.update_cache
                    .devices
                    .insert(d.id, UpdateCheck { checked_at: now_secs(), result: r });
                if let Err(e) = self.update_cache.save() {
                    self.error = Some(format!("Could not save update results: {e}"));
                }
                self.pump_updates(ctx);
            }
            Msg::Upgraded(d, r) => {
                match &r {
                    Ok(note) => self.notice = Some(format!("{}: {note}. Check it again in a few minutes.", d.name)),
                    Err(e) => self.error = Some(format!("{}: {e}", d.name)),
                }
                self.upgrades.insert(d.id, Upgrade::Done(r));
            }
            Msg::BackedUp(d, r) => {
                match r {
                    Ok(done) => {
                        self.notice = Some(format!("{}: {}.", d.name, done.note));
                        if let Some(path) = done.downloaded {
                            self.update_cache.backups.insert(d.id.clone(), BackupRecord { at: now_secs(), path });
                            if let Err(e) = self.update_cache.save() {
                                self.error = Some(format!("Could not save backup record: {e}"));
                            }
                        }
                    }
                    Err(e) => self.error = Some(format!("{}: {e}", d.name)),
                }
                self.upgrades.remove(&d.id);
            }
            Msg::AppRelease(r) => {
                self.app_update = match r {
                    Ok(rel) if rel.is_newer() => {
                        self.log.add(&format!("App update available: {} → {}", selfupdate::VERSION, rel.version));
                        AppUpdate::Available(rel)
                    }
                    Ok(rel) => AppUpdate::UpToDate(rel),
                    Err(e) => {
                        self.log.add(&format!("App update check: {e}"));
                        AppUpdate::Failed(e)
                    }
                };
            }
            Msg::AppInstalled(r) => {
                let prev = std::mem::replace(&mut self.app_update, AppUpdate::Idle);
                if let AppUpdate::Installing(rel) = prev {
                    match r {
                        Ok(()) => {
                            self.log.add(&format!("App updated to {}; restart to use it", rel.version));
                            self.notice =
                                Some(format!("MT Overseer {} installed. Restart to use it (Settings).", rel.version));
                            self.app_update = AppUpdate::Installed(rel);
                        }
                        Err(e) => {
                            self.error = Some(format!("App update failed: {e}"));
                            self.app_update = AppUpdate::Available(rel);
                        }
                    }
                }
            }
            Msg::Basic(d, what, r) => match r {
                Ok(t) => self.feedback(format!("{}: {what}: {t}", d.name), false),
                Err(e) => self.feedback(format!("{}: {what}: {e}", d.name), true),
            },
            Msg::CloudDns(id, name) => {
                self.cloud_dns.insert(id, name);
            }
            Msg::BasicDone => self.basic_running = self.basic_running.saturating_sub(1),
            Msg::WifiPushed(d, name, edit, r) => {
                match &r {
                    Ok(t) => self.log.add(&format!("{}: WiFi {name}: {t}", d.name)),
                    Err(e) => self.log.add(&format!("ERROR {}: WiFi {name} change failed: {e}", d.name)),
                }
                if let Some(WifiState::Loaded(rows)) = self.wifi.get_mut(&d.id) {
                    if let Some(row) = rows.iter_mut().find(|w| w.iface.name == name) {
                        row.push = Some(match r {
                            Ok(t) => {
                                row.pushed(&edit);
                                ApplyState::Done(t)
                            }
                            Err(e) => ApplyState::Failed(e),
                        });
                    }
                }
            }
        }
    }

    fn check_updates(&mut self, ctx: &egui::Context, devices: Vec<Device>) {
        for d in devices {
            if self.update_pending.insert(d.id.clone()) {
                self.update_queue.push_back(d);
            }
        }
        self.pump_updates(ctx);
    }

    /// Keeps at most `PARALLEL_CHECKS` update checks running.
    fn pump_updates(&mut self, ctx: &egui::Context) {
        while self.update_active < PARALLEL_CHECKS {
            let Some(d) = self.update_queue.pop_front() else { break };
            self.update_active += 1;
            self.run(ctx, d, |ros| ros.check_updates(), Msg::Updates);
        }
    }

    fn save_editor(&mut self) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let host = ed.device.host.trim().to_string();
        if host.is_empty() {
            ed.error = Some("Host / IP is required.".into());
            return;
        }
        let port_text = ed.port_text.trim();
        let port = if port_text.is_empty() {
            None
        } else {
            match port_text.parse::<u16>() {
                Ok(p) if p > 0 => Some(p),
                _ => {
                    ed.error = Some("Port must be a number from 1 to 65535.".into());
                    return;
                }
            }
        };
        let username = ed.device.username.trim().to_string();
        if username.is_empty() {
            ed.error = Some("Username is required.".into());
            return;
        }
        ed.device.host = host;
        ed.device.port = port;
        ed.device.username = username;
        ed.device.name = ed.device.name.trim().to_string();
        if ed.device.name.is_empty() {
            ed.device.name = ed.device.host.clone();
        }
        // When editing, an empty password field means "keep the stored one".
        if ed.is_new || !ed.password.is_empty() {
            if let Err(e) = secrets::set_password(&ed.device.id, &ed.password) {
                ed.error = Some(format!("Could not store the password in Windows Credential Manager: {e}"));
                return;
            }
        }

        let ed = self.editor.take().expect("editor is open");
        self.status.remove(&ed.device.id);
        self.wifi.remove(&ed.device.id);
        if let Some(client) = self.client_mut(&ed.client_id) {
            match client.devices.iter_mut().find(|d| d.id == ed.device.id) {
                Some(existing) => *existing = ed.device,
                None => client.devices.push(ed.device),
            }
        }
        self.save();
    }

    fn in_selected_client(&self, device_id: &str) -> bool {
        self.selected_client
            .as_deref()
            .and_then(|id| self.store.clients.iter().find(|c| c.id == id))
            .is_some_and(|c| c.devices.iter().any(|d| d.id == device_id))
    }

    /// Opens another client and disconnects from the previous one: its connection
    /// state and WiFi data are dropped (each router job uses its own short connection).
    fn switch_client(&mut self, id: Option<String>) {
        if self.selected_client == id {
            return;
        }
        if let Some(old) = self.selected_client.as_deref().and_then(|o| self.store.clients.iter().find(|c| c.id == o)) {
            if let Some(d) = self.connected.as_deref().and_then(|c| old.devices.iter().find(|d| d.id == c)) {
                self.log.add(&format!("{}: disconnected ({})", d.name, old.name));
            }
            for d in &old.devices {
                self.status.remove(&d.id);
                self.wifi.remove(&d.id);
            }
        }
        self.connected = None;
        self.selected_client = id;
        self.selected_devices.clear();
    }

    fn apply(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::SelectClient(id) => self.switch_client(Some(id)),
            Action::PushWifi(d, iface, edit) => {
                if let Some(WifiState::Loaded(rows)) = self.wifi.get_mut(&d.id) {
                    if let Some(row) = rows.iter_mut().find(|w| w.iface.name == iface.name) {
                        row.push = Some(ApplyState::Applying);
                    }
                }
                let name = iface.name.clone();
                let sent = edit.clone();
                self.run(
                    ctx,
                    d,
                    move |ros| ros.set_wifi_iface(&iface, &edit),
                    move |d, r| Msg::WifiPushed(d, name, sent, r),
                );
            }
            Action::AddClient => {
                let name = self.new_client_name.trim().to_string();
                if !name.is_empty() {
                    let client = Client::new(name);
                    self.switch_client(Some(client.id.clone()));
                    self.store.clients.push(client);
                    self.new_client_name.clear();
                    self.save();
                }
            }
            Action::StartRename(id) => {
                if let Some(c) = self.store.clients.iter().find(|c| c.id == id) {
                    self.rename = Some((id, c.name.clone()));
                }
            }
            Action::AddDevice(client_id) => {
                self.editor = Some(DeviceEditor {
                    client_id,
                    device: Device::new(),
                    port_text: String::new(),
                    password: String::new(),
                    is_new: true,
                    error: None,
                });
            }
            Action::EditDevice(client_id, device) => {
                self.editor = Some(DeviceEditor {
                    client_id,
                    port_text: device.port.map(|p| p.to_string()).unwrap_or_default(),
                    device,
                    password: String::new(),
                    is_new: false,
                    error: None,
                });
            }
            Action::Ask(c) => self.confirm = Some(c),
            Action::Test(devices) => {
                for d in devices {
                    self.status.insert(d.id.clone(), Status::Checking);
                    self.run(ctx, d, |ros| ros.info(), Msg::Info);
                }
            }
            Action::ReadWifi(devices) => self.read_wifi(ctx, devices),
            Action::SetSelected(ids, on) => {
                for id in ids {
                    if on {
                        self.selected_devices.insert(id);
                    } else {
                        self.selected_devices.remove(&id);
                    }
                }
            }
            Action::OpenUpdates => self.updates_open = true,
            Action::OpenLog => self.log_open = true,
            Action::Winbox(d) => self.open_winbox(&d),
            Action::OpenSettings => self.settings_open = true,
            Action::Basic(devices, jobs) => self.run_basic(ctx, devices, jobs),
            Action::SetWinboxPath => {
                let p = if self.store.winbox_path.is_empty() {
                    find_winbox().map(|p| p.display().to_string()).unwrap_or_default()
                } else {
                    self.store.winbox_path.clone()
                };
                self.winbox_dialog = Some(p);
            }
            Action::DismissError => {
                self.error = None;
                self.notice = None;
            }
        }
    }

    /// Start Winbox with address, user and password so it logs in straight away
    /// (port 8291, Winbox's default).
    fn open_winbox(&mut self, d: &Device) {
        let saved = std::path::PathBuf::from(&self.store.winbox_path);
        let exe = if !self.store.winbox_path.is_empty() && saved.is_file() {
            saved
        } else if let Some(found) = find_winbox() {
            self.store.winbox_path = found.display().to_string();
            self.save();
            found
        } else {
            self.error = Some("Winbox not found. Set its path (right-click \"Connect w/ Winbox\").".into());
            self.winbox_dialog = Some(String::new());
            return;
        };
        let password = match secrets::get_password(&d.id) {
            Ok(p) => p.unwrap_or_default(),
            Err(e) => {
                self.error = Some(format!("{}: cannot read the password: {e}", d.name));
                return;
            }
        };
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg(d.host.trim()).arg(&d.username).arg(&password);
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }
        match cmd.spawn() {
            Ok(_) => {
                self.error = None;
                self.notice = Some(format!("{}: Winbox started ({}:8291)", d.name, d.host.trim()));
            }
            Err(e) => self.error = Some(format!("Cannot start Winbox ({}): {e}", exe.display())),
        }
    }

    fn winbox_path_window(&mut self, ctx: &egui::Context) {
        let Some(path) = self.winbox_dialog.as_mut() else { return };
        let mut open = true;
        let (mut save, mut cancel) = (false, false);
        egui::Window::new("Winbox path")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label("Full path to winbox.exe (Winbox 3) or WinBox.exe (Winbox 4):");
                ui.add(TextEdit::singleline(path).desired_width(420.0));
                let p = path.trim().trim_matches('"');
                if !p.is_empty() && !std::path::Path::new(p).is_file() {
                    ui.colored_label(ui.visuals().error_fg_color, "File not found");
                }
                ui.horizontal(|ui| {
                    save = ui.button("Save").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if save {
            self.store.winbox_path = path.trim().trim_matches('"').to_string();
            self.save();
            self.winbox_dialog = None;
        } else if cancel || !open {
            self.winbox_dialog = None;
        }
    }

    fn confirmed(&mut self, ctx: &egui::Context, c: Confirm) {
        match c {
            Confirm::PushAll(devices) => {
                let jobs = self.all_jobs();
                self.run_basic(ctx, devices, jobs);
            }
            Confirm::Secure(device) => {
                let what = if device.api { "API-SSL" } else { "HTTPS" };
                self.status
                    .insert(device.id.clone(), Status::Working(format!("Enabling {what}…")));
                let d = device.clone();
                self.run(ctx, device, move |ros| ros.switch_to_secure(&d), Msg::Secured);
            }
            Confirm::InstallUpdate(device, _) => {
                self.upgrades.insert(device.id.clone(), Upgrade::Running("Downloading RouterOS…"));
                self.run(ctx, device, |ros| ros.install_update(), Msg::Upgraded);
            }
            Confirm::UpgradeFirmware(device, _) => {
                self.upgrades.insert(device.id.clone(), Upgrade::Running("Upgrading firmware…"));
                self.run(ctx, device, |ros| ros.upgrade_firmware(), Msg::Upgraded);
            }
            Confirm::DeleteClient(id) => {
                if let Some(pos) = self.store.clients.iter().position(|c| c.id == id) {
                    let client = self.store.clients.remove(pos);
                    for d in &client.devices {
                        secrets::delete_password(&d.id);
                        self.status.remove(&d.id);
                        self.wifi.remove(&d.id);
                    }
                    if self.selected_client.as_deref() == Some(id.as_str()) {
                        let first = self.store.clients.first().map(|c| c.id.clone());
                        self.switch_client(first);
                    }
                    self.save();
                }
            }
            Confirm::DeleteDevice { client_id, device_id } => {
                if let Some(client) = self.client_mut(&client_id) {
                    client.devices.retain(|d| d.id != device_id);
                    secrets::delete_password(&device_id);
                    self.status.remove(&device_id);
                    self.wifi.remove(&device_id);
                    self.selected_devices.remove(&device_id);
                    self.save();
                }
            }
        }
    }

    fn clients_panel(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.heading("Clients");
            if ui.button("⬆ Updates").on_hover_text("RouterOS and firmware versions of all devices").clicked() {
                actions.push(Action::OpenUpdates);
            }
            if ui.button("⚙").on_hover_text("Settings, app updates and About").clicked() {
                actions.push(Action::OpenSettings);
            }
            if ui.button("Exit").on_hover_text("Close MT Overseer (saves window layout)").clicked() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
        ui.add_space(4.0);
        // Right-to-left: place the button first, then let the text box take exactly
        // the width that is left, so the row never asks for more than the panel has.
        // Allocate just one row: a bare `with_layout` would take the whole panel height
        // and push the client list out of view.
        let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
        ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let add = ui.button("➕").on_hover_text("Add client").clicked();
            let resp = ui.add(
                TextEdit::singleline(&mut self.new_client_name)
                    .hint_text("New client name")
                    .desired_width(ui.available_width()),
            );
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if add || enter {
                actions.push(Action::AddClient);
            }
        });
        ui.separator();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.store.clients.is_empty() {
                    ui.weak("No clients yet.");
                }
                for c in &self.store.clients {
                    let selected = self.selected_client.as_deref() == Some(c.id.as_str());
                    let resp = client_row(ui, selected, &c.name, c.devices.len());
                    if resp.clicked() {
                        actions.push(Action::SelectClient(c.id.clone()));
                    }
                    resp.on_hover_text("Right-click to rename or delete")
                        .context_menu(|ui| {
                            if ui.button("Rename…").clicked() {
                                actions.push(Action::StartRename(c.id.clone()));
                                ui.close();
                            }
                            if ui.button("Delete…").clicked() {
                                actions.push(Action::Ask(Confirm::DeleteClient(c.id.clone())));
                                ui.close();
                            }
                        });
                }
            });
    }

    fn devices_panel(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let Some(client) = self
            .selected_client
            .as_deref()
            .and_then(|id| self.store.clients.iter().find(|c| c.id == id))
        else {
            ui.centered_and_justified(|ui| ui.label("Add a client on the left to get started."));
            return;
        };
        let cid = client.id.clone();
        let chosen: Vec<Device> = client
            .devices
            .iter()
            .filter(|d| self.selected_devices.contains(&d.id))
            .cloned()
            .collect();

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.heading(&client.name);
            let connected = self
                .connected
                .as_deref()
                .and_then(|id| client.devices.iter().find(|d| d.id == id))
                .filter(|d| matches!(self.status.get(&d.id), Some(Status::Online(_))));
            if let Some(d) = connected {
                ui.add_space(8.0);
                ui.label(RichText::new(&d.name).family(egui::FontFamily::Name("semibold".into())).size(15.0))
                    .on_hover_text(format!("Connected to {} ({})", d.name, d.display_addr()));
                ui.colored_label(GREEN, "● Online");
            }
            ui.add_space(16.0);
            ui.selectable_value(&mut self.tab, Tab::Overview, "Overview");
            ui.selectable_value(&mut self.tab, Tab::Wifi, "WiFi");
            ui.selectable_value(&mut self.tab, Tab::Basic, "Basic");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let has = !client.devices.is_empty();
                let any = !chosen.is_empty();
                let n = chosen.len();
                match self.tab {
                    Tab::Basic => {}
                    Tab::Overview => {
                        if ui.add_enabled(has, egui::Button::new("Test all")).clicked() {
                            actions.push(Action::Test(client.devices.clone()));
                        }
                        if ui.add_enabled(any, egui::Button::new(format!("Test selected ({n})"))).clicked() {
                            actions.push(Action::Test(chosen.clone()));
                        }
                        if ui.button("➕ Add device").clicked() {
                            actions.push(Action::AddDevice(cid.clone()));
                        }
                    }
                    Tab::Wifi => {
                        if ui.add_enabled(has, egui::Button::new("Read all")).clicked() {
                            actions.push(Action::ReadWifi(client.devices.clone()));
                        }
                        if ui.add_enabled(any, egui::Button::new(format!("Read selected ({n})"))).clicked() {
                            actions.push(Action::ReadWifi(chosen.clone()));
                        }
                    }
                }
            });
        });
        ui.separator();

        if client.devices.is_empty() {
            ui.weak("No devices for this client yet. Click \"Add device\" on the Overview tab.");
            return;
        }

        if self.tab == Tab::Basic {
            let all = client.devices.clone();
            self.basic_tab(ui, &all, chosen, actions);
            return;
        }

        if self.tab == Tab::Wifi {
            let devices = client.devices.clone();
            let (selected, wifi) = (&self.selected_devices, &mut self.wifi);
            tinted_table(ui, "wifi_scroll", |ui| wifi_table(ui, &devices, selected, wifi, actions));
            return;
        }

        tinted_table(ui, "devices_scroll", |ui| self.overview_grid(ui, client, &cid, actions));
    }

    fn select_all_checkbox(&self, ui: &mut egui::Ui, client: &Client, actions: &mut Vec<Action>) {
        let ids: Vec<String> = client.devices.iter().map(|d| d.id.clone()).collect();
        let mut all = ids.iter().all(|id| self.selected_devices.contains(id));
        if ui.checkbox(&mut all, "").on_hover_text("Select all").changed() {
            actions.push(Action::SetSelected(ids, all));
        }
    }

    fn device_checkbox(&self, ui: &mut egui::Ui, d: &Device, actions: &mut Vec<Action>) {
        let mut checked = self.selected_devices.contains(&d.id);
        if ui.checkbox(&mut checked, "").changed() {
            actions.push(Action::SetSelected(vec![d.id.clone()], checked));
        }
    }

    fn overview_grid(&self, ui: &mut egui::Ui, client: &Client, cid: &str, actions: &mut Vec<Action>) {
        const ROW_H: f32 = 30.0;
        let mut table = resizable_table(ui, "overview_table").column(Column::exact(26.0));
        for w in [120.0, 90.0, 170.0, 110.0, 80.0, 90.0, 90.0, 120.0] {
            table = table.column(Column::initial(w).at_least(50.0).clip(true));
        }
        table
            .column(Column::remainder().at_least(330.0))
            .header(ROW_H, |mut r| {
                r.col(|ui| self.select_all_checkbox(ui, client, actions));
                for h in ["Name", "Connection", "Address", "Identity", "RouterOS", "Board", "Uptime", "Status", ""] {
                    r.col(|ui| {
                        ui.strong(h);
                    });
                }
            })
            .body(|mut body| {
                for d in &client.devices {
                    body.row(ROW_H, |mut row| {
                        row.col(|ui| self.device_checkbox(ui, d, actions));
                        row.col(|ui| {
                            ui.label(&d.name);
                        });
                        row.col(|ui| {
                            ui.label(&d.connection);
                        });
                        row.col(|ui| {
                            if d.https {
                                ui.label(format!("🔒 {}", d.display_addr()));
                            } else {
                                ui.label(d.display_addr());
                            }
                        });
                        let status = self.status.get(&d.id);
                        let fill = match status {
                            Some(Status::Checking | Status::Working(_)) => "…",
                            _ => "—",
                        };
                        let info = match status {
                            Some(Status::Online(i)) => Some(i),
                            _ => None,
                        };
                        for field in [
                            info.map(|i| &i.identity),
                            info.map(|i| &i.version),
                            info.map(|i| &i.board),
                            info.map(|i| &i.uptime),
                        ] {
                            row.col(|ui| match field {
                                Some(t) => {
                                    ui.label(t);
                                }
                                None => {
                                    ui.weak(fill);
                                }
                            });
                        }
                        row.col(|ui| match status {
                            Some(Status::Online(_)) => {
                                ui.colored_label(GREEN, "● Online");
                            }
                            Some(Status::Checking) => {
                                ui.spinner();
                                ui.label("Checking");
                            }
                            Some(Status::Working(what)) => {
                                ui.spinner();
                                ui.label(what);
                            }
                            Some(Status::Failed(e)) => error_label(ui, e),
                            None => {
                                ui.weak("Not checked");
                            }
                        });
                        row.col(|ui| self.device_buttons(ui, d, cid, actions));
                    });
                }
            });
    }

    fn device_buttons(&self, ui: &mut egui::Ui, d: &Device, cid: &str, actions: &mut Vec<Action>) {
        if ui.small_button("Connect")
            .on_hover_text("Connect to the device and read its identity, version and uptime")
            .clicked()
        {
            actions.push(Action::Test(vec![d.clone()]));
        }
        let wb = ui
            .small_button("Connect w/ Winbox")
            .on_hover_text("Open Winbox and log in to this device on port 8291.\nRight-click to set the Winbox path.");
        if wb.clicked() {
            actions.push(Action::Winbox(d.clone()));
        }
        wb.context_menu(|ui| {
            if ui.button("Set Winbox path…").clicked() {
                actions.push(Action::SetWinboxPath);
                ui.close();
            }
        });
        if !d.https {
            let (label, tip) = if d.api {
                ("🔒 API-SSL", "Create a certificate on the router, enable api-ssl and switch this device to it")
            } else {
                ("🔒 HTTPS", "Create a certificate on the router, enable www-ssl and switch this device to it")
            };
            if ui.small_button(label).on_hover_text(tip).clicked() {
                actions.push(Action::Ask(Confirm::Secure(d.clone())));
            }
        }
        if ui.small_button("Edit").clicked() {
            actions.push(Action::EditDevice(cid.to_string(), d.clone()));
        }
        if ui.small_button("Delete").clicked() {
            actions.push(Action::Ask(Confirm::DeleteDevice {
                client_id: cid.to_string(),
                device_id: d.id.clone(),
            }));
        }
    }

    fn device_editor_window(&mut self, ctx: &egui::Context) {
        let (save, close) = match self.editor.as_mut() {
            None => return,
            Some(ed) => {
                let mut open = true;
                let mut save = false;
                let mut cancel = false;
                let title = if ed.is_new { "Add device" } else { "Edit device" };
                egui::Window::new(title)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                    .open(&mut open)
                    .show(ctx, |ui| {
                        egui::Grid::new("device_form")
                            .num_columns(2)
                            .spacing([10.0, 8.0])
                            .show(ui, |ui| {
                                ui.label("Name");
                                ui.add(TextEdit::singleline(&mut ed.device.name).hint_text("e.g. Office AP"));
                                ui.end_row();
                                ui.label("Host / IP");
                                ui.add(TextEdit::singleline(&mut ed.device.host).hint_text("192.168.88.1"));
                                ui.end_row();
                                ui.label("Connection");
                                ui.horizontal(|ui| {
                                    ui.add(
                                        TextEdit::singleline(&mut ed.device.connection)
                                            .hint_text("e.g. WireGuard / Public IP"),
                                    );
                                    ui.menu_button("▼", |ui| {
                                        for c in CONNECTIONS {
                                            if ui.button(*c).clicked() {
                                                ed.device.connection = c.to_string();
                                                ui.close();
                                            }
                                        }
                                    });
                                });
                                ui.end_row();
                                ui.label("Protocol");
                                ui.vertical(|ui| {
                                    let mut proto = ed.device.proto();
                                    for p in Proto::ALL {
                                        ui.radio_value(&mut proto, p, p.label());
                                    }
                                    ed.device.set_proto(proto);
                                    ui.weak("RouterOS v6 needs API or API-SSL.");
                                });
                                ui.end_row();
                                ui.label("Port");
                                let default_port = ed.device.default_port().to_string();
                                ui.add(TextEdit::singleline(&mut ed.port_text).hint_text(default_port));
                                ui.end_row();
                                ui.label("Username");
                                ui.text_edit_singleline(&mut ed.device.username);
                                ui.end_row();
                                ui.label("Password");
                                ui.add(
                                    TextEdit::singleline(&mut ed.password)
                                        .password(true)
                                        .hint_text(if ed.is_new { "" } else { "leave empty to keep current" }),
                                );
                                ui.end_row();
                            });
                        if !ed.device.https {
                            ui.label(
                                RichText::new("⚠ Unencrypted: use it only over WireGuard/VPN or a trusted LAN.")
                                    .color(ui.visuals().warn_fg_color),
                            );
                        }
                        if let Some(e) = &ed.error {
                            ui.colored_label(ui.visuals().error_fg_color, e);
                        }
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            save = ui.button("Save").clicked();
                            cancel = ui.button("Cancel").clicked();
                        });
                    });
                (save, cancel || !open)
            }
        };
        if save {
            self.save_editor();
        } else if close {
            self.editor = None;
        }
    }

    fn rename_window(&mut self, ctx: &egui::Context) {
        let Some((id, name)) = self.rename.as_mut() else {
            return;
        };
        let mut ok = false;
        let mut cancel = false;
        egui::Window::new("Rename client")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let resp = ui.text_edit_singleline(name);
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    ok = true;
                }
                ui.horizontal(|ui| {
                    ok |= ui.button("OK").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if ok && !name.trim().is_empty() {
            let (id, name) = (id.clone(), name.trim().to_string());
            if let Some(c) = self.client_mut(&id) {
                c.name = name;
            }
            self.rename = None;
            self.save();
        } else if cancel {
            self.rename = None;
        }
    }

    fn confirm_window(&mut self, ctx: &egui::Context) {
        let Some(c) = &self.confirm else { return };
        let text = match c {
            Confirm::DeleteClient(id) => {
                let c = self.store.clients.iter().find(|c| &c.id == id);
                format!(
                    "Delete client \"{}\" and its {} device(s) from this app?\nNothing is changed on the routers.",
                    c.map(|c| c.name.as_str()).unwrap_or("?"),
                    c.map(|c| c.devices.len()).unwrap_or(0)
                )
            }
            Confirm::DeleteDevice { client_id, device_id } => {
                let name = self
                    .store
                    .clients
                    .iter()
                    .find(|c| &c.id == client_id)
                    .and_then(|c| c.devices.iter().find(|d| &d.id == device_id))
                    .map(|d| d.name.clone())
                    .unwrap_or_default();
                format!("Remove device \"{name}\" from this app?\nNothing is changed on the router.")
            }
            Confirm::Secure(d) => {
                let (service, plain) = if d.api { ("api-ssl", "api") } else { ("www-ssl", "www") };
                format!(
                    "On \"{}\" the app will:\n\
                     1. create a local CA \"mt-overseer-ca\" and a certificate \"mt-overseer-https\" (once),\n\
                     2. enable {service} with it, limited to the same addresses as {plain} or Winbox,\n\
                     3. connect over {service} and switch this device to it,\n\
                     4. {}\n\n\
                     Firewall rules are not changed. On old devices, signing can take a minute.",
                    d.name,
                    if d.api {
                        format!("{plain} stays enabled: turn it off yourself once {service} works.")
                    } else {
                        format!("disable plain {plain} (HTTP) once {service} works.")
                    }
                )
            }
            Confirm::InstallUpdate(d, what) => format!(
                "Update RouterOS on \"{}\" ({what})?\n\n\
                 The router downloads the update and REBOOTS to install it.\n\
                 It will be offline for a few minutes. Make a backup first.",
                d.name
            ),
            Confirm::UpgradeFirmware(d, what) => format!(
                "Upgrade RouterBOARD firmware on \"{}\" ({what})?\n\n\
                 The router writes the new firmware and REBOOTS.\n\
                 It will be offline for a minute or two.",
                d.name
            ),
            Confirm::PushAll(devs) => format!(
                "Push ALL Basic settings to {} device(s)?\n\n{}\n\n\
NTP, Cloud, Logging, SI script + scheduler, user, RoMON, then the ticked IP services are disabled.",
                devs.len(),
                devs.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", ")
            ),
        };
        let ok_label = match c {
            Confirm::Secure(_) => "Enable",
            Confirm::InstallUpdate(..) => "Install and reboot",
            Confirm::UpgradeFirmware(..) => "Upgrade and reboot",
            Confirm::PushAll(_) => "Push all",
            _ => "Delete",
        };
        let mut yes = false;
        let mut no = false;
        egui::Window::new("Confirm")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(text);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    yes = ui.button(ok_label).clicked();
                    no = ui.button("Cancel").clicked();
                });
            });
        if yes {
            if let Some(c) = self.confirm.take() {
                self.confirmed(ctx, c);
            }
        } else if no {
            self.confirm = None;
        }
    }
}

/// A short red error; the full text shows on hover.
fn error_label(ui: &mut egui::Ui, e: &str) {
    let short: String = e.chars().take(60).collect();
    let short = if short.len() < e.len() { format!("{short}…") } else { short };
    ui.colored_label(ui.visuals().error_fg_color, format!("● {short}"))
        .on_hover_text(e);
}

/// Update-check error for the table: just "Timeout" when the router did not answer
/// (the full text is in the log and on hover).
fn update_error_label(ui: &mut egui::Ui, e: &str) {
    let l = e.to_lowercase();
    if l.contains("timed out") || l.contains("timeout") {
        ui.colored_label(ui.visuals().error_fg_color, "● Timeout").on_hover_text(e);
    } else {
        error_label(ui, e);
    }
}

/// A striped table whose columns can be dragged wider/narrower; widths are remembered
/// (egui memory is saved by eframe). Scrolling is left to the surrounding `tinted_table`.
/// WiFi tab: one row per interface. SSID, country and enabled state are edited in place;
/// a row's Push button sends only what was changed on that row.
fn wifi_table(
    ui: &mut egui::Ui,
    devices: &[Device],
    selected: &HashSet<String>,
    wifi: &mut HashMap<String, WifiState>,
    actions: &mut Vec<Action>,
) {
    const ROW_H: f32 = 30.0;
    let mut table = resizable_table(ui, "wifi_table").column(Column::exact(26.0));
    for w in [120.0, 150.0, 100.0, 110.0, 90.0, 170.0, 160.0, 140.0] {
        table = table.column(Column::initial(w).at_least(50.0).clip(true));
    }
    table
        .column(Column::remainder().at_least(220.0))
        .header(ROW_H, |mut r| {
            r.col(|ui| {
                let ids: Vec<String> = devices.iter().map(|d| d.id.clone()).collect();
                let mut all = ids.iter().all(|id| selected.contains(id));
                if ui.checkbox(&mut all, "").on_hover_text("Select all").changed() {
                    actions.push(Action::SetSelected(ids, all));
                }
            });
            for h in ["Device", "Interface", "Band", "Channel width", "Mode", "SSID", "Country", "State", ""] {
                r.col(|ui| {
                    ui.strong(h);
                });
            }
        })
        .body(|mut body| {
            for d in devices {
                let device_cells = |row: &mut egui_extras::TableRow, first: bool, actions: &mut Vec<Action>| {
                    row.col(|ui| {
                        if first {
                            let mut checked = selected.contains(&d.id);
                            if ui.checkbox(&mut checked, "").changed() {
                                actions.push(Action::SetSelected(vec![d.id.clone()], checked));
                            }
                        }
                    });
                    row.col(|ui| {
                        if first {
                            ui.label(&d.name);
                        }
                    });
                };
                let rows = match wifi.get_mut(&d.id) {
                    Some(WifiState::Loaded(rows)) if !rows.is_empty() => rows,
                    other => {
                        body.row(ROW_H, |mut row| {
                            device_cells(&mut row, true, actions);
                            row.col(|ui| match other {
                                None => {
                                    ui.weak("Not read yet");
                                }
                                Some(WifiState::Loading) => {
                                    ui.spinner();
                                    ui.label("Reading");
                                }
                                Some(WifiState::Failed(e)) => error_label(ui, e),
                                Some(WifiState::Loaded(_)) => {
                                    ui.weak("No WiFi interfaces");
                                }
                            });
                            for _ in 0..7 {
                                row.col(|_| {});
                            }
                        });
                        continue;
                    }
                };
                for (i, w) in rows.iter_mut().enumerate() {
                    body.row(ROW_H, |mut row| {
                        device_cells(&mut row, i == 0, actions);
                        let virt = w.iface.is_virtual();
                        row.col(|ui| {
                            let r = ui.label(&w.iface.name);
                            if let Some(m) = &w.iface.master_interface {
                                r.on_hover_text(format!("Virtual interface on {m}"));
                                ui.weak("virtual");
                            }
                        });
                        row.col(|ui| {
                            ui.label(w.iface.band_label());
                        });
                        row.col(|ui| {
                            ui.label(&w.iface.width);
                        });
                        row.col(|ui| {
                            ui.label(&w.iface.mode);
                        });
                        row.col(|ui| {
                            let width = ui.available_width();
                            ui.add(TextEdit::singleline(&mut w.ssid).desired_width(width));
                        });
                        row.col(|ui| {
                            if virt {
                                ui.weak(&w.country).on_hover_text("Follows the master interface");
                                return;
                            }
                            let width = (ui.available_width() - 8.0).max(60.0);
                            let shown = if w.country.is_empty() { "—" } else { w.country.as_str() };
                            egui::ComboBox::from_id_salt(("wifi_country", &d.id, &w.iface.name))
                                .selected_text(shown)
                                .width(width)
                                .height(300.0)
                                .show_ui(ui, |ui| {
                                    let current = w.iface.country.clone();
                                    if !current.is_empty()
                                        && !COUNTRIES.iter().any(|c| c.eq_ignore_ascii_case(&current))
                                    {
                                        ui.selectable_value(&mut w.country, current.clone(), &current);
                                    }
                                    for c in COUNTRIES {
                                        let on = w.country.eq_ignore_ascii_case(c);
                                        if ui.selectable_label(on, *c).clicked() {
                                            w.country = c.to_string();
                                        }
                                    }
                                });
                        });
                        row.col(|ui| {
                            ui.checkbox(&mut w.enabled, "")
                                .on_hover_text("Enabled (untick to disable the interface)");
                            if w.iface.disabled {
                                ui.weak("disabled");
                            } else if w.iface.running {
                                ui.colored_label(GREEN, "● running");
                            } else {
                                ui.colored_label(AMBER, "● not running");
                            }
                        });
                        row.col(|ui| {
                            let edit = w.edit();
                            let changed = edit.ssid.is_some() || edit.country.is_some() || edit.disabled.is_some();
                            let len = w.ssid.len();
                            let valid = (1..=32).contains(&len);
                            let busy = matches!(w.push, Some(ApplyState::Applying));
                            let btn = ui
                                .add_enabled(changed && valid && !busy, egui::Button::new("Push").small())
                                .on_hover_text("Send this row's changes to the router")
                                .on_disabled_hover_text(if !valid {
                                    "SSID must be 1–32 characters"
                                } else {
                                    "Change SSID, country or the enabled box first"
                                });
                            if btn.clicked() {
                                actions.push(Action::PushWifi(d.clone(), w.iface.clone(), edit));
                            }
                            match &w.push {
                                Some(ApplyState::Applying) => {
                                    ui.spinner();
                                }
                                Some(ApplyState::Failed(e)) => error_label(ui, e),
                                _ if changed => {
                                    ui.colored_label(AMBER, "● changed");
                                }
                                Some(ApplyState::Done(t)) => {
                                    ui.colored_label(GREEN, format!("✔ {t}"));
                                }
                                None => {}
                            }
                        });
                    });
                }
            }
        });
}

fn resizable_table<'a>(ui: &'a mut egui::Ui, id: &str) -> TableBuilder<'a> {
    TableBuilder::new(ui)
        .id_salt(id)
        .striped(true)
        .resizable(true)
        .vscroll(false)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
}

/// Light blue-gray behind all tables (Overview, WiFi, Updates, Log).
fn table_tint(ui: &egui::Ui) -> Color32 {
    let _ = ui;
    crate::theme::TINT

}

/// A scrollable table area on a tinted background; the rows themselves sit on the
/// panel color so their light/dark stripes stay easy to tell apart.
fn tinted_table(ui: &mut egui::Ui, id: &str, add: impl FnOnce(&mut egui::Ui)) {
    let tint = table_tint(ui);
    let rows_bg = ui.visuals().panel_fill;
    egui::Frame::new().fill(tint).inner_margin(8.0).corner_radius(4.0).show(ui, |ui| {
        egui::ScrollArea::both().id_salt(id).auto_shrink([false, false]).show(ui, |ui| {
            egui::Frame::new().fill(rows_bg).inner_margin(4.0).corner_radius(3.0).show(ui, add);
        });
    });
}

impl eframe::App for OverseerApp {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        while let Ok(msg) = self.rx.try_recv() {
            self.handle(ctx, msg);
        }
        // Every status-bar message goes to the log once.
        let current = match (&self.error, &self.notice) {
            (Some(e), _) => Some(format!("ERROR {e}")),
            (None, Some(n)) => Some(n.clone()),
            _ => None,
        };
        if current != self.last_logged {
            if let Some(line) = &current {
                self.log.add(line);
            }
            self.last_logged = current;
        }

        let mut actions = Vec::new();

        egui::Panel::bottom("status_bar").show(root, |ui| {
            ui.horizontal(|ui| {
                if self.app_update_badge(ui).clicked() {
                    actions.push(Action::OpenSettings);
                }
                if ui.small_button("Log").on_hover_text("Show the last 1000 log lines").clicked() {
                    actions.push(Action::OpenLog);
                }
                let msg = match (&self.error, &self.notice) {
                    (Some(e), _) => Some(RichText::new(e).color(ui.visuals().error_fg_color)),
                    (None, Some(n)) => Some(RichText::new(n).color(GREEN)),
                    (None, None) => None,
                };
                match msg {
                    Some(text) => {
                        if ui.small_button("✕").clicked() {
                            actions.push(Action::DismissError);
                        }
                        let l = ui.add(egui::Label::new(text).truncate().sense(egui::Sense::click()));
                        if l.on_hover_text("Click to open the log").clicked() {
                            actions.push(Action::OpenLog);
                        }
                    }
                    None => {
                        ui.weak(format!("Data file: {}", Store::path().display()));
                    }
                }
            });
        });

        egui::Panel::left("clients")
            .resizable(true)
            .default_size(230.0)
            .size_range(170.0..=450.0)
            .show(root, |ui| self.clients_panel(ui, &mut actions));

        egui::CentralPanel::default().show(root, |ui| self.devices_panel(ui, &mut actions));

        for a in actions {
            self.apply(ctx, a);
        }

        self.device_editor_window(ctx);
        self.rename_window(ctx);
        self.updates_window(ctx);
        self.log_window(ctx);
        self.confirm_window(ctx);
        self.winbox_path_window(ctx);
        self.settings_window(ctx);
    }
}

impl OverseerApp {
    /// The status-bar circle for the app's own version: click it to open Settings.
    fn app_update_badge(&self, ui: &mut egui::Ui) -> egui::Response {
        let v = selfupdate::VERSION;
        let (color, tip) = match &self.app_update {
            AppUpdate::Idle => (Color32::GRAY, format!("v{v}: not checked for updates")),
            AppUpdate::Checking => (Color32::GRAY, format!("v{v}: checking GitHub…")),
            AppUpdate::UpToDate(_) => (GREEN, format!("v{v}: up to date")),
            AppUpdate::Available(r) => (AMBER, format!("v{v}: version {} is available", r.version)),
            AppUpdate::Installing(r) => (AMBER, format!("Installing {}…", r.version)),
            AppUpdate::Installed(r) => (BLUE, format!("{} installed: restart to use it", r.version)),
            AppUpdate::Failed(e) => (Color32::GRAY, format!("v{v}: update check failed: {e}")),
        };
        let busy = matches!(self.app_update, AppUpdate::Checking | AppUpdate::Installing(_));
        let resp = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if busy {
                    ui.add(egui::Spinner::new().size(12.0));
                } else {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 5.0, color);
                }
                ui.weak(format!("v{v}"));
            })
            .response
            .interact(egui::Sense::click());
        resp.on_hover_text(format!("{tip}\nClick for Settings"))
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let mut open = true;
        let (mut check, mut install, mut restart, mut save) = (false, None, false, false);
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(460.0)
            .show(ctx, |ui| {
                ui.heading("About");
                egui::Grid::new("about").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
                    ui.strong("Application");
                    ui.label(format!("MT Overseer {}", selfupdate::VERSION));
                    ui.end_row();
                    ui.strong("Author");
                    ui.label(selfupdate::AUTHOR);
                    ui.end_row();
                    ui.strong("Source code");
                    ui.hyperlink_to(
                        format!("github.com/{}", selfupdate::REPO),
                        format!("https://github.com/{}", selfupdate::REPO),
                    );
                    ui.end_row();
                    ui.strong("License");
                    ui.label(selfupdate::LICENSE);
                    ui.end_row();
                    ui.strong("Built with");
                    ui.label("Rust, egui/eframe");
                    ui.end_row();
                });

                ui.separator();
                ui.heading("App updates");
                match &self.app_update {
                    AppUpdate::Idle => {
                        ui.weak("Not checked yet.");
                    }
                    AppUpdate::Checking => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Checking GitHub…");
                        });
                    }
                    AppUpdate::UpToDate(r) => {
                        ui.colored_label(GREEN, format!("● Up to date (latest release {})", r.version));
                    }
                    AppUpdate::Available(r) => {
                        ui.colored_label(AMBER, format!("● Version {} is available", r.version));
                        if !r.notes.is_empty() {
                            egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| ui.label(&r.notes));
                        }
                        ui.horizontal(|ui| {
                            if ui.add_enabled(r.can_install(), egui::Button::new("Download and install")).clicked() {
                                install = Some(r.clone());
                            }
                            ui.hyperlink_to("Release page", &r.url);
                        });
                    }
                    AppUpdate::Installing(r) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(format!("Downloading {}…", r.version));
                        });
                    }
                    AppUpdate::Installed(r) => {
                        ui.colored_label(BLUE, format!("● {} installed.", r.version));
                        restart = ui.button("Restart now").clicked();
                    }
                    AppUpdate::Failed(e) => {
                        ui.colored_label(ui.visuals().error_fg_color, format!("● {e}"));
                    }
                }
                ui.horizontal(|ui| {
                    check = ui.button("Check now").clicked();
                    save = ui.checkbox(&mut self.store.auto_update_check, "Check at start-up").changed();
                });

                ui.separator();
                ui.heading("Winbox");
                ui.horizontal(|ui| {
                    let p = if self.store.winbox_path.is_empty() { "(found automatically)" } else { &self.store.winbox_path };
                    ui.label(p);
                    if ui.small_button("Change…").clicked() {
                        self.winbox_dialog = Some(self.store.winbox_path.clone());
                    }
                });

                ui.separator();
                ui.heading("Data");
                ui.label(format!("Clients and devices: {}", Store::path().display()));
                ui.label("Passwords: Windows Credential Manager (this Windows user only)");
                ui.label(format!("Backups: {}", backups_dir().display()));
            });
        self.settings_open = open;
        if save {
            self.save();
        }
        if check {
            self.check_app_update(ctx);
        }
        if let Some(r) = install {
            self.install_app_update(ctx, r);
        }
        if restart {
            match selfupdate::restart() {
                Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Err(e) => self.error = Some(format!("Could not restart: {e}")),
            }
        }
    }
}

/// A full-width selectable client row: name on the left, "(n)" device count at the right edge.
fn client_row(ui: &mut egui::Ui, selected: bool, name: &str, count: usize) -> egui::Response {
    let size = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let vis = ui.style().interact_selectable(&resp, selected);
        if selected || resp.hovered() || resp.has_focus() {
            ui.painter().rect_filled(rect, vis.corner_radius, vis.weak_bg_fill);
        }
        let font = egui::TextStyle::Button.resolve(ui.style());
        let pad = ui.spacing().button_padding.x;
        let count_g = ui.painter().layout_no_wrap(format!("({count})"), font.clone(), ui.visuals().weak_text_color());
        let count_pos = egui::pos2(rect.right() - pad - count_g.size().x, rect.center().y - count_g.size().y / 2.0);
        ui.painter().galley(count_pos, count_g, ui.visuals().weak_text_color());
        let name_clip = egui::Rect::from_min_max(rect.min, egui::pos2(count_pos.x - 6.0, rect.max.y));
        ui.painter().with_clip_rect(name_clip.intersect(ui.clip_rect())).text(
            egui::pos2(rect.left() + pad, rect.center().y),
            egui::Align2::LEFT_CENTER,
            name,
            font,
            vis.text_color(),
        );
    }
    resp
}

/// Look for Winbox in the usual places, preferring Winbox 4 (`WinBox.exe`).
fn find_winbox() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    let mut roots: Vec<PathBuf> = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Ok(v) = std::env::var(var) {
            roots.push(PathBuf::from(v));
        }
    }
    if let Some(home) = dirs::home_dir() {
        roots.push(home);
    }
    let mut found: Vec<PathBuf> = Vec::new();
    fn walk(dir: &std::path::Path, depth: u32, found: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() && depth > 0 {
                let name = e.file_name().to_string_lossy().to_lowercase();
                // Skip big trees that never hold Winbox.
                if name.starts_with('.') || ["appdata", "windows", "node_modules", "microsoft"].contains(&name.as_str()) {
                    continue;
                }
                walk(&p, depth - 1, found);
            } else if ft.is_file() {
                let name = e.file_name().to_string_lossy().to_lowercase();
                if name == "winbox.exe" || name == "winbox64.exe" {
                    found.push(p);
                }
            }
        }
    }
    for r in &roots {
        walk(r, 3, &mut found);
    }
    found.sort_by_key(|p| p.file_name().map(|n| n != "WinBox.exe").unwrap_or(true));
    found.into_iter().next()
}

// ---------------------------------------------------------------------------
// Updates window (checking only)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Default)]
enum Show {
    #[default]
    All,
    NeedsUpdate,
    Errors,
    NotChecked,
}

impl Show {
    const ALL: [Show; 4] = [Show::All, Show::NeedsUpdate, Show::Errors, Show::NotChecked];

    fn label(self) -> &'static str {
        match self {
            Show::All => "All devices",
            Show::NeedsUpdate => "Needs an update",
            Show::Errors => "Errors / unknown",
            Show::NotChecked => "Not checked",
        }
    }
}

#[derive(Default)]
struct UpdatesView {
    filter: String,
    show: Show,
}

/// "5 min ago", "3 h ago", …
fn ago(t: u64) -> String {
    let s = now_secs().saturating_sub(t);
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86_399 => format!("{} h ago", s / 3600),
        _ => format!("{} d ago", s / 86_400),
    }
}

impl OverseerApp {
    fn updates_window(&mut self, ctx: &egui::Context) {
        if !self.updates_open {
            return;
        }
        let mut open = true;
        let mut to_check: Vec<Device> = Vec::new();
        let mut ask: Option<Confirm> = None;
        let mut to_backup: Vec<(String, Device, bool)> = Vec::new();
        let total: usize = self.store.clients.iter().map(|c| c.devices.len()).sum();
        let warn = ctx.global_style().visuals.warn_fg_color;

        // Rows that pass the filter.
        let needle = self.updates_view.filter.trim().to_lowercase();
        let show = self.updates_view.show;
        let mut rows: Vec<(&str, &Device, Option<&UpdateCheck>)> = Vec::new();
        for c in &self.store.clients {
            for d in &c.devices {
                let check = self.update_cache.devices.get(&d.id);
                let info = check.and_then(|ch| ch.result.as_ref().ok());
                if !needle.is_empty() {
                    let mut hay = format!("{} {} {} {}", c.name, d.name, d.host, d.connection);
                    if let Some(i) = info {
                        hay.push_str(&format!(" {} {} {}", i.identity, i.board, i.installed));
                    }
                    if !hay.to_lowercase().contains(&needle) {
                        continue;
                    }
                }
                let keep = match show {
                    Show::All => true,
                    Show::NeedsUpdate => info.is_some_and(|i| i.update_available() || i.firmware_pending()),
                    Show::Errors => check.is_some() && info.is_none_or(|i| i.latest.is_none()),
                    Show::NotChecked => check.is_none(),
                };
                if keep {
                    rows.push((&c.name, d, check));
                }
            }
        }

        egui::Window::new("Updates")
            .open(&mut open)
            .resizable(true)
            .collapsible(false)
            .default_size([1050.0, 520.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.add_enabled(total > 0, egui::Button::new(format!("Check all ({total})"))).clicked() {
                        to_check = self.store.clients.iter().flat_map(|c| c.devices.clone()).collect();
                    }
                    if ui
                        .add_enabled(!rows.is_empty(), egui::Button::new(format!("Check shown ({})", rows.len())))
                        .clicked()
                    {
                        to_check = rows.iter().map(|r| r.1.clone()).collect();
                    }
                    ui.separator();
                    ui.add(
                        TextEdit::singleline(&mut self.updates_view.filter)
                            .hint_text("Filter: client, device, board, version…")
                            .desired_width(230.0),
                    );
                    egui::ComboBox::from_id_salt("updates_show")
                        .selected_text(self.updates_view.show.label())
                        .show_ui(ui, |ui| {
                            for s in Show::ALL {
                                ui.selectable_value(&mut self.updates_view.show, s, s.label());
                            }
                        });
                    if !self.update_pending.is_empty() {
                        ui.separator();
                        ui.spinner();
                        ui.label(format!("Checking {} device(s)…", self.update_pending.len()));
                    }
                    ui.separator();
                    if ui.button("Backups folder").on_hover_text(backups_dir().display().to_string()).clicked() {
                        let dir = backups_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        let _ = std::process::Command::new("explorer").arg(dir).spawn();
                    }
                });
                ui.weak("Check only reads versions. RSC / BACKUP save a backup on the router and, on RouterOS 7.13+, download it to Documents\\MT Overseer Backups. Install / Firmware ask first, then reboot the router.");
                ui.separator();

                tinted_table(ui, "updates_scroll", |ui| {
                    const ROW_H: f32 = 30.0;
                    let mut table = resizable_table(ui, "updates_table");
                    for w in [120.0, 140.0, 120.0, 80.0, 90.0, 90.0, 130.0, 170.0, 100.0, 90.0] {
                        table = table.column(Column::initial(w).at_least(50.0).clip(true));
                    }
                    table
                        .column(Column::remainder().at_least(300.0))
                        .header(ROW_H, |mut r| {
                            for h in [
                                "Client", "Device", "Board", "Channel", "Installed", "Latest", "Firmware",
                                "Status", "Last checked", "Backup", "",
                            ] {
                                r.col(|ui| {
                                    ui.strong(h);
                                });
                            }
                        })
                        .body(|mut body| {
                            for (client, d, check) in &rows {
                                let pending = self.update_pending.contains(&d.id);
                                let upgrade = self.upgrades.get(&d.id);
                                let busy = pending || matches!(upgrade, Some(Upgrade::Running(_)));
                                let info = check.and_then(|c| c.result.as_ref().ok());
                                body.row(ROW_H, |mut row| {
                                    row.col(|ui| {
                                        ui.label(*client);
                                    });
                                    row.col(|ui| {
                                        ui.label(&d.name).on_hover_text(d.display_addr());
                                    });
                                    let dash = |ui: &mut egui::Ui| {
                                        ui.weak("—");
                                    };
                                    match info {
                                        Some(u) => {
                                            row.col(|ui| {
                                                ui.label(&u.board);
                                            });
                                            row.col(|ui| {
                                                ui.label(&u.channel);
                                            });
                                            row.col(|ui| {
                                                ui.label(&u.installed);
                                            });
                                            row.col(|ui| match &u.latest {
                                                Some(l) if u.update_available() => {
                                                    ui.colored_label(warn, l);
                                                }
                                                Some(l) => {
                                                    ui.label(l);
                                                }
                                                None => {
                                                    ui.weak("?");
                                                }
                                            });
                                            row.col(|ui| match (&u.fw_current, &u.fw_upgrade) {
                                                (Some(c), Some(up)) if u.firmware_pending() => {
                                                    ui.colored_label(warn, format!("{c} → {up}"));
                                                }
                                                (Some(c), _) => {
                                                    ui.label(c);
                                                }
                                                _ => dash(ui),
                                            });
                                        }
                                        None => {
                                            for _ in 0..5 {
                                                row.col(dash);
                                            }
                                        }
                                    }
                                    row.col(|ui| {
                                        if pending {
                                            checking(ui);
                                        } else if let (Some(up), Some(_)) = (upgrade, info) {
                                            upgrade_label(ui, up);
                                        } else {
                                            match check.map(|c| &c.result) {
                                                Some(Ok(u)) => {
                                                    let mut parts = Vec::new();
                                                    if u.update_available() {
                                                        parts.push("RouterOS update");
                                                    }
                                                    if u.firmware_pending() {
                                                        parts.push("firmware upgrade");
                                                    }
                                                    let resp = if !parts.is_empty() {
                                                        ui.colored_label(warn, format!("⬆ {}", parts.join(" + ")))
                                                    } else if u.latest.is_none() {
                                                        ui.colored_label(ui.visuals().error_fg_color, "? Latest unknown")
                                                    } else {
                                                        ui.colored_label(GREEN, "● Up to date")
                                                    };
                                                    if !u.note.is_empty() {
                                                        resp.on_hover_text(&u.note);
                                                    }
                                                }
                                                Some(Err(e)) => update_error_label(ui, e),
                                                None => {
                                                    ui.weak("Not checked");
                                                }
                                            }
                                        }
                                    });
                                    row.col(|ui| {
                                        match check {
                                            Some(c) => ui.label(ago(c.checked_at)),
                                            None => ui.weak("never"),
                                        };
                                    });
                                    row.col(|ui| {
                                        match self.update_cache.backups.get(&d.id) {
                                            Some(b) => ui
                                                .colored_label(GREEN, format!("✔ {}", ago(b.at)))
                                                .on_hover_text(format!(".backup downloaded to {}", b.path)),
                                            None => ui.weak("—").on_hover_text("No .backup downloaded yet"),
                                        };
                                    });
                                    row.col(|ui| {
                                        if ui.add_enabled(!busy, egui::Button::new("Check").small()).clicked() {
                                            to_check.push((*d).clone());
                                        }
                                        if ui
                                            .add_enabled(!busy, egui::Button::new("RSC").small())
                                            .on_hover_text("Save a configuration export (.rsc) in the router's Files and download it to the PC")
                                            .clicked()
                                        {
                                            to_backup.push((client.to_string(), (*d).clone(), false));
                                        }
                                        if ui
                                            .add_enabled(!busy, egui::Button::new("BACKUP").small())
                                            .on_hover_text("Save a binary backup (.backup) in the router's Files and download it to the PC")
                                            .clicked()
                                        {
                                            to_backup.push((client.to_string(), (*d).clone(), true));
                                        }
                                        let Some(u) = info else { return };
                                        if let Some(l) = u.latest.as_ref().filter(|_| u.update_available()) {
                                            let same_major = l.split('.').next() == u.installed.split('.').next();
                                            let what = format!("{} → {l}", u.installed);
                                            let b = ui
                                                .add_enabled(!busy && same_major, egui::Button::new("Install").small())
                                                .on_hover_text(format!("Download and install RouterOS {what}, then reboot"))
                                                .on_disabled_hover_text("A major upgrade (v6 → v7) is not done from here");
                                            if b.clicked() {
                                                ask = Some(Confirm::InstallUpdate((*d).clone(), what));
                                            }
                                        }
                                        if let (Some(c), Some(up)) = (&u.fw_current, &u.fw_upgrade) {
                                            if u.firmware_pending() {
                                                let what = format!("{c} → {up}");
                                                let b = ui
                                                    .add_enabled(!busy, egui::Button::new("Firmware").small())
                                                    .on_hover_text(format!("Upgrade firmware {what}, then reboot"));
                                                if b.clicked() {
                                                    ask = Some(Confirm::UpgradeFirmware((*d).clone(), what));
                                                }
                                            }
                                        }
                                    });
                                });
                            }
                        });
                    if rows.is_empty() {
                        ui.weak(if total == 0 { "No devices yet." } else { "No devices match the filter." });
                    }
                });
            });

        self.updates_open = open;
        if ask.is_some() {
            self.confirm = ask;
        }
        if !to_check.is_empty() {
            self.check_updates(ctx, to_check);
        }
        for (client, d, binary) in to_backup {
            let what = if binary { "Saving backup…" } else { "Exporting .rsc…" };
            self.upgrades.insert(d.id.clone(), Upgrade::Running(what));
            self.run(
                ctx,
                d,
                move |ros| {
                    let (file, size) = if binary { ros.backup_binary()? } else { ros.backup_rsc()? };
                    let data = ros
                        .download_file(&file, size)
                        .map_err(|e| format!("Saved {file} on the router, but could not download it: {e}"))?;
                    let Some(data) = data else {
                        return Ok(BackupDone {
                            note: format!("Saved {file} on the router (downloading needs RouterOS 7.13+)"),
                            downloaded: None,
                        });
                    };
                    let dir = backups_dir().join(safe_name(&client));
                    let local = dir.join(file.rsplit('/').next().unwrap_or(&file));
                    std::fs::create_dir_all(&dir)
                        .and_then(|_| std::fs::write(&local, &data))
                        .map_err(|e| format!("Saved {file} on the router, but could not write {}: {e}", local.display()))?;
                    Ok(BackupDone {
                        note: format!("Saved {file} on the router and in {} ({} bytes)", local.display(), data.len()),
                        downloaded: binary.then(|| local.display().to_string()),
                    })
                },
                Msg::BackedUp,
            );
        }
    }

    fn log_window(&mut self, ctx: &egui::Context) {
        let mut open = self.log_open;
        egui::Window::new("Log")
            .open(&mut open)
            .resizable(true)
            .collapsible(false)
            .default_size([900.0, 480.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(format!("Last {} lines, kept in {}", self.log.lines.len(), Log::path().display()));
                    if ui.small_button("Open file").clicked() {
                        let _ = std::process::Command::new("notepad").arg(Log::path()).spawn();
                    }
                    if ui.small_button("Copy all").clicked() {
                        let all: Vec<&str> = self.log.lines.iter().map(String::as_str).collect();
                        ui.ctx().copy_text(all.join("\n"));
                    }
                });
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut self.log_filter)
                            .hint_text("Filter: device, date, text…")
                            .desired_width(260.0),
                    );
                    if !self.log_filter.is_empty() && ui.small_button("✕").clicked() {
                        self.log_filter.clear();
                    }
                });
                ui.separator();

                let filter = self.log_filter.to_lowercase();
                let rows: Vec<&String> = self
                    .log
                    .lines
                    .iter()
                    .filter(|l| filter.is_empty() || l.to_lowercase().contains(&filter))
                    .collect();
                let text_color = ui.visuals().text_color();
                let error_color = ui.visuals().error_fg_color;
                egui::Frame::new().fill(table_tint(ui)).inner_margin(8.0).corner_radius(4.0).show(ui, |ui| {
                log_row(ui, 0, ["Date", "Time", "Message"], ui.visuals().strong_text_color(), true);
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show_rows(ui, LOG_ROW_H, rows.len(), |ui, range| {
                        for i in range {
                            let line = rows[i].as_str();
                            // "YYYY-MM-DD HH:MM:SS  message"
                            let (date, time, msg) = match (line.get(..10), line.get(11..19), line.get(19..)) {
                                (Some(d), Some(t), Some(m)) if line.as_bytes().get(4) == Some(&b'-') => {
                                    (d, t, m.trim_start())
                                }
                                _ => ("", "", line),
                            };
                            let (msg, color) = match msg.strip_prefix("ERROR ") {
                                Some(m) => (m, error_color),
                                None => (msg, text_color),
                            };
                            log_row(ui, i, [date, time, msg], color, false).on_hover_text(msg);
                        }
                    });
                });
            });
        self.log_open = open;
    }
}

const LOG_ROW_H: f32 = 22.0;

/// One log table row: Date | Time | Message, with grid lines and zebra stripes.
fn log_row(ui: &mut egui::Ui, i: usize, cells: [&str; 3], color: Color32, header: bool) -> egui::Response {
    const COLS: [f32; 2] = [96.0, 76.0];
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, LOG_ROW_H), egui::Sense::hover());
    let p = ui.painter_at(rect);
    let v = ui.visuals();
    // Rows sit on the panel color (the window behind is tinted); odd rows get the stripe.
    p.rect_filled(rect, 0.0, v.panel_fill);
    if header || i % 2 == 1 {
        p.rect_filled(rect, 0.0, v.faint_bg_color);
    }
    let stroke = v.widgets.noninteractive.bg_stroke;
    if header {
        p.hline(rect.x_range(), rect.top() + 0.5, stroke);
    }
    p.hline(rect.x_range(), rect.bottom() - 0.5, stroke);
    p.vline(rect.left() + 0.5, rect.y_range(), stroke);
    p.vline(rect.right() - 0.5, rect.y_range(), stroke);
    let font = if header { egui::FontId::proportional(13.0) } else { egui::FontId::monospace(12.0) };
    let mut x = rect.left();
    for (k, text) in cells.iter().enumerate() {
        let cw = if k < 2 { COLS[k] } else { rect.right() - x };
        let cell = egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(cw, LOG_ROW_H));
        p.with_clip_rect(cell.shrink(2.0)).text(
            egui::pos2(x + 6.0, rect.center().y),
            Align2::LEFT_CENTER,
            *text,
            font.clone(),
            color,
        );
        x += cw;
        if k < 2 {
            p.vline(x - 0.5, rect.y_range(), stroke);
        }
    }
    resp
}


/// Documents\MT Overseer Backups: downloaded router backups, one folder per client.
fn backups_dir() -> std::path::PathBuf {
    dirs::document_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("MT Overseer Backups")
}

fn safe_name(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| if c.is_alphanumeric() || " -_.".contains(c) { c } else { '_' })
        .collect();
    let s = s.trim().trim_end_matches('.').to_string();
    if s.is_empty() { "_".into() } else { s }
}

fn checking(ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label("Checking");
    });
}

fn upgrade_label(ui: &mut egui::Ui, up: &Upgrade) {
    match up {
        Upgrade::Running(what) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(*what);
            });
        }
        Upgrade::Done(Ok(note)) => {
            ui.colored_label(GREEN, "↻ Rebooting").on_hover_text(note);
        }
        Upgrade::Done(Err(e)) => error_label(ui, e),
    }
}
