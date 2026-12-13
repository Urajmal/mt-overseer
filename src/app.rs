//! The main window: clients on the left, the selected client's devices on the right.

use crate::model::{Client, Device, Store};
use crate::routeros::{DeviceInfo, RouterOs};
use crate::secrets;
use eframe::egui::{self, Align2, Color32, RichText, TextEdit};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};

const GREEN: Color32 = Color32::from_rgb(60, 170, 90);

enum Status {
    Checking,
    Online(DeviceInfo),
    Failed(String),
}

/// Results coming back from background worker threads.
enum Msg {
    Info {
        device_id: String,
        result: Result<DeviceInfo, String>,
    },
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
    SetSelected(Vec<String>, bool),
    DismissError,
}

pub struct OverseerApp {
    store: Store,
    /// Set when the data file existed but could not be read: never overwrite it then.
    save_blocked: bool,
    error: Option<String>,
    selected_client: Option<String>,
    selected_devices: HashSet<String>,
    status: HashMap<String, Status>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    new_client_name: String,
    rename: Option<(String, String)>,
    editor: Option<DeviceEditor>,
    confirm: Option<Confirm>,
}

impl OverseerApp {
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = channel();
        let (store, error, save_blocked) = match Store::load() {
            Ok(s) => (s, None, false),
            Err(e) => (
                Store::default(),
                Some(format!("{e}. Changes will not be saved until this is fixed.")),
                true,
            ),
        };
        let selected_client = store.clients.first().map(|c| c.id.clone());
        Self {
            store,
            save_blocked,
            error,
            selected_client,
            selected_devices: HashSet::new(),
            status: HashMap::new(),
            tx,
            rx,
            new_client_name: String::new(),
            rename: None,
            editor: None,
            confirm: None,
        }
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

