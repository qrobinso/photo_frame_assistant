//! Optional native LAN services. No sockets, probes or discovery identity
//! generation unless LAN access was explicitly enabled for this process.
mod discovery;
mod mqtt;
#[cfg(test)]
mod tests;

use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

static LAN: Mutex<Option<Lan>> = Mutex::new(None);

struct Lan {
    db: PathBuf,
    config: PathBuf,
    enabled: bool,
    port: u16,
    discovery: Option<discovery::Discovery>,
    mqtt: Option<mqtt::Broker>,
    settings: Settings,
    invalid_mqtt: bool,
}

fn read_config(path: &Path) -> Result<Value, String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| "Invalid LAN configuration".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(_) => Err("Cannot read LAN configuration".into()),
    }
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct Settings {
    enabled: bool,
    broker: String,
    port: u16,
    username: String,
    password: String,
    device_name: String,
    #[serde(flatten)]
    extras: serde_json::Map<String, Value>,
}

impl Settings {
    fn parse(mut v: Value) -> Result<Self, String> {
        let invalid = "Invalid MQTT configuration";
        // 0.5 accepted numeric strings and nullable credentials.
        for (key, default) in [
            ("enabled", json!(false)),
            ("broker", json!("")),
            ("port", json!(1883)),
            ("username", json!("")),
            ("password", json!("")),
            ("device_name", json!("Photo Frame")),
        ] {
            if v[key].is_null() {
                v[key] = default;
            }
        }
        if let Some(s) = v["port"].as_str() {
            v["port"] = json!(s.parse::<u16>().map_err(|_| invalid)?);
        }
        let mut result: Self = serde_json::from_value(v).map_err(|_| invalid)?;
        result.broker = result.broker.trim().into();
        if result.port == 0
            || (result.enabled && result.broker.is_empty())
            || result.broker.len() > 253
            || result.broker.contains(['/', '@', '#', '?'])
            || result
                .broker
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
            || result.username.len() > 65535
            || result.password.len() > 65535
        {
            return Err(invalid.into());
        }
        Ok(result)
    }

    fn update(&self, data: &Value) -> Result<Self, String> {
        if !data.is_object()
            || data.get("port").is_some_and(Value::is_null)
            || data.get("enabled").is_some_and(|value| !value.is_boolean())
        {
            return Err("Invalid MQTT settings".into());
        }
        let mut next = serde_json::to_value(self).map_err(|_| "Invalid MQTT settings")?;
        for k in [
            "enabled",
            "broker",
            "port",
            "username",
            "password",
            "device_name",
        ] {
            if let Some(v) = data.get(k) {
                next[k] = v.clone();
            }
        }
        let mut next = Self::parse(next)?;
        // Do not forward an unchanged credential to an arbitrary probe target.
        if data.get("password").is_none() || next.password == "__set__" {
            if !self.password.is_empty()
                && (self.broker != next.broker
                    || self.port != next.port
                    || self.username != next.username)
            {
                return Err("Re-enter the password for changed connection settings".into());
            }
            next.password.clone_from(&self.password);
        }
        Ok(next)
    }

    fn masked(&self) -> Value {
        json!({"enabled":self.enabled,"broker":self.broker,"port":self.port,
            "username":self.username,"password":if self.password.is_empty(){""}else{"__set__"},
            "device_name":self.device_name})
    }

    fn save(&self, dir: &Path) -> std::io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut file, self)?;
        file.as_file().sync_all()?;
        file.persist(dir.join("mqtt_config.json"))?;
        Ok(())
    }
}

