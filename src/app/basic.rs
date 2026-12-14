//! Basic tab: one page of common router settings, each with its own Push button,
//! plus Push all and a feedback box.

use super::{Action, Confirm, Msg, OverseerApp};
use crate::model::Device;
use crate::routeros::{RouterOs, SI_SCRIPT, SI_SCRIPT_NAME};
use crate::secrets;
use crate::theme::GREEN;
use eframe::egui::{self, RichText, TextEdit};
use std::collections::VecDeque;

const LOG_LINES: &[u32] = &[1000, 2000, 3000, 5000, 10000];
const FEEDBACK_KEEP: usize = 300;

/// One configuration step pushed to a router.
#[derive(Clone)]
pub(super) enum BasicJob {
    Ntp(Vec<String>),
    ResetDrift,
    Cloud(bool, String),
    CloudRead,
    Services(Vec<String>),
    Logging(u32),
    Script,
    User(String, String),
    Romon,
}

impl BasicJob {
    fn label(&self) -> &'static str {
        match self {
            BasicJob::Ntp(_) => "NTP",
            BasicJob::ResetDrift => "NTP drift",
            BasicJob::Cloud(..) | BasicJob::CloudRead => "Cloud",
            BasicJob::Services(_) => "IP services",
            BasicJob::Logging(_) => "Logging",
            BasicJob::Script => "Script",
            BasicJob::User(..) => "User",
            BasicJob::Romon => "RoMON",
        }
    }

    fn run(&self, ros: &RouterOs, d: &Device) -> Result<String, String> {
        match self {
            BasicJob::Ntp(s) => ros.set_ntp(s),
            BasicJob::ResetDrift => ros.reset_ntp_drift(),
            BasicJob::Cloud(on, iv) => ros.set_cloud(*on, iv),
            BasicJob::CloudRead => ros.cloud_dns_name().map(|n| {
                if n.is_empty() { "Cloud DNS name: none (DDNS off?)".into() } else { format!("Cloud DNS name: {n}") }
            }),
            BasicJob::Services(names) => ros.disable_services(names, in_use_service(d)),
            BasicJob::Logging(n) => ros.set_logging(*n),
            BasicJob::Script => ros.set_si_script(),
            BasicJob::User(u, p) => {
                if u == &d.username {
                    return Err(format!("skipped: {u} is the user MT Overseer logs in with"));
                }
                ros.set_user(u, p)
            }
            BasicJob::Romon => ros.enable_romon(),
        }
    }
}

/// The IP service this app talks to the device over; never disabled.
fn in_use_service(d: &Device) -> &'static str {
    match (d.api, d.https) {
        (true, true) => "api-ssl",
        (true, false) => "api",
        (false, true) => "www-ssl",
        (false, false) => "www",
    }
}

pub(super) struct FeedLine {
    time: String,
    text: String,
    err: bool,
}

/// Adds a timestamped line to a feedback box, keeping the last `FEEDBACK_KEEP`.
pub(super) fn push_feed(feed: &mut VecDeque<FeedLine>, text: String, err: bool) {
    feed.push_back(FeedLine { time: chrono::Local::now().format("%H:%M:%S").to_string(), text, err });
    while feed.len() > FEEDBACK_KEEP {
        feed.pop_front();
    }
}

/// "Feedback" heading (with a spinner while `busy`) and a scrolling box of lines, errors red.
pub(super) fn feedback_box(
    ui: &mut egui::Ui,
    id: &str,
    feed: &mut VecDeque<FeedLine>,
    busy: Option<String>,
    height: f32,
    empty: &str,
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Feedback").strong());
        if let Some(b) = busy {
            ui.spinner();
            ui.weak(b);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Clear").clicked() {
                feed.clear();
            }
        });
    });
    let err_color = ui.visuals().error_fg_color;
    egui::Frame::new()
        .fill(super::table_tint(ui))
        .inner_margin(6.0)
        .corner_radius(4.0)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(id)
                .max_height(height)
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    if feed.is_empty() {
                        ui.weak(empty);
                    }
                    for l in feed.iter() {
                        let t = RichText::new(format!("{}  {}", l.time, l.text));
                        ui.label(if l.err { t.color(err_color) } else { t });
                    }
                });
        });
}

impl OverseerApp {
    pub(super) fn feedback(&mut self, text: String, err: bool) {
        self.log.add(&if err { format!("ERROR {text}") } else { text.clone() });
        push_feed(&mut self.basic_feed, text, err);
    }

