//! Announce the server and browse for frame records on the same service.
use mdns_sd::{DaemonEvent, Receiver, ServiceDaemon, ServiceEvent, ServiceInfo};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    net::{IpAddr, Ipv4Addr},
    path::Path,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

const SERVICE: &str = "_photoframe._tcp.local.";

pub(super) fn identity(config: &Path) -> io::Result<String> {
    let target = config.join(".server_id");
    match fs::read_to_string(&target) {
        Ok(id) => {
            let id = id.trim();
            if id.is_empty()
                || id.len() > 45
                || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid discovery identity",
                ));
            }
            Ok(id.into())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let id = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
            let mut temp = tempfile::NamedTempFile::new_in(config)?;
            temp.write_all(id.as_bytes())?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(target)?;
            eprintln!("Generated a new LAN discovery ID in the configuration directory");
            Ok(id)
        }
        Err(e) => Err(e),
    }
}

pub(super) fn addresses(
    config: &Value,
    interfaces: impl FnOnce() -> Vec<(String, Ipv4Addr)>,
) -> String {
    let mut ips = Vec::new();
    let raw = match config.as_str() {
        Some(s) => s.replace(',', " "),
        None => config
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
    };
    for ip in raw
        .split_whitespace()
        .filter_map(|s| s.parse::<Ipv4Addr>().ok())
    {
        if !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    if ips.is_empty() {
        let mut fallback = vec![];
        for (name, ip) in interfaces() {
            if ip.is_loopback() || ip.is_unspecified() {
                continue;
            }
            let virtual_iface = [
                "docker",
                "br-",
                "veth",
                "virbr",
                "vmnet",
                "vboxnet",
                "tun",
                "tap",
                "utun",
                "wg",
                "zt",
                "tailscale",
                "lo",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix));
            let list = if virtual_iface {
                &mut fallback
            } else {
                &mut ips
            };
            if !list.contains(&ip) {
                list.push(ip);
            }
        }
        if ips.is_empty() {
            ips = fallback;
        }
    }
    ips.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn interfaces() -> Vec<(String, Ipv4Addr)> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|iface| {
            let IpAddr::V4(ip) = iface.ip() else {
                return None;
            };
            Some((iface.name, ip))
        })
        .collect()
}

pub(super) fn record(id: &str, port: u16, ips: &str) -> mdns_sd::Result<ServiceInfo> {
    let txt = [
        ("version", "1.0"),
        ("server_type", "photo_frame"),
        ("server_id", id),
        ("server_ip", ips.split(',').next().unwrap_or("")),
        ("server_ips", ips),
        ("server_port", &port.to_string()),
    ];
    // mdns-sd probes for name conflicts and automatically appends a suffix.
    ServiceInfo::new(
        SERVICE,
        &format!("PhotoFrame-Server-{id}"),
        &format!("photoframe-server-{id}.local."),
        ips,
        port,
        &txt[..],
    )
}

#[derive(Default)]
pub(super) struct Frames(BTreeMap<String, (String, Value)>);
impl Frames {
    pub(super) fn event(&mut self, event: ServiceEvent) {
        match event {
            ServiceEvent::ServiceRemoved(_, name) => self.0.retain(|_, (n, _)| n != &name),
            ServiceEvent::ServiceResolved(info) => {
                let Some(id) = info.get_property_val_str("device_id") else {
                    return;
                };
                if id.is_empty() || info.get_property_val_str("server_type") == Some("photo_frame")
                {
                    return;
                }
                let ip = info
                    .get_addresses_v4()
                    .into_iter()
                    .min()
                    .map(|i| i.to_string())
                    .unwrap_or_default();
                let props = info.get_properties().clone().into_property_map_str();
                let seen = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                self.0.insert(
                    id.into(),
                    (
                        info.get_fullname().into(),
                        json!({
                            "device_id":id,"hostname":info.get_hostname(),"port":info.get_port(),
                            "last_seen":seen,"status":"online","ip":ip,"properties":props
                        }),
                    ),
                );
            }
            _ => (),
        }
    }
    pub(super) fn list(&self) -> Value {
        Value::Array(self.0.values().map(|(_, v)| v.clone()).collect())
    }
}

struct Advertisement {
    daemon: ServiceDaemon,
    name: String,
    browser: Receiver<ServiceEvent>,
    monitor: Receiver<DaemonEvent>,
    ips: String,
    last: Instant,
}

