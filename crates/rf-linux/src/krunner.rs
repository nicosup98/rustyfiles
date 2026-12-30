//! KRunner D-Bus plugin (`org.kde.krunner1`) for KDE Plasma.
//!
//! When installed (or forced with `RUSTYFILES_DBUS_KRUNNER`), exposes bookmarked places
//! (`user-places.xbel`), known user folders, and recent files to KRunner (`Alt+Space`).
//! Runs on a dedicated background thread using [`crate::dbus::SessionBus`].

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use crate::dbus::{
    FLAG_NO_REPLY_EXPECTED, MSG_METHOD_CALL, MSG_SIGNAL, Message, Reader, SessionBus, Writer,
    read_message,
};

pub const BUS_NAME: &str = "org.rustyfiles.krunner";
pub const OBJECT_PATH: &str = "/rustyfiles";
pub const INTERFACE: &str = "org.kde.krunner1";
pub const PLUGIN_FILE: &str = "rustyfiles.desktop";
pub const SERVICE_FILE: &str = "org.rustyfiles.krunner.service";

const NAME_FLAG_ALLOW_REPLACEMENT: u32 = 0x1;
const NAME_FLAG_REPLACE_EXISTING: u32 = 0x2;
const NAME_FLAG_DO_NOT_QUEUE: u32 = 0x4;

const INTROSPECT_XML: &str = concat!(
    "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\"\n",
    " \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n",
    "<node name=\"/rustyfiles\">\n",
    "  <interface name=\"org.kde.krunner1\">\n",
    "    <method name=\"Match\">\n",
    "      <arg type=\"s\" name=\"query\" direction=\"in\"/>\n",
    "      <arg type=\"a(sssida{sv})\" name=\"matches\" direction=\"out\"/>\n",
    "    </method>\n",
    "    <method name=\"Run\">\n",
    "      <arg type=\"s\" name=\"matchId\" direction=\"in\"/>\n",
    "      <arg type=\"s\" name=\"actionId\" direction=\"in\"/>\n",
    "    </method>\n",
    "    <method name=\"Actions\">\n",
    "      <arg type=\"a(sss)\" name=\"matches\" direction=\"out\"/>\n",
    "    </method>\n",
    "  </interface>\n",
    "  <interface name=\"org.freedesktop.DBus.Peer\">\n",
    "    <method name=\"Ping\"/>\n",
    "    <method name=\"GetMachineId\">\n",
    "      <arg type=\"s\" name=\"machine_uuid\" direction=\"out\"/>\n",
    "    </method>\n",
    "  </interface>\n",
    "  <interface name=\"org.freedesktop.DBus.Introspectable\">\n",
    "    <method name=\"Introspect\">\n",
    "      <arg type=\"s\" name=\"xml_data\" direction=\"out\"/>\n",
    "    </method>\n",
    "  </interface>\n",
    "</node>\n",
);

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KRunnerMatch {
    pub id: String,
    pub text: String,
    pub icon: String,
    pub category: i32,
    pub relevance: f64,
    pub subtext: String,
}

type OpenHandler = Arc<dyn Fn(PathBuf) + Send + Sync>;

pub fn plugin_desktop_text() -> String {
    format!(
        "[Desktop Entry]\n\
Name=RustyFiles\n\
Comment=Search RustyFiles places and recent items\n\
Icon=rustyfiles\n\
Type=Service\n\
X-KDE-ServiceTypes=Plasma/Runner\n\
X-KDE-PluginInfo-Name=rustyfiles\n\
X-KDE-PluginInfo-EnabledByDefault=true\n\
X-Plasma-API=DBus\n\
X-Plasma-DBusRunner-Service={BUS_NAME}\n\
X-Plasma-DBusRunner-Path={OBJECT_PATH}\n\
X-Plasma-Runner-Min-Letter-Count=2\n"
    )
}

pub fn service_text(exe: &str) -> String {
    let cmd = if exe.bytes().any(|b| b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'\\')) {
        let escaped = exe.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\" --no-window")
    } else {
        format!("{exe} --no-window")
    };
    format!("[D-BUS Service]\nName={BUS_NAME}\nExec={cmd}\n")
}

fn plugin_path() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("krunner").join("dbusplugins").join(PLUGIN_FILE))
}

fn service_path() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("dbus-1").join("services").join(SERVICE_FILE))
}

pub fn install(exe: &str) -> io::Result<()> {
    if let Some(p) = plugin_path() {
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(p, plugin_desktop_text())?;
    }
    if let Some(p) = service_path() {
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(p, service_text(exe))?;
    }
    Ok(())
}