    /// One thread per device; jobs run in order over one connection.
    pub(super) fn run_basic(&mut self, ctx: &egui::Context, devices: Vec<Device>, jobs: Vec<BasicJob>) {
        if let Some(BasicJob::User(_, p)) = jobs.iter().find(|j| matches!(j, BasicJob::User(..))) {
            if let Err(e) = secrets::set_password(secrets::BASIC_USER_KEY, p) {
                self.feedback(format!("Could not save the preset user password: {e}"), true);
            }
        }
        self.save();
        for d in devices {
            self.basic_running += 1;
            let (tx, ctx, jobs) = (self.tx.clone(), ctx.clone(), jobs.clone());
            std::thread::spawn(move || {
                let send = |m: Msg| {
                    let _ = tx.send(m);
                    ctx.request_repaint();
                };
                match secrets::get_password(&d.id).and_then(|pw| RouterOs::new(&d, pw.unwrap_or_default())) {
                    Err(e) => send(Msg::Basic(d.clone(), "Connect", Err(e))),
                    Ok(ros) => {
                        for j in &jobs {
                            let r = j.run(&ros, &d);
                            if r.is_ok() && matches!(j, BasicJob::Cloud(..) | BasicJob::CloudRead) {
                                if let Ok(n) = ros.cloud_dns_name() {
                                    send(Msg::CloudDns(d.id.clone(), n));
                                }
                            }
                            send(Msg::Basic(d.clone(), j.label(), r));
                        }
                    }
                }
                send(Msg::BasicDone);
            });
        }
    }

    fn job_ntp(&self) -> Result<BasicJob, String> {
        let b = &self.store.basic;
        let s: Vec<String> =
            [&b.ntp1, &b.ntp2].iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        if s.is_empty() {
            return Err("NTP: enter at least one server".into());
        }
        Ok(BasicJob::Ntp(s))
    }

    fn job_cloud(&self) -> Result<BasicJob, String> {
        let b = &self.store.basic;
        let iv = b.cloud_interval.trim();
        if b.cloud_enable && iv.is_empty() {
            return Err("Cloud: enter a DDNS update interval, e.g. 5m".into());
        }
        Ok(BasicJob::Cloud(b.cloud_enable, iv.to_string()))
    }

    fn job_services(&self) -> Result<BasicJob, String> {
        let off: Vec<String> = self.store.basic.services.iter().filter(|(_, t)| *t).map(|(n, _)| n.clone()).collect();
        if off.is_empty() {
            return Err("IP services: nothing ticked".into());
        }
        Ok(BasicJob::Services(off))
    }

    fn job_user(&self) -> Result<BasicJob, String> {
        let u = self.store.basic.user_name.trim();
        if u.is_empty() || self.basic_pass.is_empty() {
            return Err("User: enter a user name and password".into());
        }
        Ok(BasicJob::User(u.to_string(), self.basic_pass.clone()))
    }

    /// Every section, IP services last (it may drop other connections).
    pub(super) fn all_jobs(&mut self) -> Vec<BasicJob> {
        let mut jobs = Vec::new();
        for j in [
            self.job_ntp(),
            self.job_cloud(),
            Ok(BasicJob::Logging(self.store.basic.log_lines)),
            Ok(BasicJob::Script),
            self.job_user(),
            Ok(BasicJob::Romon),
            self.job_services(),
        ] {
            match j {
                Ok(j) => jobs.push(j),
                Err(e) => self.feedback(format!("{e} (skipped)"), true),
            }
        }
        jobs
    }