impl Advertisement {
    fn new(id: &str, port: u16, ips: String) -> mdns_sd::Result<Self> {
        let info = record(id, port, &ips)?;
        let name = info.get_fullname().into();
        let daemon = ServiceDaemon::new()?;
        let setup = || {
            let monitor = daemon.monitor()?;
            let browser = daemon.browse(SERVICE)?;
            daemon.register(info)?;
            Ok((browser, monitor))
        };
        match setup() {
            Ok((browser, monitor)) => Ok(Self {
                daemon,
                name,
                browser,
                monitor,
                ips,
                last: Instant::now(),
            }),
            Err(e) => {
                let _ = daemon.shutdown();
                Err(e)
            }
        }
    }
    fn events(&self, state: &mut State) -> bool {
        for event in self.browser.try_iter().take(128) {
            state.frames.event(event);
        }
        for event in self.monitor.try_iter() {
            match event {
                DaemonEvent::Announce(..) => state.announced = true,
                DaemonEvent::Error(_) => return false,
                _ => (),
            }
        }
        !self.browser.is_disconnected()
            && !self.monitor.is_disconnected()
            && (state.announced || self.last.elapsed() < Duration::from_secs(15))
    }
}
impl Drop for Advertisement {
    fn drop(&mut self) {
        let timeout = Duration::from_secs(1);
        if let Ok(done) = self.daemon.unregister(&self.name) {
            let _ = done.recv_timeout(timeout);
        }
        if let Ok(done) = self.daemon.shutdown() {
            let _ = done.recv_timeout(timeout);
        }
    }
}

#[derive(Default)]
struct State {
    ips: Option<String>,
    announced: bool,
    frames: Frames,
}
pub(super) struct Discovery {
    state: Arc<Mutex<State>>,
    stop: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
    port: u16,
}

impl Discovery {
    pub(super) fn start(config: &Path, port: u16, overrides: &Value) -> Result<Self, String> {
        let id = identity(config).map_err(|_| "Cannot initialize discovery ID")?;
        let overrides = overrides.clone();
        let ips = addresses(&overrides, interfaces);
        let mut ad = if ips.is_empty() {
            None
        } else {
            Advertisement::new(&id, port, ips).ok()
        };
        let state = Arc::new(Mutex::new(State {
            ips: ad.as_ref().map(|a| a.ips.clone()),
            ..State::default()
        }));
        let shared = state.clone();
        let (stop, rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("pfa-discovery".into())
            .spawn(move || {
                let mut checked = Instant::now();
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Duration::from_millis(250))
                {
                    if let Some(current) = &ad {
                        let live = current.events(&mut shared.lock().unwrap());
                        if !live {
                            ad = None;
                            *shared.lock().unwrap() = State::default();
                        }
                    }
                    if checked.elapsed() < Duration::from_secs(30) {
                        continue;
                    }
                    checked = Instant::now();
                    let ips = addresses(&overrides, interfaces);
                    if ips.is_empty() {
                        drop(ad.take());
                        *shared.lock().unwrap() = State::default();
                        continue;
                    }
                    if let Some(current) = &mut ad
                        && current.ips == ips
                    {
                        if current.last.elapsed() < Duration::from_secs(300) {
                            continue;
                        }
                        // A repeat registration refreshes TXT and A records without a goodbye.
                        if record(&id, port, &ips)
                            .and_then(|r| current.daemon.register(r))
                            .is_ok()
                        {
                            current.last = Instant::now();
                            continue;
                        }
                    }
                    drop(ad.take());
                    ad = Advertisement::new(&id, port, ips).ok();
                    *shared.lock().unwrap() = State {
                        ips: ad.as_ref().map(|a| a.ips.clone()),
                        ..State::default()
                    };
                }
            })
            .map_err(|_| "Cannot start discovery worker")?;
        Ok(Self {
            state,
            stop,
            worker: Some(worker),
            port,
        })
    }
    pub(super) fn registered(&self) -> bool {
        self.state.lock().unwrap().ips.is_some()
    }
    pub(super) fn frames(&self) -> Value {
        self.state.lock().unwrap().frames.list()
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
pub(super) fn status(service: Option<&Discovery>) -> Value {
    let running = service.is_some_and(|s| s.worker.as_ref().is_some_and(|w| !w.is_finished()));
    let advertised = service.and_then(|s| {
        let state = s.state.lock().unwrap();
        state.ips.clone().filter(|_| state.announced)
    });
    let port = service.filter(|_| advertised.is_some()).map(|s| s.port);
    json!({"discovery_enabled":service.is_some(),"running":running,"healthy":running&&advertised.is_some(),"advertised":advertised,"port":port})
}