    /// Query each device in its own thread so a slow router never blocks the UI.
    fn test_devices(&mut self, ctx: &egui::Context, devices: Vec<Device>) {
        for device in devices {
            self.status.insert(device.id.clone(), Status::Checking);
            let tx = self.tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = secrets::get_password(&device.id)
                    .and_then(|pw| RouterOs::new(&device, pw.unwrap_or_default()))
                    .and_then(|ros| ros.info());
                let _ = tx.send(Msg::Info {
                    device_id: device.id,
                    result,
                });
                ctx.request_repaint();
            });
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
        if let Some(client) = self.client_mut(&ed.client_id) {
            match client.devices.iter_mut().find(|d| d.id == ed.device.id) {
                Some(existing) => *existing = ed.device,
                None => client.devices.push(ed.device),
            }
        }
        self.save();
    }

    fn apply(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::SelectClient(id) => {
                self.selected_client = Some(id);
                self.selected_devices.clear();
            }
            Action::AddClient => {
                let name = self.new_client_name.trim().to_string();
                if !name.is_empty() {
                    let client = Client::new(name);
                    self.selected_client = Some(client.id.clone());
                    self.selected_devices.clear();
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
            Action::Test(devices) => self.test_devices(ctx, devices),
            Action::SetSelected(ids, on) => {
                for id in ids {
                    if on {
                        self.selected_devices.insert(id);
                    } else {
                        self.selected_devices.remove(&id);
                    }
                }
            }
            Action::DismissError => self.error = None,
        }
    }

    fn confirmed(&mut self, c: Confirm) {
        match c {
            Confirm::DeleteClient(id) => {
                if let Some(pos) = self.store.clients.iter().position(|c| c.id == id) {
                    let client = self.store.clients.remove(pos);
                    for d in &client.devices {
                        secrets::delete_password(&d.id);
                        self.status.remove(&d.id);
                    }
                    if self.selected_client.as_deref() == Some(id.as_str()) {
                        self.selected_client = self.store.clients.first().map(|c| c.id.clone());
                        self.selected_devices.clear();
                    }
                    self.save();
                }
            }
            Confirm::DeleteDevice { client_id, device_id } => {
                if let Some(client) = self.client_mut(&client_id) {
                    client.devices.retain(|d| d.id != device_id);
                    secrets::delete_password(&device_id);
                    self.status.remove(&device_id);
                    self.selected_devices.remove(&device_id);
                    self.save();
                }
            }
        }
    }

    fn clients_panel(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.add_space(6.0);
        ui.heading("Clients");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let resp = ui.add(
                TextEdit::singleline(&mut self.new_client_name)
                    .hint_text("New client name")
                    .desired_width(ui.available_width() - 34.0),
            );
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("➕").on_hover_text("Add client").clicked() || enter {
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
                    let resp = ui.selectable_label(selected, format!("{}   ({})", c.name, c.devices.len()));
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

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.heading(&client.name);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(!client.devices.is_empty(), egui::Button::new("Test all"))
                    .clicked()
                {
                    actions.push(Action::Test(client.devices.clone()));
                }
                let chosen: Vec<Device> = client
                    .devices
                    .iter()
                    .filter(|d| self.selected_devices.contains(&d.id))
                    .cloned()
                    .collect();
                if ui
                    .add_enabled(
                        !chosen.is_empty(),
                        egui::Button::new(format!("Test selected ({})", chosen.len())),
                    )
                    .clicked()
                {
                    actions.push(Action::Test(chosen));
                }
                if ui.button("➕ Add device").clicked() {
                    actions.push(Action::AddDevice(cid.clone()));
                }
            });
        });
        ui.separator();

        if client.devices.is_empty() {
            ui.weak("No devices for this client yet. Click \"Add device\".");
            return;
        }

        egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("devices")
                .striped(true)
                .num_columns(9)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    let ids: Vec<String> = client.devices.iter().map(|d| d.id.clone()).collect();
                    let mut all = ids.iter().all(|id| self.selected_devices.contains(id));
                    if ui.checkbox(&mut all, "").on_hover_text("Select all").changed() {
                        actions.push(Action::SetSelected(ids, all));
                    }
                    for h in ["Name", "Address", "Identity", "RouterOS", "Board", "Uptime", "Status", ""] {
                        ui.strong(h);
                    }
                    ui.end_row();

                    for d in &client.devices {
                        let mut checked = self.selected_devices.contains(&d.id);
                        if ui.checkbox(&mut checked, "").changed() {
                            actions.push(Action::SetSelected(vec![d.id.clone()], checked));
                        }
                        ui.label(&d.name);
                        ui.label(d.base_url());
                        match self.status.get(&d.id) {
                            Some(Status::Online(i)) => {
                                ui.label(&i.identity);
                                ui.label(&i.version);
                                ui.label(&i.board);
                                ui.label(&i.uptime);
                                ui.colored_label(GREEN, "● Online");
                            }
                            Some(Status::Checking) => {
                                for _ in 0..4 {
                                    ui.weak("…");
                                }
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label("Checking");
                                });
                            }
                            Some(Status::Failed(e)) => {
                                for _ in 0..4 {
                                    ui.weak("—");
                                }
                                let short: String = e.chars().take(45).collect();
                                let short = if short.len() < e.len() { format!("{short}…") } else { short };
                                ui.colored_label(ui.visuals().error_fg_color, format!("● {short}"))
                                    .on_hover_text(e);
                            }
                            None => {
                                for _ in 0..4 {
                                    ui.weak("—");
                                }
                                ui.weak("Not checked");
                            }
                        }
                        ui.horizontal(|ui| {
                            if ui.small_button("Test").clicked() {
                                actions.push(Action::Test(vec![d.clone()]));
                            }
                            if ui.small_button("Edit").clicked() {
                                actions.push(Action::EditDevice(cid.clone(), d.clone()));
                            }
                            if ui.small_button("Delete").clicked() {
                                actions.push(Action::Ask(Confirm::DeleteDevice {
                                    client_id: cid.clone(),
                                    device_id: d.id.clone(),
                                }));
                            }
                        });
                        ui.end_row();
                    }
                });
        });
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
                                ui.label("Protocol");
                                ui.horizontal(|ui| {
                                    ui.radio_value(&mut ed.device.https, true, "HTTPS (www-ssl)");
                                    ui.radio_value(&mut ed.device.https, false, "HTTP (www)");
                                });
                                ui.end_row();
                                ui.label("Port");
                                ui.add(
                                    TextEdit::singleline(&mut ed.port_text)
                                        .hint_text(if ed.device.https { "443" } else { "80" }),
                                );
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
                                RichText::new("⚠ HTTP sends the password unencrypted. Use it only on a trusted network.")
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
                    yes = ui.button("Delete").clicked();
                    no = ui.button("Cancel").clicked();
                });
            });
        if yes {
            if let Some(c) = self.confirm.take() {
                self.confirmed(c);
            }
        } else if no {
            self.confirm = None;
        }
    }
}

impl eframe::App for OverseerApp {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Info { device_id, result } => {
                    let status = match result {
                        Ok(info) => Status::Online(info),
                        Err(e) => Status::Failed(e),
                    };
                    self.status.insert(device_id, status);
                }
            }
        }

        let mut actions = Vec::new();

        egui::Panel::bottom("status_bar").show(root, |ui| {
            ui.horizontal(|ui| match &self.error {
                Some(e) => {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                    if ui.small_button("✕").clicked() {
                        actions.push(Action::DismissError);
                    }
                }
                None => {
                    ui.weak(format!("Data file: {}", Store::path().display()));
                }
            });
        });

        egui::Panel::left("clients")
            .resizable(true)
            .default_size(230.0)
            .show(root, |ui| self.clients_panel(ui, &mut actions));

        egui::CentralPanel::default().show(root, |ui| self.devices_panel(ui, &mut actions));

        for a in actions {
            self.apply(ctx, a);
        }

        self.device_editor_window(ctx);
        self.rename_window(ctx);
        self.confirm_window(ctx);
    }
}