    pub(super) fn basic_tab(&mut self, ui: &mut egui::Ui, all: &[Device], chosen: Vec<Device>, actions: &mut Vec<Action>) {
        let n = chosen.len();
        let can = n > 0;
        let mut clicked: Option<&'static str> = None;
        let mut extra: Option<BasicJob> = None;

        // Target devices.
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Push to:").strong());
            for d in all {
                let mut on = chosen.iter().any(|c| c.id == d.id);
                if ui.checkbox(&mut on, &d.name).changed() {
                    actions.push(Action::SetSelected(vec![d.id.clone()], on));
                }
            }
            if n == 0 {
                ui.weak("(tick the devices to change)");
            }
        });
        ui.separator();

        let feed_h = 120.0;
        let bottom = feed_h + ui.spacing().interact_size.y + 24.0;
        let scroll_h = (ui.available_height() - bottom).max(120.0);
        egui::ScrollArea::vertical()
            .id_salt("basic_scroll")
            .max_height(scroll_h)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let b = &mut self.store.basic;

                section(ui, "NTP client", "System › NTP Client", can, &mut clicked, &mut extra, |ui, push| {
                    ui.horizontal(|ui| {
                        ui.label("Server 1");
                        ui.add(TextEdit::singleline(&mut b.ntp1).desired_width(180.0));
                        ui.label("Server 2");
                        ui.add(TextEdit::singleline(&mut b.ntp2).desired_width(180.0));
                        if ui
                            .add_enabled(can, egui::Button::new("Reset drift"))
                            .on_hover_text("Reset the frequency drift and resynchronise time (RouterOS 7)")
                            .clicked()
                        {
                            *push = Some(BasicJob::ResetDrift);
                        }
                    });
                });

                section(ui, "Cloud", "IP › Cloud", can, &mut clicked, &mut extra, |ui, push| {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut b.cloud_enable, "DDNS enabled");
                        ui.label("Update interval");
                        ui.add_enabled(b.cloud_enable, TextEdit::singleline(&mut b.cloud_interval).desired_width(70.0));
                        if ui.add_enabled(can, egui::Button::new("Read DNS names")).clicked() {
                            *push = Some(BasicJob::CloudRead);
                        }
                    });
                    for d in all {
                        if let Some(name) = self.cloud_dns.get(&d.id) {
                            ui.horizontal(|ui| {
                                ui.label(format!("{}:", d.name));
                                let shown = if name.is_empty() { "—" } else { name.as_str() };
                                ui.label(RichText::new(shown).monospace().color(GREEN));
                            });
                        }
                    }
                });

                section(ui, "IP services", "IP › Services: ticked = disable", can, &mut clicked, &mut extra, |ui, _| {
                    ui.horizontal_wrapped(|ui| {
                        for (name, off) in &mut b.services {
                            ui.checkbox(off, name.as_str());
                        }
                    });
                    ui.weak("The service MT Overseer connects over is never disabled.");
                });

                section(ui, "Logging", "System › Logging: memory action + rules", can, &mut clicked, &mut extra, |ui, _| {
                    ui.horizontal(|ui| {
                        ui.label("Memory lines");
                        egui::ComboBox::from_id_salt("log_lines")
                            .selected_text(b.log_lines.to_string())
                            .show_ui(ui, |ui| {
                                for &l in LOG_LINES {
                                    ui.selectable_value(&mut b.log_lines, l, l.to_string());
                                }
                            });
                        ui.weak("Rules enabled: critical, info, error, warning");
                    });
                });

                section(ui, "SI address list script", "System › Scripts + Scheduler", can, &mut clicked, &mut extra, |ui, _| {
                    ui.label(format!("Script \"{SI_SCRIPT_NAME}\", run by the scheduler every 7 days at 03:00."));
                    ui.collapsing("Show script", |ui| {
                        ui.label(RichText::new(SI_SCRIPT).monospace().small());
                    });
                });

                section(ui, "User", "System › Users: group full", can, &mut clicked, &mut extra, |ui, _| {
                    ui.horizontal(|ui| {
                        ui.label("Name");
                        ui.add(TextEdit::singleline(&mut b.user_name).desired_width(140.0));
                        ui.label("Password");
                        ui.add(TextEdit::singleline(&mut self.basic_pass).password(!self.basic_show_pass).desired_width(160.0));
                        ui.checkbox(&mut self.basic_show_pass, "Show");
                    });
                    ui.weak("Password is stored in Windows Credential Manager.");
                });

                section(ui, "RoMON", "Tools › RoMON: enabled", can, &mut clicked, &mut extra, |_, _| {});
            });

        // Feedback.
        ui.add_space(6.0);
        let busy = (self.basic_running > 0).then(|| format!("{} device(s) working…", self.basic_running));
        feedback_box(ui, "basic_feed", &mut self.basic_feed, busy, feed_h, "Results of each push appear here.");
        ui.add_space(4.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add_enabled(can, egui::Button::new(RichText::new(format!("Push all ({n})")).strong()))
                .on_hover_text("Push every section above to the ticked devices")
                .on_disabled_hover_text("Tick the devices to change first")
                .clicked()
            {
                actions.push(Action::Ask(Confirm::PushAll(chosen.clone())));
            }
        });

        let job = match clicked {
            Some("NTP client") => self.job_ntp(),
            Some("Cloud") => self.job_cloud(),
            Some("IP services") => self.job_services(),
            Some("Logging") => Ok(BasicJob::Logging(self.store.basic.log_lines)),
            Some("SI address list script") => Ok(BasicJob::Script),
            Some("User") => self.job_user(),
            Some(_) => Ok(BasicJob::Romon),
            None => match extra {
                Some(j) => Ok(j),
                None => return,
            },
        };
        match job {
            Ok(j) => actions.push(Action::Basic(chosen, vec![j])),
            Err(e) => self.feedback(e, true),
        }
    }
}

/// A framed section with a title, a hint and its own Push button on the right.
fn section(
    ui: &mut egui::Ui,
    title: &'static str,
    hint: &str,
    can: bool,
    clicked: &mut Option<&'static str>,
    extra: &mut Option<BasicJob>,
    body: impl FnOnce(&mut egui::Ui, &mut Option<BasicJob>),
) {
    egui::Frame::group(ui.style()).inner_margin(8.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).strong().size(15.0));
            ui.weak(hint);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(can, egui::Button::new("Push"))
                    .on_disabled_hover_text("Tick the devices to change first")
                    .clicked()
                {
                    *clicked = Some(title);
                }
            });
        });
        body(ui, extra);
    });
    ui.add_space(6.0);
}