pub fn remove() {
    if let Some(p) = plugin_path() {
        let _ = std::fs::remove_file(p);
    }
    if let Some(p) = service_path() {
        let _ = std::fs::remove_file(p);
    }
}

pub fn should_serve() -> bool {
    if std::env::var_os("RUSTYFILES_DBUS_KRUNNER").is_some() {
        return true;
    }
    plugin_path().is_some_and(|p| p.is_file())
}

static STARTED: OnceLock<Mutex<bool>> = OnceLock::new();

pub fn start(on_open: impl Fn(PathBuf) + Send + Sync + 'static) {
    if !should_serve() {
        return;
    }
    let lock = STARTED.get_or_init(|| Mutex::new(false));
    let mut running = lock.lock().unwrap_or_else(|e| e.into_inner());
    if *running {
        return;
    }
    *running = true;
    drop(running);
    let handler: OpenHandler = Arc::new(on_open);
    let spawned = std::thread::Builder::new().name("rf-krunner".into()).spawn(move || {
        serve_thread(handler);
        if let Some(lock) = STARTED.get() {
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = false;
        }
    });
    if spawned.is_err()
        && let Some(lock) = STARTED.get()
    {
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = false;
    }
}

fn serve_thread(handler: OpenHandler) {
    let mut bus = match SessionBus::connect() {
        Ok(b) => b,
        Err(e) => {
            log::debug!("krunner: session bus unavailable ({e})");
            return;
        }
    };
    let flags = NAME_FLAG_ALLOW_REPLACEMENT | NAME_FLAG_REPLACE_EXISTING | NAME_FLAG_DO_NOT_QUEUE;
    match bus.request_name(BUS_NAME, flags) {
        Ok(1 | 4) => log::info!("krunner: serving {INTERFACE} as {BUS_NAME}"),
        Ok(code) => {
            log::info!("krunner: could not claim {BUS_NAME} (reply={code})");
            return;
        }
        Err(e) => {
            log::debug!("krunner: RequestName failed ({e})");
            return;
        }
    }
    // SessionBus::handshake sets a 3 s read timeout for startup calls; clear it so the
    // KRunner listener stays connected indefinitely while waiting for queries.
    let _ = bus.stream.set_read_timeout(None);
    while let Some(msg) = bus.pending.pop_front() {
        if !handle_message(&mut bus, &msg, &*handler) {
            return;
        }
    }
    loop {
        let msg = match read_message(&mut bus.stream) {
            Ok(m) => m,
            Err(_) => break,
        };
        if !handle_message(&mut bus, &msg, &*handler) {
            break;
        }
    }
}

pub(crate) fn match_candidates(query: &str, candidates: &[(String, PathBuf, bool)], limit: usize) -> Vec<KRunnerMatch> {
    let q = query.trim().to_lowercase();
    if q.len() < 2 || limit == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (title, path, is_dir) in candidates {
        let lower = title.to_lowercase();
        let relevance = if lower == q {
            1.0
        } else if lower.starts_with(&q) {
            0.85
        } else if lower.contains(&q) {
            0.6
        } else {
            continue;
        };
        let icon = if *is_dir { "folder" } else { "text-x-generic" }.to_string();
        out.push(KRunnerMatch {
            id: path.to_string_lossy().into_owned(),
            text: title.clone(),
            icon,
            category: 100, // ExactMatch / Helper
            relevance,
            subtext: path.to_string_lossy().into_owned(),
        });
    }
    out.sort_by(|a, b| b.relevance.partial_cmp(&a.relevance).unwrap_or(std::cmp::Ordering::Equal));
    out.truncate(limit);
    out
}

fn collect_candidates() -> Vec<(String, PathBuf, bool)> {
    let mut items = Vec::new();
    for p in crate::places_xbel::load() {
        items.push((p.title, p.path, true));
    }
    for (path, _ts) in crate::recent::items(40) {
        if let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
            let is_dir = path.is_dir();
            items.push((name, path, is_dir));
        }
    }
    items
}

pub(crate) fn encode_matches(matches: &[KRunnerMatch]) -> Vec<u8> {
    let mut w = Writer::new();
    w.array(8, |w| {
        for m in matches {
            w.pad(8);
            w.string(&m.id);
            w.string(&m.text);
            w.string(&m.icon);
            w.i32(m.category);
            w.f64(m.relevance);
            w.array(8, |w| {
                w.pad(8);
                w.string("subtext");
                w.signature("s");
                w.string(&m.subtext);
            });
        }
    });
    w.into_bytes()
}

