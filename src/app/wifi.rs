//! WiFi tab: one parent row per device with its interfaces below it, a passphrase
//! window per interface and a feedback box for the results.

use super::basic::{feedback_box, push_feed};
use super::{resizable_table, tinted_table, Action, ApplyState, Msg, OverseerApp, COUNTRIES};
use crate::model::Device;
use crate::routeros::{valid_passphrase, LteInfo, WifiEdit, WifiIface};
use crate::theme::{AMBER, GREEN};
use eframe::egui::{self, RichText, TextEdit};
use egui_extras::Column;
use std::collections::{HashMap, HashSet};

pub(super) enum WifiState {
    Loading,
    Loaded(Vec<WifiRow>),
    Failed(String),
}

/// One WiFi interface as read from the router, plus the values being edited in the table.
pub(super) struct WifiRow {
    pub(super) iface: WifiIface,
    ssid: String,
    country: String,
    enabled: bool,
    push: Option<ApplyState>,
}

impl WifiRow {
    pub(super) fn new(iface: WifiIface) -> Self {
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

/// The open "WiFi passphrase" window.
pub(super) struct PassDialog {
    device: Device,
    iface: WifiIface,
    /// Other interfaces of the device that take the passphrase from the same place.
    shared: Vec<String>,
    new: String,
    show: bool,
}

const FEED_H: f32 = 120.0;

impl OverseerApp {
    /// Adds a line to the WiFi feedback box (and the log).
    pub(super) fn wifi_feedback(&mut self, text: String, err: bool) {
        self.log.add(&if err { format!("ERROR {text}") } else { text.clone() });
        push_feed(&mut self.wifi_feed, text, err);
    }

    fn wifi_row(&mut self, device_id: &str, iface: &str) -> Option<&mut WifiRow> {
        match self.wifi.get_mut(device_id) {
            Some(WifiState::Loaded(rows)) => rows.iter_mut().find(|w| w.iface.name == iface),
            _ => None,
        }
    }

    pub(super) fn wifi_read_done(&mut self, d: Device, r: Result<(Vec<WifiIface>, Vec<LteInfo>), String>) {
        self.lte.remove(&d.id);
        let s = match r {
            Ok((list, lte)) => {
                let mut text = format!("{}: read {} WiFi interface(s)", d.name, list.len());
                if !lte.is_empty() {
                    text += &format!(", {} LTE", lte.len());
                }
                self.wifi_feedback(text, false);
                for l in lte.iter().filter_map(|l| l.error.as_ref().map(|e| (&l.name, e))) {
                    self.wifi_feedback(format!("{}: {} monitor failed: {}", d.name, l.0, l.1), true);
                }
                if !lte.is_empty() {
                    self.lte.insert(d.id.clone(), lte);
                }
                WifiState::Loaded(list.into_iter().map(WifiRow::new).collect())
            }
            Err(e) => {
                self.wifi_feedback(format!("{}: WiFi read failed: {e}", d.name), true);
                WifiState::Failed(e)
            }
        };
        self.wifi.insert(d.id, s);
    }

    pub(super) fn push_wifi(&mut self, ctx: &egui::Context, d: Device, iface: WifiIface, edit: WifiEdit) {
        if let Some(row) = self.wifi_row(&d.id, &iface.name) {
            row.push = Some(ApplyState::Applying);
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

    pub(super) fn wifi_pushed(&mut self, d: Device, name: String, edit: WifiEdit, r: Result<String, String>) {
        match &r {
            Ok(t) => self.wifi_feedback(format!("{}: {name}: {t}", d.name), false),
            Err(e) => self.wifi_feedback(format!("{}: {name}: change failed: {e}", d.name), true),
        }
        if let Some(row) = self.wifi_row(&d.id, &name) {
            row.push = Some(match r {
                Ok(t) => {
                    row.pushed(&edit);
                    ApplyState::Done(t)
                }
                Err(e) => ApplyState::Failed(e),
            });
        }
    }

    pub(super) fn open_pass(&mut self, device: Device, iface: WifiIface) {
        let shared = match self.wifi.get(&device.id) {
            Some(WifiState::Loaded(rows)) => rows
                .iter()
                .filter(|w| w.iface.name != iface.name && w.iface.security.same_target(&iface.security))
                .map(|w| w.iface.name.clone())
                .collect(),
            _ => Vec::new(),
        };
        self.wifi_pass = Some(PassDialog { device, iface, shared, new: String::new(), show: false });
    }

    fn push_pass(&mut self, ctx: &egui::Context, d: Device, iface: WifiIface, pass: String) {
        if let Some(row) = self.wifi_row(&d.id, &iface.name) {
            row.push = Some(ApplyState::Applying);
        }
        let name = iface.name.clone();
        let sent = pass.clone();
        self.run(
            ctx,
            d,
            move |ros| ros.set_wifi_passphrase(&iface, &pass),
            move |d, r| Msg::WifiPass(d, name, sent, r),
        );
    }

    /// The new passphrase is not logged.
    pub(super) fn pass_pushed(&mut self, d: Device, name: String, pass: String, r: Result<String, String>) {
        match &r {
            Ok(t) => self.wifi_feedback(format!("{}: {name}: {t}", d.name), false),
            Err(e) => self.wifi_feedback(format!("{}: {name}: passphrase change failed: {e}", d.name), true),
        }
        let Some(WifiState::Loaded(rows)) = self.wifi.get_mut(&d.id) else { return };
        let Some(target) = rows.iter().find(|w| w.iface.name == name).map(|w| w.iface.security.clone()) else {
            return;
        };
        for w in rows.iter_mut() {
            let this = w.iface.name == name;
            if r.is_ok() && (this || w.iface.security.same_target(&target)) {
                w.iface.security.passphrase = Some(pass.clone());
            }
            if this {
                w.push = Some(match &r {
                    Ok(t) => ApplyState::Done(t.clone()),
                    Err(e) => ApplyState::Failed(e.clone()),
                });
            }
        }
    }

    /// The table, then the feedback box below it.
    pub(super) fn wifi_tab(&mut self, ui: &mut egui::Ui, devices: &[Device], actions: &mut Vec<Action>) {
        let table_h = (ui.available_height() - FEED_H - ui.spacing().interact_size.y - 30.0).max(120.0);
        let (selected, wifi) = (&self.selected_devices, &mut self.wifi);
        ui.allocate_ui(egui::vec2(ui.available_width(), table_h), |ui| {
            let lte = &self.lte;
            tinted_table(ui, "wifi_scroll", |ui| {
                wifi_table(ui, devices, selected, wifi, actions);
                if devices.iter().any(|d| lte.contains_key(&d.id)) {
                    ui.add_space(12.0);
                    ui.label(RichText::new("LTE").strong());
                    ui.add_space(4.0);
                    lte_table(ui, devices, lte);
                }
            });
        });

        let busy = devices
            .iter()
            .filter(|d| match self.wifi.get(&d.id) {
                Some(WifiState::Loading) => true,
                Some(WifiState::Loaded(rows)) => rows.iter().any(|w| matches!(w.push, Some(ApplyState::Applying))),
                _ => false,
            })
            .count();
        ui.add_space(6.0);
        let busy = (busy > 0).then(|| format!("{busy} device(s) working…"));
        feedback_box(ui, "wifi_feed", &mut self.wifi_feed, busy, FEED_H, "Results of reads and pushes appear here.");
    }

    pub(super) fn pass_window(&mut self, ctx: &egui::Context) {
        let Some(dlg) = self.wifi_pass.as_mut() else { return };
        let mut open = true;
        let (mut push, mut cancel) = (false, false);
        egui::Window::new("WiFi passphrase")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                let sec = &dlg.iface.security;
                egui::Grid::new("wifi_pass_grid").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                    ui.label("Device");
                    ui.label(RichText::new(&dlg.device.name).strong());
                    ui.end_row();
                    ui.label("Interface");
                    ui.label(format!("{}  (SSID {})", dlg.iface.name, dlg.iface.ssid));
                    ui.end_row();
                    ui.label("Authentication");
                    ui.label(if sec.auth.is_empty() { "—" } else { sec.auth.as_str() });
                    ui.end_row();
                    ui.label("Set in");
                    ui.label(&sec.source);
                    ui.end_row();
                    ui.label("Current passphrase");
                    match &sec.passphrase {
                        Some(p) if dlg.show => {
                            ui.add(egui::Label::new(RichText::new(p).monospace()).selectable(true));
                        }
                        Some(p) => {
                            ui.monospace("•".repeat(p.chars().count()));
                        }
                        None => {
                            ui.weak("Not available (not set, or hidden from this user)");
                        }
                    }
                    ui.end_row();
                    ui.label("New passphrase");
                    ui.add(TextEdit::singleline(&mut dlg.new).password(!dlg.show).desired_width(280.0));
                    ui.end_row();
                });
                ui.checkbox(&mut dlg.show, "Show passphrases");
                if !dlg.shared.is_empty() {
                    ui.colored_label(AMBER, format!("This also changes: {}", dlg.shared.join(", ")));
                }
                let valid = valid_passphrase(&dlg.new);
                if !dlg.new.is_empty() && !valid {
                    ui.colored_label(ui.visuals().error_fg_color, "8–63 characters, or 64 hex digits");
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    push = ui
                        .add_enabled(valid, egui::Button::new("Push"))
                        .on_hover_text("Set the new passphrase on the router")
                        .clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if push {
            let d = self.wifi_pass.take().expect("dialog is open");
            self.push_pass(ctx, d.device, d.iface, d.new);
        } else if cancel || !open {
            self.wifi_pass = None;
        }
    }
}

/// Status after a row's Push: spinner, amber dot when edited, green tick when the
/// router took it, red dot when it did not (details in the feedback box and on hover).
fn push_status(ui: &mut egui::Ui, push: &Option<ApplyState>, changed: bool) {
    match push {
        Some(ApplyState::Applying) => {
            ui.spinner();
        }
        _ if changed => {
            ui.colored_label(AMBER, "●").on_hover_text("Changed, not pushed yet");
        }
        Some(ApplyState::Done(t)) => {
            ui.colored_label(GREEN, "✔").on_hover_text(t);
        }
        Some(ApplyState::Failed(e)) => {
            ui.colored_label(ui.visuals().error_fg_color, "●").on_hover_text(e);
        }
        None => {}
    }
}

/// One parent row per device, its interfaces below. SSID, country and enabled state are
/// edited in place; a row's Push sends only what was changed on that row.
fn wifi_table(
    ui: &mut egui::Ui,
    devices: &[Device],
    selected: &HashSet<String>,
    wifi: &mut HashMap<String, WifiState>,
    actions: &mut Vec<Action>,
) {
    const ROW_H: f32 = 30.0;
    let mut table = resizable_table(ui, "wifi_table2").column(Column::exact(26.0));
    for w in [160.0, 100.0, 110.0, 90.0, 170.0, 160.0, 150.0, 170.0, 130.0] {
        table = table.column(Column::initial(w).at_least(50.0).clip(true));
    }
    table
        .column(Column::remainder().at_least(90.0))
        .header(ROW_H, |mut r| {
            r.col(|ui| {
                let ids: Vec<String> = devices.iter().map(|d| d.id.clone()).collect();
                let mut all = ids.iter().all(|id| selected.contains(id));
                if ui.checkbox(&mut all, "").on_hover_text("Select all").changed() {
                    actions.push(Action::SetSelected(ids, all));
                }
            });
            for h in [
                "Device / Interface", "Band", "Channel width", "Mode", "SSID", "Country", "Authentication",
                "Passphrase", "State", "",
            ] {
                r.col(|ui| {
                    ui.strong(h);
                });
            }
        })
        .body(|mut body| {
            for d in devices {
                let state = wifi.get_mut(&d.id);
                // Parent row: tick box, device name and read state.
                body.row(ROW_H, |mut row| {
                    row.col(|ui| {
                        let mut checked = selected.contains(&d.id);
                        if ui.checkbox(&mut checked, "").changed() {
                            actions.push(Action::SetSelected(vec![d.id.clone()], checked));
                        }
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(&d.name).family(egui::FontFamily::Name("semibold".into())));
                    });
                    row.col(|ui| match &state {
                        None => {
                            ui.weak("Not read yet");
                        }
                        Some(WifiState::Loading) => {
                            ui.spinner();
                        }
                        Some(WifiState::Failed(e)) => {
                            ui.colored_label(ui.visuals().error_fg_color, "● Read failed").on_hover_text(e.as_str());
                        }
                        Some(WifiState::Loaded(rows)) if rows.is_empty() => {
                            ui.weak("No WiFi interfaces");
                        }
                        Some(WifiState::Loaded(_)) => {}
                    });
                    for _ in 0..8 {
                        row.col(|_| {});
                    }
                });
                let Some(WifiState::Loaded(rows)) = state else { continue };
                for w in rows.iter_mut() {
                    body.row(ROW_H, |mut row| {
                        row.col(|_| {});
                        let virt = w.iface.is_virtual();
                        row.col(|ui| {
                            ui.add_space(16.0);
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
                            let sec = &w.iface.security;
                            let text = if sec.auth.is_empty() { "—" } else { sec.auth.as_str() };
                            ui.label(text).on_hover_text(format!("Set in {}", sec.source));
                        });
                        row.col(|ui| {
                            if ui.small_button("Passphrase").on_hover_text("Show or change the passphrase").clicked() {
                                actions.push(Action::OpenPass(d.clone(), w.iface.clone()));
                            }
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
                            let valid = (1..=32).contains(&w.ssid.len());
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
                            push_status(ui, &w.push, changed);
                        });
                    });
                }
            }
        });
}

/// LTE interfaces of the listed devices: read-only values from `monitor once`.
fn lte_table(ui: &mut egui::Ui, devices: &[Device], lte: &HashMap<String, Vec<LteInfo>>) {
    const ROW_H: f32 = 26.0;
    let mut table = resizable_table(ui, "lte_table");
    for w in [160.0, 100.0, 200.0, 130.0, 100.0, 100.0, 60.0] {
        table = table.column(Column::initial(w).at_least(40.0).clip(true));
    }
    table
        .column(Column::remainder().at_least(90.0))
        .header(ROW_H, |mut r| {
            for h in ["Device", "Interface", "Primary band", "Session uptime", "RSSI", "RSRQ", "RI", "State"] {
                r.col(|ui| {
                    ui.strong(h);
                });
            }
        })
        .body(|mut body| {
            for d in devices {
                let Some(list) = lte.get(&d.id) else { continue };
                for (i, l) in list.iter().enumerate() {
                    body.row(ROW_H, |mut row| {
                        row.col(|ui| {
                            if i == 0 {
                                ui.label(RichText::new(&d.name).family(egui::FontFamily::Name("semibold".into())));
                            }
                        });
                        row.col(|ui| {
                            ui.label(&l.name);
                        });
                        row.col(|ui| {
                            // "B3@20Mhz earfcn: 1300 phy-cellid: 251": the band part, the rest on hover.
                            let short = l.primary_band.split(" earfcn").next().unwrap_or("");
                            let r = ui.label(if short.is_empty() { "—" } else { short });
                            if !l.primary_band.is_empty() {
                                r.on_hover_text(&l.primary_band);
                            }
                        });
                        for v in [&l.session_uptime, &l.rssi, &l.rsrq, &l.ri] {
                            row.col(|ui| {
                                ui.label(if v.is_empty() { "—" } else { v.as_str() });
                            });
                        }
                        row.col(|ui| {
                            if let Some(e) = &l.error {
                                ui.colored_label(ui.visuals().error_fg_color, "●").on_hover_text(e.as_str());
                            } else if l.disabled {
                                ui.weak("disabled");
                            } else if l.running {
                                ui.colored_label(GREEN, "● running");
                            } else {
                                ui.colored_label(AMBER, "● not running");
                            }
                        });
                    });
                }
            }
        });
}
