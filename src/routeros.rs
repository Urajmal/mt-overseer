//! Minimal client for the RouterOS v7 REST API (`/rest/...`).
//! Docs: https://help.mikrotik.com/docs/spaces/ROS/pages/47579162/REST+API

use crate::api::{self, ApiConn, ApiErr};
use crate::model::Device;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::cell::{Cell, RefCell};
use std::time::Duration;

// ---------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct ApiError {
    /// HTTP status, or `None` when the router could not be reached at all.
    status: Option<u16>,
    msg: String,
}

impl From<ApiError> for String {
    fn from(e: ApiError) -> String {
        e.msg
    }
}

enum Transport {
    /// REST API over HTTP(S), RouterOS v7.
    Rest {
        http: reqwest::blocking::Client,
        base: String,
        user: String,
    },
    /// Binary API (8728/8729), RouterOS v6 and v7. One connection, used from one thread.
    Api(RefCell<ApiConn>),
}

pub struct RouterOs {
    t: Transport,
    pass: String,
    /// Long-running command in progress (e.g. signing a certificate): allow more time.
    slow: Cell<bool>,
}

const SLOW_TIMEOUT: Duration = Duration::from_secs(180);

impl RouterOs {
    pub fn new(device: &Device, password: String) -> Result<Self, String> {
        let t = if device.api {
            let port = device.port.unwrap_or_else(|| device.default_port());
            let conn = ApiConn::connect(&device.host, port, device.https, &device.username, &password)
                .map_err(|e| e.to_string())?;
            Transport::Api(RefCell::new(conn))
        } else {
            let http = reqwest::blocking::Client::builder()
                // RouterOS devices almost always use self-signed certificates.
                .danger_accept_invalid_certs(true)
                .danger_accept_invalid_hostnames(true)
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(20))
                .build()
                .map_err(|e| e.to_string())?;
            Transport::Rest {
                http,
                base: device.base_url(),
                user: device.username.clone(),
            }
        };
        Ok(Self {
            t,
            pass: password,
            slow: Cell::new(false),
        })
    }

    /// Same REST-style call for both transports: GET path = list, PATCH path/*id = set,
    /// POST path/command = run a command.
    fn call(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Value, ApiError> {
        match &self.t {
            Transport::Rest { http, base, user } => self.rest_call(http, base, user, method, path, body),
            Transport::Api(conn) => self.api_call(&mut conn.borrow_mut(), method, path, body),
        }
    }

    fn api_call(&self, conn: &mut ApiConn, method: Method, path: &str, body: Option<&Value>) -> Result<Value, ApiError> {
        conn.set_timeout(if self.slow.get() { SLOW_TIMEOUT } else { api::TIMEOUT });
        let mut attrs: Vec<(String, String)> = body
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .map(|(k, v)| {
                        let v = match v {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        (k.clone(), v)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let command = if method == Method::GET {
            format!("{path}/print")
        } else if method == Method::PATCH {
            let (menu, id) = path.rsplit_once('/').unwrap_or((path, ""));
            attrs.insert(0, (".id".into(), id.into()));
            format!("{menu}/set")
        } else {
            path.to_string()
        };
        let to_obj = |a: api::Attrs| Value::Object(a.into_iter().map(|(k, v)| (k, Value::String(v))).collect());
        match conn.run(&command, &attrs) {
            Ok(r) if method == Method::GET => Ok(Value::Array(r.items.into_iter().map(to_obj).collect())),
            // Commands such as `monitor once` answer in `!re` sentences.
            Ok(r) if r.done.is_empty() && !r.items.is_empty() => {
                Ok(Value::Array(r.items.into_iter().map(to_obj).collect()))
            }
            Ok(r) => Ok(to_obj(r.done)),
            Err(ApiErr::Trap(m)) => Err(ApiError {
                status: Some(400),
                msg: format!("Router: {m}"),
            }),
            Err(ApiErr::Io(m)) => Err(ApiError { status: None, msg: m }),
        }
    }

    fn rest_call(
        &self,
        http: &reqwest::blocking::Client,
        base: &str,
        user: &str,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ApiError> {
        let url = format!("{base}/rest{path}");
        let mut req = http.request(method, &url).basic_auth(user, Some(&self.pass));
        if self.slow.get() {
            req = req.timeout(SLOW_TIMEOUT);
        }
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = req.send().map_err(|e| ApiError {
            status: None,
            msg: describe(e),
        })?;
        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        let body: Value = if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        };
        if status.is_success() {
            return Ok(body);
        }
        let code = status.as_u16();
        let msg = if code == 401 {
            "Wrong username or password (HTTP 401)".to_string()
        } else {
            // RouterOS replies {"error":400,"message":"Bad Request","detail":"..."}.
            let detail = body
                .get("detail")
                .or_else(|| body.get("message"))
                .and_then(Value::as_str)
                .unwrap_or_else(|| status.canonical_reason().unwrap_or("error"));
            format!("HTTP {code}: {detail}")
        };
        Err(ApiError { status: Some(code), msg })
    }

    fn get(&self, path: &str) -> Result<Value, String> {
        Ok(self.call(Method::GET, path, None)?)
    }

    fn patch(&self, path: &str, body: Value) -> Result<(), String> {
        self.call(Method::PATCH, path, Some(&body))?;
        Ok(())
    }

    fn post(&self, path: &str, body: Value) -> Result<Value, String> {
        Ok(self.call(Method::POST, path, Some(&body))?)
    }

    /// A list endpoint that only exists when a package is installed:
    /// `Ok(None)` means "this menu does not exist on the router".
    fn list_optional(&self, path: &str) -> Result<Option<Vec<Value>>, String> {
        match self.call(Method::GET, path, None) {
            Ok(Value::Array(items)) => Ok(Some(items)),
            Ok(_) => Ok(Some(Vec::new())),
            Err(e) if matches!(e.status, Some(400 | 404 | 500)) => Ok(None),
            Err(e) => Err(e.msg),
        }
    }
}

// ---------------------------------------------------------------------------
// System info
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub identity: String,
    pub version: String,
    pub board: String,
    pub uptime: String,
}

impl RouterOs {
    pub fn info(&self) -> Result<DeviceInfo, String> {
        let identity = one(self.get("/system/identity")?);
        let resource = one(self.get("/system/resource")?);
        Ok(DeviceInfo {
            identity: or_q(st(&identity, "name")),
            version: or_q(st(&resource, "version")),
            board: or_q(st(&resource, "board-name")),
            uptime: or_q(st(&resource, "uptime")),
        })
    }
}

// ---------------------------------------------------------------------------
// Enable HTTPS (www-ssl) or API-SSL with a self-signed certificate
// ---------------------------------------------------------------------------

const CERT_NAME: &str = "mt-overseer-https";

fn is_signed(cert: &Value) -> bool {
    !st(cert, "fingerprint").is_empty() || st(cert, "private-key") == "true"
}

fn is_open(address: &str) -> bool {
    address.is_empty() || address == "0.0.0.0/0"
}

/// Newer RouterOS 7 renamed the service's `address` setting to `available-from`.
fn addr_key(service: &Value) -> &'static str {
    if service.get("available-from").is_some() {
        "available-from"
    } else {
        "address"
    }
}

fn service_addr(service: &Value) -> String {
    st(service, addr_key(service))
}

const CA_NAME: &str = "mt-overseer-ca";

impl RouterOs {
    fn find_cert(&self, name: &str) -> Result<Option<Value>, String> {
        let certs = self.get("/certificate")?;
        Ok(certs
            .as_array()
            .and_then(|a| a.iter().find(|c| st(c, "name") == name).cloned()))
    }

    /// Adds certificate `name` if missing and signs it (with `ca`, or self-signed when `None`).
    /// Does nothing when it is already signed.
    fn ensure_cert(&self, name: &str, common_name: &str, key_usage: &str, ca: Option<&str>) -> Result<(), String> {
        let cert = self.find_cert(name)?;
        if cert.as_ref().is_some_and(is_signed) {
            return Ok(());
        }
        if cert.is_none() {
            self.post(
                "/certificate/add",
                json!({ "name": name, "common-name": common_name,
                        "days-valid": "3650", "key-usage": key_usage }),
            )?;
        }
        let sign = |arg: &str| {
            let mut body = Map::new();
            body.insert(arg.into(), json!(name));
            if let Some(ca) = ca {
                body.insert("ca".into(), json!(ca));
            }
            self.post("/certificate/sign", Value::Object(body))
        };
        self.slow.set(true);
        // The argument is called `number` on some versions and `numbers` on others.
        let result = sign("number").or_else(|e| if e.contains("imed out") { Err(e) } else { sign("numbers") });
        self.slow.set(false);
        if let Err(e) = result {
            return Err(if e.contains("imed out") {
                "The router is still signing the certificate (slow device). Wait a minute, then click the button again.".into()
            } else {
                format!("Signing certificate '{name}' failed: {e}")
            });
        }
        for _ in 0..15 {
            if self.find_cert(name)?.as_ref().is_some_and(is_signed) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        Err(format!("Certificate '{name}' is not signed yet. Wait a minute, then click the button again."))
    }

    /// Creates a local CA and a server certificate signed by it (once), then enables `www-ssl`
    /// (REST devices) or `api-ssl` (API devices) with it. Access is limited to the same
    /// addresses as the plain service or Winbox. Returns a note and the secure port.
    fn enable_secure_service(&self, api_device: bool, common_name: &str) -> Result<(String, u16), String> {
        let (target, plain) = if api_device { ("api-ssl", "api") } else { ("www-ssl", "www") };

        // RouterOS only signs a tls-server certificate with a CA, so create our own CA first.
        self.ensure_cert(CA_NAME, CA_NAME, "key-cert-sign,crl-sign", None)?;
        self.ensure_cert(
            CERT_NAME,
            common_name,
            "digital-signature,key-encipherment,tls-server",
            Some(CA_NAME),
        )?;

        let services = self.get("/ip/service")?;
        let services = services.as_array().cloned().unwrap_or_default();
        let find = |name: &str| services.iter().find(|s| st(s, "name") == name);
        let svc = find(target).ok_or_else(|| format!("Service {target} not found"))?;

        let mut body = Map::new();
        body.insert("certificate".into(), json!(CERT_NAME));
        body.insert("disabled".into(), json!("false"));
        let key = addr_key(svc);
        let current = service_addr(svc);
        let note = if !is_open(&current) {
            format!("{target} enabled; access limited to {current}")
        } else {
            let copy = [plain, "winbox"]
                .iter()
                .filter_map(|n| find(n))
                .map(service_addr)
                .find(|a| !is_open(a));
            match copy {
                Some(a) => {
                    body.insert(key.into(), json!(a));
                    format!("{target} enabled; access limited to {a} (copied from {plain}/winbox)")
                }
                None => format!(
                    "⚠ {target} enabled but open to every address. Limit it: /ip service set {target} {key}=YOUR.IP/32"
                ),
            }
        };
        self.patch(&format!("/ip/service/{}", st(svc, ".id")), Value::Object(body))?;

        let default = if api_device { 8729 } else { 443 };
        let port = st(svc, "port").parse().unwrap_or(default);
        Ok((note, port))
    }

    /// Sets `/ip service <name> disabled=yes` (no-op if it is already disabled).
    fn disable_service(&self, name: &str) -> Result<(), String> {
        let services = self.get("/ip/service")?;
        let svc = services
            .as_array()
            .and_then(|a| a.iter().find(|s| st(s, "name") == name))
            .ok_or_else(|| format!("service {name} not found"))?;
        if st(svc, "disabled") == "true" {
            return Ok(());
        }
        self.patch(&format!("/ip/service/{}", st(svc, ".id")), json!({ "disabled": "true" }))?;
        Ok(())
    }

    /// Enables the secure service, then proves it works by connecting over it.
    /// Returns the updated device (switched to the secure protocol), its info and a note.
    pub fn switch_to_secure(&self, device: &Device) -> Result<(Device, DeviceInfo, String), String> {
        let (note, port) = self.enable_secure_service(device.api, &device.host)?;
        let mut secure = device.clone();
        secure.https = true;
        secure.port = None;
        if port != secure.default_port() {
            secure.port = Some(port);
        }
        let fail = |e: String| format!("{note}, but connecting over it failed: {e}. Check the firewall allows port {port}.");
        let ros = RouterOs::new(&secure, self.pass.clone()).map_err(fail)?;
        let info = ros.info().map_err(fail)?;
        let mut note = note;
        // HTTPS works: turn plain HTTP (www) off, over the new secure connection.
        if !device.api {
            note = match ros.disable_service("www") {
                Ok(()) => format!("{note}; plain www disabled"),
                Err(e) => format!("{note}; ⚠ could not disable www: {e}"),
            };
        }
        Ok((secure, info, note))
    }
}

// ---------------------------------------------------------------------------
// WiFi: new `wifi` package (/interface/wifi) and legacy `wireless` package
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WifiPkg {
    /// RouterOS 7.13+ `wifi-qcom` / `wifi-qcom-ac`: /interface/wifi
    Wifi,
    /// Legacy `wireless` package: /interface/wireless
    Wireless,
}

impl WifiPkg {
    fn path(self) -> &'static str {
        match self {
            WifiPkg::Wifi => "/interface/wifi",
            WifiPkg::Wireless => "/interface/wireless",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    G2,
    G5,
    G6,
    Unknown,
}

impl Band {
    pub fn label(self) -> &'static str {
        match self {
            Band::G2 => "2.4 GHz",
            Band::G5 => "5 GHz",
            Band::G6 => "6 GHz",
            Band::Unknown => "?",
        }
    }
    /// From RouterOS band names such as `2ghz-ax` or `5ghz-a/n/ac`.
    fn from_text(s: &str) -> Band {
        let s = s.to_ascii_lowercase();
        if s.contains("2ghz") {
            Band::G2
        } else if s.contains("5ghz") {
            Band::G5
        } else if s.contains("6ghz") {
            Band::G6
        } else {
            Band::Unknown
        }
    }
    fn from_mhz(mhz: u32) -> Band {
        match mhz {
            2400..=2500 => Band::G2,
            4900..=5899 => Band::G5,
            5925..=7125 => Band::G6,
            _ => Band::Unknown,
        }
    }
}

#[derive(Clone, Debug)]
pub struct WifiIface {
    id: String,
    pub name: String,
    pub pkg: WifiPkg,
    pub band: Band,
    /// WiFi standard from the band name, e.g. `ax`, `be` or `a/n/ac`.
    pub standard: String,
    pub width: String,
    /// ap, station, ... (wifi) or ap-bridge, station, ... (wireless).
    pub mode: String,
    pub ssid: String,
    pub country: String,
    pub disabled: bool,
    pub running: bool,
    /// Set for virtual interfaces (guest networks etc.).
    pub master_interface: Option<String>,
    pub security: WifiSecurity,
}

/// Authentication of one interface and where its passphrase is stored.
#[derive(Clone, Debug, Default)]
pub struct WifiSecurity {
    /// e.g. `wpa2-psk,wpa3-psk`; empty when unknown.
    pub auth: String,
    /// `None` when the router did not return it (not set, or hidden from this user).
    pub passphrase: Option<String>,
    /// Where the passphrase is set, e.g. `interface` or `security profile 'home'`.
    pub source: String,
    /// Menu item to change (`menu/*id`) and the properties that hold the passphrase.
    path: String,
    keys: Vec<&'static str>,
}

impl WifiSecurity {
    /// True when both interfaces take their passphrase from the same place.
    pub fn same_target(&self, other: &WifiSecurity) -> bool {
        !self.path.is_empty() && self.path == other.path && self.keys == other.keys
    }
}

/// A WPA passphrase RouterOS accepts: 8–63 printable ASCII characters or 64 hex digits.
pub fn valid_passphrase(p: &str) -> bool {
    let n = p.len();
    p.is_ascii()
        && ((8..=63).contains(&n) && p.bytes().all(|b| (0x20..0x7f).contains(&b))
            || n == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl WifiIface {
    pub fn is_virtual(&self) -> bool {
        self.master_interface.is_some()
    }
    /// "5 GHz ax", or just the band when the standard is unknown.
    pub fn band_label(&self) -> String {
        if self.standard.is_empty() {
            self.band.label().to_string()
        } else {
            format!("{} {}", self.band.label(), self.standard)
        }
    }
}

/// A change to one interface. `None` fields are left as they are on the router.
#[derive(Clone, Debug, Default)]
pub struct WifiEdit {
    pub ssid: Option<String>,
    pub country: Option<String>,
    pub disabled: Option<bool>,
}

impl RouterOs {
    /// All WiFi interfaces from whichever WiFi package(s) the router has. Empty when it has none.
    pub fn wifi_interfaces(&self) -> Result<Vec<WifiIface>, String> {
        let mut out = Vec::new();

        let new_pkg = self.list_optional("/interface/wifi")?;
        if let Some(items) = &new_pkg {
            // Profiles are only needed to show values an interface inherits.
            let channels = self.list_optional("/interface/wifi/channel").ok().flatten().unwrap_or_default();
            let configs = self
                .list_optional("/interface/wifi/configuration")
                .ok()
                .flatten()
                .unwrap_or_default();
            let radios = self.list_optional("/interface/wifi/radio").ok().flatten().unwrap_or_default();
            let secs = self.list_optional("/interface/wifi/security").ok().flatten().unwrap_or_default();
            for it in items {
                out.push(parse_wifi(it, &channels, &configs, &radios, &secs));
            }
        }

        let legacy = self.list_optional("/interface/wireless")?;
        if let Some(items) = &legacy {
            let profiles = self
                .list_optional("/interface/wireless/security-profiles")
                .ok()
                .flatten()
                .unwrap_or_default();
            for it in items {
                out.push(parse_wireless(it, &profiles));
            }
        }

        inherit_from_master(&mut out);
        Ok(out)
    }

    /// Changes SSID, country and/or enabled state of one interface. Returns what was changed.
    pub fn set_wifi_iface(&self, iface: &WifiIface, edit: &WifiEdit) -> Result<String, String> {
        let new = iface.pkg == WifiPkg::Wifi;
        let mut body = Map::new();
        let mut what = Vec::new();
        if let Some(ssid) = &edit.ssid {
            body.insert(if new { "configuration.ssid" } else { "ssid" }.into(), json!(ssid));
            what.push(format!("SSID '{ssid}'"));
        }
        if let Some(country) = &edit.country {
            // The wireless package uses lower-case country names.
            let (key, value) = if new {
                ("configuration.country", country.clone())
            } else {
                ("country", country.to_lowercase())
            };
            body.insert(key.into(), json!(value));
            what.push(format!("country {country}"));
        }
        if let Some(d) = edit.disabled {
            body.insert("disabled".into(), json!(if d { "yes" } else { "no" }));
            what.push(if d { "disabled" } else { "enabled" }.to_string());
        }
        if body.is_empty() {
            return Ok("Nothing to change".into());
        }
        self.patch(&format!("{}/{}", iface.pkg.path(), iface.id), Value::Object(body))?;
        Ok(what.join(", "))
    }

    /// Sets the WPA passphrase where the interface takes it from (interface, configuration
    /// or security profile; a shared profile changes it for every interface using it).
    pub fn set_wifi_passphrase(&self, iface: &WifiIface, pass: &str) -> Result<String, String> {
        if !valid_passphrase(pass) {
            return Err("Passphrase must be 8–63 characters (or 64 hex digits)".into());
        }
        let s = &iface.security;
        if s.path.is_empty() || s.keys.is_empty() {
            return Err("Could not find where this interface's passphrase is set".into());
        }
        let body: Map<String, Value> = s.keys.iter().map(|k| (k.to_string(), json!(pass))).collect();
        self.patch(&s.path, Value::Object(body))?;
        Ok(format!("passphrase changed ({})", s.source))
    }
}

/// Security of a `wifi` package interface: inline values first, then its security profile,
/// then its configuration profile's inline values and security profile.
fn wifi_security(it: &Value, config: Option<&Value>, secs: &[Value]) -> WifiSecurity {
    let iface_path = format!("{}/{}", WifiPkg::Wifi.path(), st(it, ".id"));
    let own = |v: &Value, path: String, source: String| -> Option<WifiSecurity> {
        let pass = st(v, "security.passphrase");
        let auth = st(v, "security.authentication-types");
        (!pass.is_empty() || !auth.is_empty()).then(|| WifiSecurity {
            auth,
            passphrase: non_empty(pass),
            source,
            path,
            keys: vec!["security.passphrase"],
        })
    };
    let profile = |name: String| -> Option<WifiSecurity> {
        let p = find_by_name(secs, &name)?;
        Some(WifiSecurity {
            auth: st(p, "authentication-types"),
            passphrase: non_empty(st(p, "passphrase")),
            source: format!("security profile '{name}'"),
            path: format!("/interface/wifi/security/{}", st(p, ".id")),
            keys: vec!["passphrase"],
        })
    };
    if let Some(s) = own(it, iface_path.clone(), "interface".into()) {
        return s;
    }
    if let Some(s) = profile(st(it, "security")) {
        return s;
    }
    if let Some(c) = config {
        let name = st(c, "name");
        if let Some(s) = own(c, format!("/interface/wifi/configuration/{}", st(c, ".id")), format!("configuration '{name}'")) {
            return s;
        }
        if let Some(s) = profile(st(c, "security")) {
            return s;
        }
    }
    // Nothing set yet: a new passphrase goes on the interface itself.
    WifiSecurity { source: "interface".into(), path: iface_path, keys: vec!["security.passphrase"], ..Default::default() }
}

/// Security of a legacy `wireless` interface: always its security profile.
fn wireless_security(it: &Value, profiles: &[Value]) -> WifiSecurity {
    let name = st(it, "security-profile");
    let Some(p) = find_by_name(profiles, &name) else {
        return WifiSecurity { source: format!("security profile '{name}' (not found)"), ..Default::default() };
    };
    let auth = if st(p, "mode") == "none" { "none (open)".to_string() } else { st(p, "authentication-types") };
    let pass = non_empty(st(p, "wpa2-pre-shared-key")).or_else(|| non_empty(st(p, "wpa-pre-shared-key")));
    WifiSecurity {
        auth,
        passphrase: pass,
        source: format!("security profile '{name}'"),
        path: format!("/interface/wireless/security-profiles/{}", st(p, ".id")),
        keys: vec!["wpa2-pre-shared-key", "wpa-pre-shared-key"],
    }
}

/// Virtual interfaces share the master's radio: show its band and standard, and its
/// running state (a disabled virtual interface stays disabled).
fn inherit_from_master(list: &mut [WifiIface]) {
    let masters: Vec<(String, WifiPkg, Band, String, bool)> = list
        .iter()
        .map(|w| (w.name.clone(), w.pkg, w.band, w.standard.clone(), w.running && !w.disabled))
        .collect();
    for w in list.iter_mut() {
        let Some(m) = w.master_interface.as_deref() else { continue };
        if let Some((_, _, band, standard, running)) = masters.iter().find(|x| x.0 == m && x.1 == w.pkg) {
            w.band = *band;
            w.standard = standard.clone();
            w.running = *running && !w.disabled;
        }
    }
}

fn find_by_name<'a>(list: &'a [Value], name: &str) -> Option<&'a Value> {
    if name.is_empty() {
        return None;
    }
    list.iter().find(|v| st(v, "name") == name)
}

/// The standard part of a band name: `5ghz-ax` → `ax`, `2ghz-b/g/n` → `b/g/n`.
/// For a list such as `5ghz-a,5ghz-n,5ghz-ac,5ghz-ax` the last (newest) one.
fn standard_of(band: &str) -> String {
    band.split(',')
        .last()
        .and_then(|b| b.trim().split_once('-'))
        .map(|(_, s)| s.to_string())
        .unwrap_or_default()
}

fn parse_wifi(it: &Value, channels: &[Value], configs: &[Value], radios: &[Value], secs: &[Value]) -> WifiIface {
    let name = st(it, "name");
    let channel_profile = find_by_name(channels, &st(it, "channel"));
    let config_profile = find_by_name(configs, &st(it, "configuration"));

    // Inline value first, then the referenced profile.
    let inherit = |key: &str, profile: Option<&Value>, profile_key: &str| {
        let v = st(it, key);
        if v.is_empty() {
            profile.map(|p| st(p, profile_key)).unwrap_or_default()
        } else {
            v
        }
    };
    let frequency = inherit("channel.frequency", channel_profile, "frequency");
    let band_text = inherit("channel.band", channel_profile, "band");
    let width = inherit("channel.width", channel_profile, "width");
    let mode = inherit("configuration.mode", config_profile, "mode");
    let ssid = inherit("configuration.ssid", config_profile, "ssid");
    let country = inherit("configuration.country", config_profile, "country");

    let radio_mac = st(it, "radio-mac");
    let radio_bands = radios
        .iter()
        .find(|r| st(r, "interface") == name || (!radio_mac.is_empty() && st(r, "radio-mac") == radio_mac))
        .map(|r| st(r, "bands"))
        .unwrap_or_default();

    let mut band = Band::from_text(&band_text);
    if band == Band::Unknown {
        if let Some(m) = first_number(&frequency) {
            band = Band::from_mhz(m);
        }
    }
    if band == Band::Unknown {
        band = Band::from_text(&radio_bands);
    }
    let mut standard = standard_of(&band_text);
    if standard.is_empty() {
        standard = standard_of(&radio_bands);
    }

    WifiIface {
        id: st(it, ".id"),
        name,
        pkg: WifiPkg::Wifi,
        band,
        standard,
        width: if width.is_empty() { "auto".into() } else { width },
        mode: if mode.is_empty() { "ap".into() } else { mode },
        ssid,
        country,
        disabled: is_true(&st(it, "disabled")),
        running: is_true(&st(it, "running")),
        master_interface: non_empty(st(it, "master-interface")),
        security: wifi_security(it, config_profile, secs),
    }
}

fn parse_wireless(it: &Value, profiles: &[Value]) -> WifiIface {
    let band_text = st(it, "band");
    let frequency = st(it, "frequency");
    let mut band = Band::from_text(&band_text);
    if band == Band::Unknown {
        if let Some(m) = first_number(&frequency) {
            band = Band::from_mhz(m);
        }
    }
    WifiIface {
        id: st(it, ".id"),
        name: st(it, "name"),
        pkg: WifiPkg::Wireless,
        band,
        standard: standard_of(&band_text),
        width: st(it, "channel-width"),
        mode: st(it, "mode"),
        ssid: st(it, "ssid"),
        country: st(it, "country"),
        disabled: is_true(&st(it, "disabled")),
        running: is_true(&st(it, "running")),
        master_interface: non_empty(st(it, "master-interface")),
        security: wireless_security(it, profiles),
    }
}

// ---------------------------------------------------------------------------
// LTE (read only)
// ---------------------------------------------------------------------------

/// One LTE interface and its `monitor once` values, as the router shows them.
#[derive(Clone, Debug, Default)]
pub struct LteInfo {
    pub name: String,
    /// e.g. `B3@20Mhz earfcn: 1300 phy-cellid: 251`.
    pub primary_band: String,
    pub session_uptime: String,
    pub rssi: String,
    pub rsrq: String,
    pub ri: String,
    pub disabled: bool,
    pub running: bool,
    /// Set when `monitor` failed.
    pub error: Option<String>,
}

impl RouterOs {
    /// LTE interfaces with their signal values. Empty when the router has none.
    pub fn lte_status(&self) -> Result<Vec<LteInfo>, String> {
        let Some(items) = self.list_optional("/interface/lte")? else { return Ok(Vec::new()) };
        let mut out = Vec::new();
        for it in &items {
            let mut l = LteInfo {
                name: st(it, "name"),
                disabled: is_true(&st(it, "disabled")),
                running: is_true(&st(it, "running")),
                ..Default::default()
            };
            if !l.disabled {
                match self.post("/interface/lte/monitor", json!({ "numbers": l.name, "once": "" })) {
                    Ok(v) => {
                        let m = one(v);
                        l.primary_band = st(&m, "primary-band");
                        l.session_uptime = st(&m, "session-uptime");
                        l.rssi = with_unit(st(&m, "rssi"), "dBm");
                        l.rsrq = with_unit(st(&m, "rsrq"), "dB");
                        l.ri = st(&m, "ri");
                    }
                    Err(e) => l.error = Some(e),
                }
            }
            out.push(l);
        }
        Ok(out)
    }
}

/// Adds the unit when the router gave a bare number (`-67` → `-67 dBm`).
fn with_unit(v: String, unit: &str) -> String {
    if v.parse::<f64>().is_ok() {
        format!("{v} {unit}")
    } else {
        v
    }
}

// ---------------------------------------------------------------------------
// Update check (read only: nothing is installed or rebooted)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub identity: String,
    pub board: String,
    pub channel: String,
    pub installed: String,
    /// Newest version in the device's channel; `None` when it could not be found out.
    pub latest: Option<String>,
    /// Where `latest` came from, or why it is missing.
    pub note: String,
    /// RouterBOARD firmware; `None` on CHR / x86.
    pub fw_current: Option<String>,
    pub fw_upgrade: Option<String>,
}

impl UpdateInfo {
    pub fn update_available(&self) -> bool {
        self.latest
            .as_deref()
            .is_some_and(|l| version_key(l) > version_key(&self.installed))
    }

    pub fn firmware_pending(&self) -> bool {
        match (&self.fw_current, &self.fw_upgrade) {
            (Some(c), Some(u)) => version_key(u) > version_key(c),
            _ => false,
        }
    }
}

/// Sort key for RouterOS versions: "7.17rc2" < "7.17" < "7.17.1".
fn version_key(v: &str) -> (Vec<u32>, u32, u32) {
    let v = v.split_whitespace().next().unwrap_or("");
    let split = v.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(v.len());
    let (main, pre) = v.split_at(split);
    let nums = main.split('.').filter_map(|p| p.parse().ok()).collect();
    let pre_num = first_number(pre).unwrap_or(0);
    // Releases sort after any beta / rc of the same number.
    let rank = if pre.is_empty() {
        3
    } else if pre.starts_with("rc") {
        2
    } else {
        1
    };
    (nums, rank, pre_num)
}

fn is_true(s: &str) -> bool {
    matches!(s, "true" | "yes")
}

/// The newest version MikroTik publishes for a channel, fetched from this PC.
/// v6 devices only ever look at v6 channels (never suggest v6 → v7).
pub fn latest_from_mikrotik(installed: &str, channel: &str) -> Result<String, String> {
    let major = installed.split('.').next().unwrap_or("");
    let channel = if channel.is_empty() { "stable" } else { channel };
    let file = match major {
        "6" => format!("NEWEST6.{channel}"),
        "7" => format!("NEWESTa7.{channel}"),
        _ => return Err(format!("Unknown RouterOS version \"{installed}\"")),
    };
    let url = format!("https://upgrade.mikrotik.com/routeros/{file}");
    let http = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = http.get(&url).send().map_err(|e| {
        if e.is_timeout() { format!("{url}: timed out") } else { describe(e) }
    })?;
    if !resp.status().is_success() {
        return Err(format!("{url}: HTTP {}", resp.status().as_u16()));
    }
    // The file holds "<version> <build time>".
    let text = resp.text().map_err(|e| e.to_string())?;
    let v = text.split_whitespace().next().unwrap_or("").to_string();
    if v.is_empty() || !v.starts_with(major) {
        return Err(format!("{url}: unexpected reply"));
    }
    Ok(v)
}

impl RouterOs {
    pub fn check_updates(&self) -> Result<UpdateInfo, String> {
        let identity = one(self.get("/system/identity")?);
        let resource = one(self.get("/system/resource")?);
        let mut u = UpdateInfo {
            identity: or_q(st(&identity, "name")),
            board: or_q(st(&resource, "board-name")),
            installed: st(&resource, "version").split_whitespace().next().unwrap_or("").to_string(),
            ..Default::default()
        };

        // Ask the router itself (needs internet + DNS on the router).
        self.slow.set(true);
        let checked = self.post("/system/package/update/check-for-updates", json!({}));
        self.slow.set(false);
        let pkg = one(self.get("/system/package/update")?);
        u.channel = st(&pkg, "channel");
        let status = st(&pkg, "status");
        let latest = st(&pkg, "latest-version");
        let router_failed = match &checked {
            Err(e) => Some(e.clone()),
            Ok(_) if latest.is_empty() || status.to_uppercase().starts_with("ERROR") => {
                Some(if status.is_empty() { "no answer".into() } else { status.clone() })
            }
            Ok(_) => None,
        };
        match router_failed {
            None => {
                u.latest = Some(latest);
                u.note = status;
            }
            Some(why) => match latest_from_mikrotik(&u.installed, &u.channel) {
                Ok(v) => {
                    u.latest = Some(v);
                    u.note = format!("From mikrotik.com (router could not check: {why})");
                }
                Err(e) => u.note = format!("Router could not check: {why}. mikrotik.com: {e}"),
            },
        }

        // RouterBOARD firmware (missing or routerboard=false on CHR / x86).
        if let Ok(rb) = self.get("/system/routerboard") {
            let rb = one(rb);
            if is_true(&st(&rb, "routerboard")) {
                u.fw_current = non_empty(st(&rb, "current-firmware"));
                u.fw_upgrade = non_empty(st(&rb, "upgrade-firmware"));
            }
        }
        Ok(u)
    }

    /// Downloads the newest RouterOS of the device's channel and reboots to install it.
    /// Refuses a major version change (never v6 → v7).
    pub fn install_update(&self) -> Result<String, String> {
        let resource = one(self.get("/system/resource")?);
        let installed = st(&resource, "version").split_whitespace().next().unwrap_or("").to_string();

        self.slow.set(true);
        let checked = self.post("/system/package/update/check-for-updates", json!({}));
        self.slow.set(false);
        checked.map_err(|e| format!("Router could not check for updates: {e}"))?;
        let pkg = one(self.get("/system/package/update")?);
        let latest = st(&pkg, "latest-version");
        if latest.is_empty() {
            return Err(format!("Router could not check for updates: {}", st(&pkg, "status")));
        }
        if version_key(&latest) <= version_key(&installed) {
            return Err(format!("Already up to date ({installed})"));
        }
        if latest.split('.').next() != installed.split('.').next() {
            return Err(format!("Refusing a major upgrade {installed} → {latest}; do it by hand"));
        }

        // The download can outlast the request timeout; the router keeps going, so poll.
        self.slow.set(true);
        let started = self.post("/system/package/update/download", json!({}));
        self.slow.set(false);
        let deadline = std::time::Instant::now() + Duration::from_secs(15 * 60);
        loop {
            let pkg = one(self.get("/system/package/update")?);
            let status = st(&pkg, "status");
            let s = status.to_lowercase();
            if s.contains("downloaded") {
                break;
            }
            if s.starts_with("error") || (started.is_err() && !s.contains("download")) {
                let why = started.err().unwrap_or(status);
                return Err(format!("Download failed: {why}"));
            }
            if std::time::Instant::now() > deadline {
                return Err(format!("Download did not finish in 15 minutes ({status})"));
            }
            std::thread::sleep(Duration::from_secs(5));
        }
        self.reboot();
        Ok(format!("Downloaded {latest}; rebooting to install ({installed} → {latest})"))
    }

    /// Upgrades the RouterBOARD firmware to the version of the installed RouterOS and reboots.
    pub fn upgrade_firmware(&self) -> Result<String, String> {
        let rb = one(self.get("/system/routerboard")?);
        if !is_true(&st(&rb, "routerboard")) {
            return Err("Not a RouterBOARD (no firmware to upgrade)".into());
        }
        let current = st(&rb, "current-firmware");
        let upgrade = st(&rb, "upgrade-firmware");
        if version_key(&upgrade) <= version_key(&current) {
            return Err(format!("Firmware is already current ({current})"));
        }
        self.slow.set(true);
        let r = self.post("/system/routerboard/upgrade", json!({}));
        self.slow.set(false);
        r.map_err(|e| format!("Firmware upgrade failed: {e}"))?;
        self.reboot();
        Ok(format!("Firmware {current} → {upgrade} written; rebooting"))
    }

    /// `/export file=...`: saves a text configuration export (.rsc) in the router's Files.
    /// Returns the file name on the router and its size.
    pub fn backup_rsc(&self) -> Result<(String, Option<u64>), String> {
        let name = self.backup_name()?;
        self.slow.set(true);
        let r = self.post("/export", json!({ "file": name }));
        self.slow.set(false);
        r.map_err(|e| format!("Export failed: {e}"))?;
        self.wait_for_file(&format!("{name}.rsc"))
    }

    /// `/system/backup/save name=...`: saves a binary backup (.backup) in the router's Files.
    pub fn backup_binary(&self) -> Result<(String, Option<u64>), String> {
        let name = self.backup_name()?;
        self.slow.set(true);
        let r = self.post("/system/backup/save", json!({ "name": name }));
        self.slow.set(false);
        r.map_err(|e| format!("Backup failed: {e}"))?;
        self.wait_for_file(&format!("{name}.backup"))
    }

    /// `<flash/>identity-YYYYMMDD-HHMM` (PC local time). Devices with a `flash` folder keep
    /// the root in RAM, so the file goes into `flash/` there to survive a reboot.
    fn backup_name(&self) -> Result<String, String> {
        let id = one(self.get("/system/identity")?);
        let ident: String = st(&id, "name")
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        let ident = if ident.is_empty() { "router".to_string() } else { ident };
        let files = self.get("/file")?;
        let has_flash = files.as_array().is_some_and(|a| {
            a.iter().any(|f| st(f, "name") == "flash" && st(f, "type").contains("directory"))
        });
        let prefix = if has_flash { "flash/" } else { "" };
        Ok(format!("{prefix}{ident}-{}", chrono::Local::now().format("%Y%m%d-%H%M")))
    }

    /// The router writes the file in the background; wait until it shows up in Files.
    fn wait_for_file(&self, file: &str) -> Result<(String, Option<u64>), String> {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let files = self.get("/file")?;
            if let Some(f) = files.as_array().and_then(|a| a.iter().find(|f| st(f, "name") == file)) {
                let size = st(f, "size").replace(' ', "").parse().ok();
                return Ok((file.to_string(), size));
            }
            if std::time::Instant::now() > deadline {
                return Err(format!("{file} did not appear in Files within a minute"));
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    /// Downloads a file from the router's Files with `/file/read`. `Ok(None)` when the
    /// router is older than RouterOS 7.13, which has no way to read files over the API.
    pub fn download_file(&self, file: &str, size: Option<u64>) -> Result<Option<Vec<u8>>, String> {
        let resource = one(self.get("/system/resource")?);
        let version = st(&resource, "version");
        if version_key(&version).0 < vec![7, 13] {
            return Ok(None);
        }
        let data = self.read_file(file)?;
        match size {
            Some(s) if s != data.len() as u64 => Err(format!("download gave {} of {s} bytes", data.len())),
            _ => Ok(Some(data)),
        }
    }

    fn read_file(&self, file: &str) -> Result<Vec<u8>, String> {
        const CHUNK: usize = 32_768;
        let mut out = Vec::new();
        loop {
            let chunk = self.read_chunk(file, out.len(), CHUNK)?;
            let n = chunk.len();
            out.extend_from_slice(&chunk);
            if n < CHUNK {
                return Ok(out);
            }
            if out.len() > 256 * 1024 * 1024 {
                return Err("File is too large".into());
            }
        }
    }

    fn read_chunk(&self, file: &str, offset: usize, size: usize) -> Result<Vec<u8>, String> {
        let attrs = [
            ("file".to_string(), file.to_string()),
            ("offset".to_string(), offset.to_string()),
            ("chunk-size".to_string(), size.to_string()),
        ];
        match &self.t {
            Transport::Api(conn) => {
                let mut conn = conn.borrow_mut();
                conn.set_timeout(api::TIMEOUT);
                match conn.run("/file/read", &attrs) {
                    Ok(r) => Ok(r.data.unwrap_or_default()),
                    Err(e) => Err(format!("/file/read: {e}")),
                }
            }
            Transport::Rest { http, base, user } => {
                let body: Map<String, Value> = attrs.into_iter().map(|(k, v)| (k, Value::String(v))).collect();
                let resp = http
                    .post(format!("{base}/rest/file/read"))
                    .basic_auth(user, Some(&self.pass))
                    .json(&body)
                    .send()
                    .map_err(describe)?;
                let status = resp.status();
                let bytes = resp.bytes().map_err(|e| e.to_string())?;
                if !status.is_success() {
                    return Err(format!("/file/read: HTTP {}: {}", status.as_u16(), String::from_utf8_lossy(&bytes)));
                }
                Ok(json_bytes_field(&bytes, "data").unwrap_or_default())
            }
        }
    }

    /// The connection drops while the router reboots, so errors here are expected.
    fn reboot(&self) {
        let _ = self.post("/system/reboot", json!({}));
    }
}

// ---------------------------------------------------------------------------
// Basic configuration (Basic tab)
// ---------------------------------------------------------------------------

/// Name of the script (and its scheduler entry) that refreshes the Slovenian address list.
pub const SI_SCRIPT_NAME: &str = "si_ipv4_update";

/// Rebuilds firewall address list `si_ipv4` from plitw/ros-country-ips.
pub const SI_SCRIPT: &str = "/ip firewall address-list remove [/ip firewall address-list find list=si_ipv4]
/delay 10s;
/tool fetch url=\"https://plitw.github.io/ros-country-ips/routeros_lists/si_ipv4.rsc\"
/delay 10s;
/import file-name=si_ipv4.rsc
/delay 10s;
/file remove si_ipv4.rsc";

const SCRIPT_POLICY: &str = "ftp,read,write,policy,test";

impl RouterOs {
    fn major_version(&self) -> Result<u32, String> {
        let r = one(self.get("/system/resource")?);
        Ok(first_number(&st(&r, "version")).unwrap_or(7))
    }

    /// Finds an item of a list menu by a field value.
    fn find_in(&self, menu: &str, key: &str, value: &str) -> Result<Option<Value>, String> {
        let list = self.get(menu)?;
        Ok(list.as_array().and_then(|a| a.iter().find(|x| st(x, key) == value).cloned()))
    }

    /// Adds an item, or updates the one whose `name` matches.
    fn upsert_named(&self, menu: &str, name: &str, fields: Value) -> Result<&'static str, String> {
        match self.find_in(menu, "name", name)? {
            Some(item) => {
                self.patch(&format!("{menu}/{}", st(&item, ".id")), fields)?;
                Ok("updated")
            }
            None => {
                let mut body = fields;
                body["name"] = json!(name);
                self.post(&format!("{menu}/add"), body)?;
                Ok("added")
            }
        }
    }

    /// System > NTP Client: enable with the given servers (names allowed).
    pub fn set_ntp(&self, servers: &[String]) -> Result<String, String> {
        let list = servers.join(",");
        if self.major_version()? >= 7 {
            self.post("/system/ntp/client/set", json!({ "enabled": "yes", "servers": list }))?;
        } else {
            self.post("/system/ntp/client/set", json!({ "enabled": "yes", "server-dns-names": list }))?;
        }
        Ok(format!("NTP client enabled: {list}"))
    }

    /// System > NTP Client > Reset Freq Drift (RouterOS 7), then shows the sync status.
    pub fn reset_ntp_drift(&self) -> Result<String, String> {
        if self.major_version()? < 7 {
            return Err("Reset drift is not available on RouterOS 6".into());
        }
        self.post("/system/ntp/client/reset-freq-drift", json!({}))?;
        std::thread::sleep(Duration::from_secs(3));
        let c = one(self.get("/system/ntp/client")?);
        Ok(format!("drift reset; status {}", or_q(st(&c, "status"))))
    }

    /// IP > Cloud: DDNS on/off and update interval. Returns the DNS name when enabled.
    pub fn set_cloud(&self, enable: bool, interval: &str) -> Result<String, String> {
        if !enable {
            self.post("/ip/cloud/set", json!({ "ddns-enabled": "no" }))?;
            return Ok("Cloud DDNS disabled".into());
        }
        let mut note = String::new();
        if let Err(e) =
            self.post("/ip/cloud/set", json!({ "ddns-enabled": "yes", "ddns-update-interval": interval }))
        {
            // Older RouterOS has no ddns-update-interval.
            self.post("/ip/cloud/set", json!({ "ddns-enabled": "yes" }))
                .map_err(|_| format!("Cloud: {e}"))?;
            note = format!(" (interval not set: {e})");
        }
        let _ = self.post("/ip/cloud/force-update", json!({}));
        for _ in 0..8 {
            let c = one(self.get("/ip/cloud")?);
            let dns = st(&c, "dns-name");
            if !dns.is_empty() {
                return Ok(format!("Cloud DDNS enabled: {dns}{note}"));
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        Ok(format!("Cloud DDNS enabled, DNS name not assigned yet{note}"))
    }

    /// Reads the Cloud DNS name (empty when not assigned).
    pub fn cloud_dns_name(&self) -> Result<String, String> {
        Ok(st(&one(self.get("/ip/cloud")?), "dns-name"))
    }

    /// IP > Services: disables the named services. `keep` (the service this app connects
    /// over) is never disabled.
    pub fn disable_services(&self, names: &[String], keep: &str) -> Result<String, String> {
        let services = self.get("/ip/service")?;
        let services = services.as_array().cloned().unwrap_or_default();
        let (mut off, mut kept, mut missing) = (Vec::new(), Vec::new(), Vec::new());
        for n in names {
            if n == keep {
                kept.push(n.as_str());
                continue;
            }
            match services.iter().find(|s| st(s, "name") == *n) {
                Some(s) => {
                    if !is_true(&st(s, "disabled")) {
                        self.patch(&format!("/ip/service/{}", st(s, ".id")), json!({ "disabled": "true" }))?;
                    }
                    off.push(n.as_str());
                }
                None => missing.push(n.as_str()),
            }
        }
        let mut msg = format!("Services disabled: {}", if off.is_empty() { "none".into() } else { off.join(", ") });
        if !kept.is_empty() {
            msg += &format!("; ⚠ {} left on (MT Overseer connects over it)", kept.join(", "));
        }
        if !missing.is_empty() {
            msg += &format!("; not found: {}", missing.join(", "));
        }
        Ok(msg)
    }

    /// System > Logging: memory action keeps `lines` lines, and rules for
    /// critical/info/error/warning → memory exist and are enabled.
    pub fn set_logging(&self, lines: u32) -> Result<String, String> {
        let action = self
            .find_in("/system/logging/action", "name", "memory")?
            .ok_or("logging action 'memory' not found")?;
        self.patch(
            &format!("/system/logging/action/{}", st(&action, ".id")),
            json!({ "memory-lines": lines.to_string() }),
        )?;
        let rules = self.get("/system/logging")?;
        let rules = rules.as_array().cloned().unwrap_or_default();
        let mut changed = Vec::new();
        for topic in ["critical", "info", "error", "warning"] {
            let rule = rules
                .iter()
                .find(|r| st(r, "action") == "memory" && st(r, "topics").split(',').eq([topic]));
            match rule {
                Some(r) if is_true(&st(r, "disabled")) => {
                    self.patch(&format!("/system/logging/{}", st(r, ".id")), json!({ "disabled": "false" }))?;
                    changed.push(format!("{topic} enabled"));
                }
                Some(_) => {}
                None => {
                    self.post("/system/logging/add", json!({ "topics": topic, "action": "memory" }))?;
                    changed.push(format!("{topic} added"));
                }
            }
        }
        let rules_note = if changed.is_empty() { "rules OK".to_string() } else { changed.join(", ") };
        Ok(format!("Logging: memory {lines} lines; {rules_note}"))
    }

    /// System > Scripts + Scheduler: the Slovenian address-list script, run weekly at 03:00.
    pub fn set_si_script(&self) -> Result<String, String> {
        let s = self.upsert_named(
            "/system/script",
            SI_SCRIPT_NAME,
            json!({ "source": SI_SCRIPT, "policy": SCRIPT_POLICY }),
        )?;
        let sch = self.upsert_named(
            "/system/scheduler",
            SI_SCRIPT_NAME,
            json!({
                "start-time": "03:00:00",
                "interval": "7d",
                "on-event": format!("/system script run {SI_SCRIPT_NAME}"),
                "policy": SCRIPT_POLICY,
            }),
        )?;
        Ok(format!("Script {SI_SCRIPT_NAME} {s}; scheduler {sch} (weekly, 03:00)"))
    }

    /// System > Users: adds the user (group full) or resets its password and group.
    pub fn set_user(&self, name: &str, password: &str) -> Result<String, String> {
        let r = self.upsert_named("/user", name, json!({ "group": "full", "password": password }))?;
        Ok(format!("User {name} {r} (group full)"))
    }

    /// Tools > RoMON: enabled.
    pub fn enable_romon(&self) -> Result<String, String> {
        self.post("/tool/romon/set", json!({ "enabled": "yes" }))?;
        Ok("RoMON enabled".into())
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// REST returns single-item menus as an object, the binary API as a one-item list.
fn one(v: Value) -> Value {
    match v {
        Value::Array(mut a) if !a.is_empty() => a.swap_remove(0),
        other => other,
    }
}

/// Byte-exact value of a string field in a JSON reply. `/file/read` data may be binary:
/// raw bytes are kept as they are and `\u00XX` escapes become single bytes.
fn json_bytes_field(json: &[u8], key: &str) -> Option<Vec<u8>> {
    let pat = format!("\"{key}\":\"");
    let start = json.windows(pat.len()).position(|w| w == pat.as_bytes())? + pat.len();
    let mut out = Vec::new();
    let mut i = start;
    while i < json.len() {
        match json[i] {
            b'"' => return Some(out),
            b'\\' => {
                let e = *json.get(i + 1)?;
                i += 2;
                match e {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'u' => {
                        let hex = std::str::from_utf8(json.get(i..i + 4)?).ok()?;
                        let cp = u32::from_str_radix(hex, 16).ok()?;
                        i += 4;
                        if cp < 0x100 {
                            out.push(cp as u8);
                        } else {
                            let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
                            out.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
                        }
                    }
                    other => out.push(other),
                }
                continue;
            }
            b => out.push(b),
        }
        i += 1;
    }
    None
}

/// A string property, or "" when absent.
fn st(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn or_q(s: String) -> String {
    if s.is_empty() {
        "?".into()
    } else {
        s
    }
}

fn non_empty(s: String) -> Option<String> {
    if s.is_empty() || s == "none" {
        None
    } else {
        Some(s)
    }
}

fn first_number(s: &str) -> Option<u32> {
    s.split(|c: char| !c.is_ascii_digit())
        .find(|p| !p.is_empty())
        .and_then(|p| p.parse().ok())
}

/// reqwest's top-level message is terse; include the underlying causes.
fn describe(e: reqwest::Error) -> String {
    if e.is_timeout() {
        return "Timed out (is the REST service enabled: /ip service www-ssl or www?)".into();
    }
    let mut msg = e.to_string();
    let mut src = std::error::Error::source(&e);
    while let Some(s) = src {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        src = s.source();
    }
    tls_hint(msg)
}

/// Windows reports a broken router certificate as "no common algorithm"; say what to check.
pub fn tls_hint(msg: String) -> String {
    let m = msg.to_lowercase();
    if m.contains("common algorithm") || m.contains("0x80090331") || m.contains("handshake") || m.contains("ssl") {
        format!(
            "{msg}. The router's secure service has no usable certificate: check that one is assigned \
             (/ip service print detail) and that it is signed with a private key (flags K and T in \
             /certificate print)."
        )
    } else {
        msg
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_bytes() {
        let mut j = br#"[{"data":"a\"b\u0000\u00ff\n"#.to_vec();
        j.extend_from_slice(b"\xff\\u0161\"}]");
        assert_eq!(json_bytes_field(&j, "data").unwrap(), b"a\"b\x00\xff\n\xff\xc5\xa1");
        assert_eq!(json_bytes_field(b"{}", "data"), None);
    }

    #[test]
    fn band_detection() {
        assert_eq!(Band::from_text("2ghz-ax"), Band::G2);
        assert_eq!(Band::from_text("5ghz-a/n/ac"), Band::G5);
        assert_eq!(Band::from_text(""), Band::Unknown);
        assert_eq!(Band::from_mhz(2437), Band::G2);
        assert_eq!(Band::from_mhz(5180), Band::G5);
        assert_eq!(first_number("5180/ax/Ceee"), Some(5180));
        assert_eq!(first_number("auto"), None);
    }

    #[test]
    fn parses_new_wifi_with_profiles() {
        let iface = json!({".id":"*1","name":"wifi1","configuration":"cfg","channel.frequency":"",
                           "disabled":"false","running":"true"});
        let cfg = json!({"name":"cfg","ssid":"Office","country":"Slovenia","security":"sec1"});
        let sec = json!({".id":"*3","name":"sec1","authentication-types":"wpa2-psk,wpa3-psk","passphrase":"secret123"});
        let radio = json!({"interface":"wifi1","bands":"5ghz-a,5ghz-n,5ghz-ac,5ghz-ax"});
        let w = parse_wifi(&iface, &[], &[cfg], &[radio], &[sec]);
        assert_eq!(w.ssid, "Office");
        assert_eq!(w.country, "Slovenia");
        assert_eq!(w.band, Band::G5);
        assert_eq!((w.standard.as_str(), w.width.as_str(), w.mode.as_str()), ("ax", "auto", "ap"));
        assert!(!w.is_virtual());
        assert_eq!(w.band_label(), "5 GHz ax");
        assert_eq!(w.security.auth, "wpa2-psk,wpa3-psk");
        assert_eq!(w.security.passphrase.as_deref(), Some("secret123"));
        assert_eq!(w.security.path, "/interface/wifi/security/*3");
        assert!(valid_passphrase("12345678") && !valid_passphrase("short"));
    }

    #[test]
    fn parses_legacy_virtual() {
        let iface = json!({".id":"*5","name":"wlan2","master-interface":"wlan1","ssid":"Guest",
                           "band":"2ghz-b/g/n","security-profile":"guest"});
        let prof = json!({".id":"*2","name":"guest","mode":"dynamic-keys","authentication-types":"wpa2-psk","wpa2-pre-shared-key":"guestpass1"});
        let w = parse_wireless(&iface, &[prof]);
        assert_eq!(w.security.auth, "wpa2-psk");
        assert_eq!(w.security.passphrase.as_deref(), Some("guestpass1"));
        assert_eq!(w.security.path, "/interface/wireless/security-profiles/*2");
        let master = json!({".id":"*1","name":"wlan1","band":"5ghz-a/n/ac","running":"true","security-profile":"guest"});
        let virt = json!({".id":"*6","name":"wlan3","master-interface":"wlan1","running":"false"});
        let mut list = vec![parse_wireless(&master, &[]), parse_wireless(&virt, &[])];
        inherit_from_master(&mut list);
        assert_eq!((list[1].band, list[1].standard.as_str(), list[1].running), (Band::G5, "a/n/ac", true));
        assert!(w.is_virtual());
        assert_eq!(w.band, Band::G2);
        assert_eq!(w.standard, "b/g/n");
    }

    #[test]
    fn version_order() {
        assert!(version_key("7.17rc2") < version_key("7.17"));
        assert!(version_key("7.17beta4") < version_key("7.17rc1"));
        assert!(version_key("7.17") < version_key("7.17.1"));
        assert!(version_key("6.49.10") > version_key("6.49.9"));
        assert!(version_key("7.16.2 (stable)") == version_key("7.16.2"));
        let u = UpdateInfo {
            installed: "6.49.10".into(),
            latest: Some("6.49.17".into()),
            fw_current: Some("6.49.10".into()),
            fw_upgrade: Some("6.49.10".into()),
            ..Default::default()
        };
        assert!(u.update_available());
        assert!(!u.firmware_pending());
    }
}