impl Lan {
    fn restart_discovery(&mut self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let server = read_config(&self.config.join("server_settings.json"))?;
        self.discovery = None;
        if server
            .get("discovery_enabled")
            .is_none_or(|value| value == true)
        {
            self.discovery = Some(discovery::Discovery::start(
                &self.config,
                self.port,
                &server["advertise_ips"],
            )?);
        }
        Ok(())
    }
    fn restart_mqtt(&mut self) -> Result<(), String> {
        self.mqtt = None;
        if self.enabled && self.settings.enabled {
            self.mqtt = Some(mqtt::Broker::start(self.db.clone(), self.settings.clone())?);
        }
        Ok(())
    }
    fn status(&self) -> &str {
        if self.invalid_mqtt {
            return "Invalid MQTT configuration";
        }
        self.mqtt.as_ref().map_or("Disabled", mqtt::Broker::status)
    }
}

pub fn start(db: &Path, config: &Path, port: u16, enabled: bool) -> Result<(), String> {
    let mut slot = LAN.lock().unwrap();
    *slot = None;
    let parsed = read_config(&config.join("mqtt_config.json")).and_then(Settings::parse);
    let invalid_mqtt = parsed.is_err();
    let settings = match parsed {
        Ok(value) => value,
        Err(_) => Settings::parse(json!({}))?,
    };
    let mut lan = Lan {
        db: db.into(),
        config: config.into(),
        enabled,
        port,
        discovery: None,
        mqtt: None,
        settings,
        invalid_mqtt,
    };
    lan.restart_discovery()?;
    lan.restart_mqtt()?;
    *slot = Some(lan);
    Ok(())
}

/// Withdraw the advertisement and release both workers before process exit.
pub fn shutdown() {
    *LAN.lock().unwrap() = None;
}

pub fn api(method: &str, path: &str, data: &Value) -> (u16, Value) {
    let error = |code, message: &str| (code, json!({"success":false,"error":message}));
    let mut guard = LAN.lock().unwrap();
    let Some(lan) = guard.as_mut() else {
        return match (method, path) {
            ("GET", "/api/discovered_frames") => (200, json!([])),
            ("GET", "/api/discovery/status") => (200, discovery::status(None)),
            _ => error(503, "LAN services unavailable"),
        };
    };
    let value = match (method, path) {
        ("GET", "/api/discovery/status") => discovery::status(lan.discovery.as_ref()),
        ("GET", "/api/discovered_frames") => lan
            .discovery
            .as_ref()
            .map_or(json!([]), discovery::Discovery::frames),
        ("POST", "/api/restart_discovery") => {
            if lan.restart_discovery().is_err() {
                return error(500, "Unable to restart discovery");
            }
            let Some(service) = &lan.discovery else {
                return error(400, "Discovery is disabled");
            };
            if !service.registered() {
                return error(500, "Unable to register discovery service");
            }
            json!({"success":true})
        }
        ("GET", "/integrations") => {
            json!({"mqtt_settings":lan.settings.masked(),"mqtt_enabled":lan.settings.enabled,"mqtt_status":lan.status()})
        }
        ("POST", "/api/integrations/mqtt/settings") => {
            let next = match lan.settings.update(data) {
                Ok(s) => s,
                Err(e) => return error(400, &e),
            };
            if next.save(&lan.config).is_err() {
                return error(500, "Unable to save MQTT settings");
            }
            lan.invalid_mqtt = false;
            lan.settings = next;
            if lan.restart_mqtt().is_err() {
                return error(500, "Unable to start MQTT client");
            }
            json!({"success":true,"status":lan.status()})
        }
        ("POST", "/api/integrations/mqtt/test") => {
            if !lan.enabled {
                return (
                    200,
                    json!({"success":false,"status":"Disabled","message":"LAN access is disabled"}),
                );
            }
            let settings = match lan.settings.update(data) {
                Ok(s) if !s.broker.is_empty() => s,
                _ => return error(400, "Invalid MQTT connection settings"),
            };
            drop(guard);
            if mqtt::probe(settings) {
                json!({"success":true,"message":"Connection successful","status":"Connected"})
            } else {
                json!({"success":false,"message":"Connection failed","status":"Connection failed"})
            }
        }
        _ => return error(404, "Not found"),
    };
    (200, value)
}
