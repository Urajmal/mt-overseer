//! Minimal client for the RouterOS v7 REST API (`/rest/...`).
//! Docs: https://help.mikrotik.com/docs/spaces/ROS/pages/47579162/REST+API

use crate::model::Device;
use serde_json::Value;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub identity: String,
    pub version: String,
    pub board: String,
    pub uptime: String,
}

pub struct RouterOs {
    http: reqwest::blocking::Client,
    base: String,
    user: String,
    pass: String,
}

impl RouterOs {
    pub fn new(device: &Device, password: String) -> Result<Self, String> {
        let http = reqwest::blocking::Client::builder()
            // RouterOS devices almost always use self-signed certificates.
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true)
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            http,
            base: device.base_url(),
            user: device.username.clone(),
            pass: password,
        })
    }

    fn get(&self, path: &str) -> Result<Value, String> {
        let url = format!("{}/rest{}", self.base, path);
        let resp = self
            .http
            .get(&url)
            .basic_auth(&self.user, Some(&self.pass))
            .send()
            .map_err(describe)?;
        let status = resp.status();
        let body: Value = resp.json().unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        if status.as_u16() == 401 {
            return Err("Wrong username or password (HTTP 401)".into());
        }
        let detail = body
            .get("detail")
            .or_else(|| body.get("message"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| status.canonical_reason().unwrap_or("error"));
        Err(format!("HTTP {}: {detail}", status.as_u16()))
    }

    pub fn info(&self) -> Result<DeviceInfo, String> {
        let identity = self.get("/system/identity")?;
        let resource = self.get("/system/resource")?;
        Ok(DeviceInfo {
            identity: field(&identity, "name"),
            version: field(&resource, "version"),
            board: field(&resource, "board-name"),
            uptime: field(&resource, "uptime"),
        })
    }
}

fn field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or("?")
        .to_string()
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
    msg
}