pub(crate) fn handle_message(bus: &mut SessionBus, msg: &Message, on_open: &dyn Fn(PathBuf)) -> bool {
    if msg.msg_type == MSG_SIGNAL
        && msg.interface.as_deref() == Some("org.freedesktop.DBus")
        && msg.member.as_deref() == Some("NameLost")
    {
        let mut r = Reader::new(&msg.body, msg.le);
        if r.string() == Some(BUS_NAME) {
            log::info!("krunner: lost {BUS_NAME}");
            return false;
        }
        return true;
    }
    if msg.msg_type != MSG_METHOD_CALL {
        return true;
    }
    let needs_reply = msg.flags & FLAG_NO_REPLY_EXPECTED == 0;
    let dest = msg.sender.as_deref();
    let path = msg.path.as_deref().unwrap_or("");
    let iface = msg.interface.as_deref();
    let member = msg.member.as_deref().unwrap_or("");
    match (iface, member) {
        (Some(INTERFACE) | None, "Match") if path == OBJECT_PATH => {
            let mut r = Reader::new(&msg.body, msg.le);
            let Some(query) = r.string() else {
                if needs_reply {
                    let _ = bus.send_error(msg.serial, dest, "org.freedesktop.DBus.Error.InvalidArgs", "expected (s)");
                }
                return true;
            };
            let matches = match_candidates(query, &collect_candidates(), 8);
            if needs_reply {
                let body = encode_matches(&matches);
                let _ = bus.send_reply(msg.serial, dest, Some("a(sssida{sv})"), &body);
            }
        }
        (Some(INTERFACE) | None, "Run") if path == OBJECT_PATH => {
            let mut r = Reader::new(&msg.body, msg.le);
            let Some(match_id) = r.string() else {
                if needs_reply {
                    let _ = bus.send_error(msg.serial, dest, "org.freedesktop.DBus.Error.InvalidArgs", "expected (ss)");
                }
                return true;
            };
            if needs_reply {
                let _ = bus.send_reply(msg.serial, dest, None, &[]);
            }
            let p = PathBuf::from(match_id);
            if p.is_absolute() {
                on_open(p);
            }
        }
        (Some(INTERFACE) | None, "Actions") if path == OBJECT_PATH => {
            if needs_reply {
                let mut w = Writer::new();
                w.array(8, |_| {});
                let _ = bus.send_reply(msg.serial, dest, Some("a(sss)"), &w.into_bytes());
            }
        }
        (Some("org.freedesktop.DBus.Peer") | None, "Ping") => {
            if needs_reply {
                let _ = bus.send_reply(msg.serial, dest, None, &[]);
            }
        }
        (Some("org.freedesktop.DBus.Peer") | None, "GetMachineId") => {
            if needs_reply {
                let id = std::fs::read_to_string("/etc/machine-id")
                    .or_else(|_| std::fs::read_to_string("/var/lib/dbus/machine-id"))
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                let mut bw = Writer::new();
                bw.string(&id);
                let _ = bus.send_reply(msg.serial, dest, Some("s"), &bw.into_bytes());
            }
        }
        (Some("org.freedesktop.DBus.Introspectable") | None, "Introspect") => {
            if needs_reply {
                let xml = match path {
                    "/" => "<node><node name=\"rustyfiles\"/></node>",
                    OBJECT_PATH => INTROSPECT_XML,
                    _ => "<node/>",
                };
                let mut bw = Writer::new();
                bw.string(xml);
                let _ = bus.send_reply(msg.serial, dest, Some("s"), &bw.into_bytes());
            }
        }
        _ => {
            if needs_reply {
                let _ = bus.send_error(
                    msg.serial,
                    dest,
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    &format!("unknown method {member}"),
                );
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn krunner_ranks_exact_prefix_and_substring_matches() {
        let candidates = vec![
            ("My Projects".into(), PathBuf::from("/home/u/My Projects"), true),
            ("Projects".into(), PathBuf::from("/home/u/Projects"), true),
            ("Project Notes".into(), PathBuf::from("/home/u/Project Notes"), true),
            ("Unrelated".into(), PathBuf::from("/home/u/Unrelated"), false),
        ];
        let hits = match_candidates("projects", &candidates, 5);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].text, "Projects");
        assert_eq!(hits[1].text, "My Projects");
        assert!(match_candidates("p", &candidates, 5).is_empty());

        let encoded = encode_matches(&hits);
        assert!(!encoded.is_empty());
    }

    #[test]
    fn plugin_desktop_and_service_text_name_bus_and_path() {
        let desktop = plugin_desktop_text();
        assert!(desktop.contains(&format!("X-Plasma-DBusRunner-Service={BUS_NAME}")));
        assert!(desktop.contains(&format!("X-Plasma-DBusRunner-Path={OBJECT_PATH}")));
        let svc = service_text("/usr/bin/rustyfiles");
        assert!(svc.contains("Exec=/usr/bin/rustyfiles --no-window"));
    }
}
