use super::*;
use crate::render::MAX_MIB;
use chrono::Offset;
use std::{
    fs,
    io::{Read, Seek, Write},
    path::PathBuf,
    sync::{OnceLock, RwLock},
};
struct System {
    dir: PathBuf,
    settings: RwLock<Value>,
}
static STATE: OnceLock<System> = OnceLock::new();
fn state() -> &'static System {
    STATE.get().expect("initialized before serving")
}
pub fn init(config: &Path, port: u16) -> std::result::Result<(), Box<dyn Error>> {
    let mut settings = json!({"server_name":sysinfo::System::host_name().unwrap_or_else(||"PFA".into()),"timezone":"UTC","cleanup_interval":24,"log_level":"INFO","max_upload_size":10,"discovery_port":port,"discovery_enabled":true,"advertise_ips":[],"dark_mode":false});
    let path = config.join("server_settings.json");
    if path.exists() {
        let stored: Value = serde_json::from_slice(&fs::read(path)?)?;
        for (k, v) in stored.as_object().ok_or("Invalid server settings")? {
            if settings.get(k).is_some() {
                settings[k] = v.clone();
            }
        }
    }
    // 0.5 accepted any number here. Never refuse to start over it.
    if let Some(n) = settings["max_upload_size"].as_i64() {
        settings["max_upload_size"] = json!(n.clamp(1, MAX_MIB as i64));
    }
    validate(&settings)?;
    STATE
        .set(System {
            dir: config.to_owned(),
            settings: RwLock::new(settings),
        })
        .map_err(|_| "Server already initialized")?;
    log("INFO", "PFA 2.0 started");
    Ok(())
}
fn validate(v: &Value) -> Result<()> {
    name(&v["server_name"])?;
    name(&v["timezone"])?
        .parse::<chrono_tz::Tz>()
        .map_err(|_| INVALID)?;
    if !matches!(
        v["log_level"].as_str(),
        Some("DEBUG" | "INFO" | "WARNING" | "ERROR")
    ) || !v["max_upload_size"]
        .as_u64()
        .is_some_and(|n| (1..=MAX_MIB as u64).contains(&n))
        || !matches!(v["cleanup_interval"].as_i64(), Some(1..=8760))
        || !matches!(v["discovery_port"].as_i64(), Some(0..=65535))
        || !v["dark_mode"].is_boolean()
        || !v["discovery_enabled"].is_boolean()
    {
        return Err(INVALID);
    }
    Ok(())
}
pub fn settings() -> Value {
    state().settings.read().unwrap().clone()
}
pub fn timezone() -> chrono_tz::Tz {
    STATE
        .get()
        .and_then(|s| s.settings.read().ok()?["timezone"].as_str()?.parse().ok())
        .unwrap_or(chrono_tz::UTC)
}
pub fn offset() -> i64 {
    i64::from(
        chrono::Utc::now()
            .with_timezone(&timezone())
            .offset()
            .fix()
            .local_minus_utc(),
    ) / 3600
}
fn file() -> PathBuf {
    std::env::var_os("LOG_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| state().dir.clone())
        .join("server.log")
}
fn rank(level: &str) -> usize {
    ["DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL"]
        .iter()
        .position(|&v| v == level)
        .unwrap_or_default()
}
pub fn log(level: &str, event: &str) {
    if STATE.get().is_none()
        || rank(level) < rank(settings()["log_level"].as_str().unwrap_or("INFO"))
    {
        return;
    }
    let path = file();
    if path.is_symlink() {
        return;
    }
    if path.metadata().is_ok_and(|m| m.len() > 5 * 1024 * 1024) {
        let _ = fs::rename(&path, path.with_extension("log.1"));
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{} [{level}] {event}", chrono::Utc::now().to_rfc3339());
    }
}
pub(super) fn api(m: &str, path: &[&str], d: &Value) -> Result<Response> {
    match (m, path) {
        ("POST", ["settings"]) => {
            let mut next = settings();
            for (key, v) in d.as_object().ok_or(INVALID)? {
                if next.get(key).is_some() && key != "advertise_ips" {
                    next[key] = v.clone();
                }
            }
            validate(&next)?;
            let mut f = tempfile::NamedTempFile::new_in(&state().dir)?;
            let path = state().dir.join("server_settings.json");
            let mut disk: Value = if path.exists() {
                serde_json::from_slice(&fs::read(&path)?).map_err(|_| INVALID)?
            } else {
                json!({})
            };
            disk.as_object_mut()
                .ok_or(INVALID)?
                .extend(next.as_object().unwrap().clone());
            f.write_all(disk.to_string().as_bytes())?;
            f.as_file().sync_all()?;
            f.persist(state().dir.join("server_settings.json"))
                .map_err(|e| e.error)?;
            let restart = settings()["discovery_enabled"] != next["discovery_enabled"];
            *state().settings.write().unwrap() = next.clone();
            if restart {
                crate::lan::api("POST", "/api/restart_discovery", &json!({}));
            }
            log("INFO", "Settings saved");
            Ok(ok(json!({"success":true,"settings":next})))
        }
        ("GET", ["logs"] | ["logs", "download"]) => {
            let download = path.len() == 2;
            let path = file();
            if path.is_symlink() {
                return Err(MISSING);
            }
            let mut bytes = vec![];
            let mut size = 0;
            if let Ok(mut f) = fs::File::open(path) {
                size = f.metadata()?.len();
                if !download {
                    f.seek(std::io::SeekFrom::Start(size.saturating_sub(1024 * 1024)))?;
                }
                f.take(8 * 1024 * 1024).read_to_end(&mut bytes)?;
            } else if download {
                return Err(MISSING);
            }
            if download {
                return Ok((
                    [
                        ("content-type", "text/plain"),
                        ("content-disposition", "attachment; filename=\"server.log\""),
                    ],
                    bytes,
                )
                    .into_response());
            }
            let n = d["lines"]
                .as_str()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(200)
                .clamp(1, 2000);
            let level = rank(&d["level"].as_str().unwrap_or("").to_uppercase());
            let text = String::from_utf8_lossy(&bytes);
            let mut lines: Vec<_> = text
                .lines()
                .rev()
                .filter(|s| rank(s.split(['[', ']']).nth(1).unwrap_or("")) >= level)
                .take(n)
                .collect();
            lines.reverse();
            Ok(ok(json!({"lines":lines,"file":"server.log","size":size})))
        }
        _ => Err(MISSING),
    }
}
pub fn info(ctx: &mut Value, root: &Path) {
    let total = fs2::total_space(root).unwrap_or(0);
    let free = fs2::available_space(root).unwrap_or(0);
    let used = total.saturating_sub(free);
    let size = |n| format!("{:.1} GiB", n as f64 / 1073741824.);
    ctx["storage"] = json!({"used":size(used),"total":size(total),"free":size(free),"percent":used*100/total.max(1)});
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    system.refresh_cpu_usage();
    ctx["system"] = json!({"python_version":env!("CARGO_PKG_VERSION"),"uptime":format!("{}h",sysinfo::System::uptime()/3600),"memory_usage":system.used_memory()*100/system.total_memory().max(1),"cpu_usage":system.global_cpu_usage().round(),"cpu_temp":fs::read_to_string("/sys/class/thermal/thermal_zone0/temp").ok().and_then(|s|s.trim().parse::<i64>().ok()).map(|x|x/1000)});
    let ip = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|x| !x.is_loopback() && x.ip().is_ipv4())
        .map(|x| x.ip().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    ctx["network"] =
        json!({"hostname":sysinfo::System::host_name(),"ip":ip,"connection_type":"Ethernet/WiFi"});
    let (_, status) = crate::lan::api("GET", "/api/discovery/status", &json!({}));
    ctx["discovery"] = json!({"service_name":ctx["server_name"],"service_type":"_photoframe._tcp.local.","port":status["port"],"properties":status});
    ctx["current_timezone"] = ctx["timezone"].clone();
}
