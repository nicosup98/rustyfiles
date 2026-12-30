//! `xdg-desktop-portal` FileChooser backend (`org.freedesktop.impl.portal.FileChooser`).
//!
//! Opt-in replacement for the desktop's Open/Save dialog on Wayland/Flatpak/browsers/Qt/GTK apps
//! without injecting a shared library into other processes. Uses the existing zero-dependency
//! D-Bus session bus client in [`crate::dbus`].

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::dbus::{
    FLAG_NO_REPLY_EXPECTED, MSG_METHOD_CALL, MSG_SIGNAL, Message, Reader, SessionBus, Writer,
    read_message,
};

pub const BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.rustyfiles";
pub const OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";
pub const INTERFACE: &str = "org.freedesktop.impl.portal.FileChooser";
pub const PORTAL_FILE: &str = "rustyfiles.portal";
pub const SERVICE_FILE: &str = "org.freedesktop.impl.portal.desktop.rustyfiles.service";

const NAME_FLAG_ALLOW_REPLACEMENT: u32 = 0x1;
const NAME_FLAG_REPLACE_EXISTING: u32 = 0x2;
const NAME_FLAG_DO_NOT_QUEUE: u32 = 0x4;

const INTROSPECT_XML: &str = concat!(
    "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\"\n",
    " \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n",
    "<node name=\"/org/freedesktop/portal/desktop\">\n",
    "  <interface name=\"org.freedesktop.impl.portal.FileChooser\">\n",
    "    <method name=\"OpenFile\">\n",
    "      <arg type=\"o\" name=\"handle\" direction=\"in\"/>\n",
    "      <arg type=\"s\" name=\"app_id\" direction=\"in\"/>\n",
    "      <arg type=\"s\" name=\"parent_window\" direction=\"in\"/>\n",
    "      <arg type=\"s\" name=\"title\" direction=\"in\"/>\n",
    "      <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n",
    "      <arg type=\"u\" name=\"response\" direction=\"out\"/>\n",
    "      <arg type=\"a{sv}\" name=\"results\" direction=\"out\"/>\n",
    "    </method>\n",
    "    <method name=\"SaveFile\">\n",
    "      <arg type=\"o\" name=\"handle\" direction=\"in\"/>\n",
    "      <arg type=\"s\" name=\"app_id\" direction=\"in\"/>\n",
    "      <arg type=\"s\" name=\"parent_window\" direction=\"in\"/>\n",
    "      <arg type=\"s\" name=\"title\" direction=\"in\"/>\n",
    "      <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n",
    "      <arg type=\"u\" name=\"response\" direction=\"out\"/>\n",
    "      <arg type=\"a{sv}\" name=\"results\" direction=\"out\"/>\n",
    "    </method>\n",
    "    <method name=\"SaveFiles\">\n",
    "      <arg type=\"o\" name=\"handle\" direction=\"in\"/>\n",
    "      <arg type=\"s\" name=\"app_id\" direction=\"in\"/>\n",
    "      <arg type=\"s\" name=\"parent_window\" direction=\"in\"/>\n",
    "      <arg type=\"s\" name=\"title\" direction=\"in\"/>\n",
    "      <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n",
    "      <arg type=\"u\" name=\"response\" direction=\"out\"/>\n",
    "      <arg type=\"a{sv}\" name=\"results\" direction=\"out\"/>\n",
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    OpenFile,
    SaveFile,
    SaveFiles,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileChooserRequest {
    pub handle: String,
    pub app_id: String,
    pub parent_window: String,
    pub title: String,
    pub directory: bool,
    pub multiple: bool,
    pub current_name: Option<String>,
    pub current_folder: Option<PathBuf>,
}

/// Content of `~/.local/share/xdg-desktop-portal/portals/rustyfiles.portal`.
pub fn portal_file_text() -> String {
    format!(
        "[portal]\nDBusName={BUS_NAME}\nInterfaces={INTERFACE};\nUseIn=KDE;GNOME;wlroots;Hyprland;sway;\n"
    )
}

/// D-Bus activation service file installed in `~/.local/share/dbus-1/services/`.
pub fn service_text(exe: &str) -> String {
    let cmd = if exe.bytes().any(|b| b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'\\')) {
        let escaped = exe.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\" --no-window")
    } else {
        format!("{exe} --no-window")
    };
    format!("[D-BUS Service]\nName={BUS_NAME}\nExec={cmd}\n")
}

fn portal_path() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("xdg-desktop-portal").join("portals").join(PORTAL_FILE))
}

fn service_path() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("dbus-1").join("services").join(SERVICE_FILE))
}

pub fn install(exe: &str) -> io::Result<()> {
    if let Some(p) = portal_path() {
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(p, portal_file_text())?;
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
    if let Some(p) = portal_path() {
        let _ = std::fs::remove_file(p);
    }
    if let Some(p) = service_path() {
        let _ = std::fs::remove_file(p);
    }
}

pub fn should_serve() -> bool {
    if std::env::var_os("RUSTYFILES_DBUS_PORTAL").is_some() {
        return true;
    }
    portal_path().is_some_and(|p| p.is_file())
}

static STARTED: OnceLock<Mutex<bool>> = OnceLock::new();

/// Starts the background `org.freedesktop.impl.portal.FileChooser` D-Bus listener when enabled
/// (`RUSTYFILES_DBUS_PORTAL` set or `rustyfiles.portal` installed).
pub fn start() {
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
    let spawned = std::thread::Builder::new().name("rf-portal-chooser".into()).spawn(|| {
        serve_thread();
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

fn serve_thread() {
    let mut bus = match SessionBus::connect() {
        Ok(b) => b,
        Err(e) => {
            log::debug!("portal: session bus unavailable ({e})");
            return;
        }
    };
    let flags = NAME_FLAG_ALLOW_REPLACEMENT | NAME_FLAG_REPLACE_EXISTING | NAME_FLAG_DO_NOT_QUEUE;
    match bus.request_name(BUS_NAME, flags) {
        Ok(1 | 4) => log::info!("portal: serving {INTERFACE} as {BUS_NAME}"),
        Ok(code) => {
            log::info!("portal: could not claim {BUS_NAME} (reply={code})");
            return;
        }
        Err(e) => {
            log::debug!("portal: RequestName failed ({e})");
            return;
        }
    }
    // SessionBus::handshake sets a 3 s read timeout for startup calls; clear it so the
    // portal listener stays connected indefinitely while waiting for requests.
    let _ = bus.stream.set_read_timeout(None);
    while let Some(msg) = bus.pending.pop_front() {
        if !handle_message(&mut bus, &msg, &default_pick) {
            return;
        }
    }
    loop {
        let msg = match read_message(&mut bus.stream) {
            Ok(m) => m,
            Err(_) => break,
        };
        if !handle_message(&mut bus, &msg, &default_pick) {
            break;
        }
    }
}

fn default_pick(kind: Kind, req: &FileChooserRequest) -> Option<Vec<PathBuf>> {
    let title = if req.title.is_empty() { "RustyFiles" } else { req.title.as_str() };
    let pick_kind = match kind {
        Kind::OpenFile if req.directory => crate::dialogs::Pick::Folder,
        Kind::OpenFile => crate::dialogs::Pick::File { filters: &[] },
        Kind::SaveFile => crate::dialogs::Pick::Save {
            filters: &[],
            default_name: req.current_name.as_deref().unwrap_or(""),
        },
        Kind::SaveFiles => crate::dialogs::Pick::Folder,
    };
    crate::dialogs::pick(0, title, pick_kind).map(|p| vec![p])
}

pub(crate) fn handle_message(
    bus: &mut SessionBus,
    msg: &Message,
    picker: &dyn Fn(Kind, &FileChooserRequest) -> Option<Vec<PathBuf>>,
) -> bool {
    if msg.msg_type == MSG_SIGNAL
        && msg.interface.as_deref() == Some("org.freedesktop.DBus")
        && msg.member.as_deref() == Some("NameLost")
    {
        let mut r = Reader::new(&msg.body, msg.le);
        if r.string() == Some(BUS_NAME) {
            log::info!("portal: lost {BUS_NAME}");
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
        (Some(INTERFACE) | None, "OpenFile" | "SaveFile" | "SaveFiles") if path == OBJECT_PATH => {
            let kind = match member {
                "OpenFile" => Kind::OpenFile,
                "SaveFile" => Kind::SaveFile,
                _ => Kind::SaveFiles,
            };
            let Some(req) = decode_request(&msg.body, msg.le) else {
                if needs_reply {
                    let _ = bus.send_error(
                        msg.serial,
                        dest,
                        "org.freedesktop.DBus.Error.InvalidArgs",
                        "expected (osssa{sv})",
                    );
                }
                return true;
            };
            let body = match picker(kind, &req) {
                Some(paths) if !paths.is_empty() => encode_response(0, &paths),
                _ => encode_response(1, &[]),
            };
            if needs_reply {
                let _ = bus.send_reply(msg.serial, dest, Some("ua{sv}"), &body);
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
                    "/" => "<node><node name=\"org\"/></node>",
                    "/org" => "<node><node name=\"freedesktop\"/></node>",
                    "/org/freedesktop" => "<node><node name=\"portal\"/></node>",
                    "/org/freedesktop/portal" => "<node><node name=\"desktop\"/></node>",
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

pub(crate) fn decode_request(body: &[u8], le: bool) -> Option<FileChooserRequest> {
    let mut r = Reader::new(body, le);
    let handle = r.string()?.to_string();
    let app_id = r.string()?.to_string();
    let parent_window = r.string()?.to_string();
    let title = r.string()?.to_string();
    let mut req = FileChooserRequest {
        handle,
        app_id,
        parent_window,
        title,
        ..Default::default()
    };
    // Parse the `a{sv}` options dictionary best-effort; stop gracefully on unknown complex types.
    let byte_len = r.u32()? as usize;
    r.pad(8)?;
    let start = body.len().saturating_sub(0);
    let _ = start;
    let end = (r.pos_unchecked()).checked_add(byte_len)?;
    let slice = body.get(..end.min(body.len()))?;
    let mut dr = Reader::new(slice, le);
    // Advance dr to the same offset as r.
    dr.skip_to(r.pos_unchecked());
    while dr.pos_unchecked() < end && dr.pos_unchecked() < slice.len() {
        if dr.pad(8).is_none() || dr.pos_unchecked() >= end {
            break;
        }
        let Some(key) = dr.string() else { break };
        let Some(sig) = dr.signature() else { break };
        match (key, sig) {
            ("directory", "b") => {
                if let Some(v) = dr.boolean() {
                    req.directory = v;
                }
            }
            ("multiple", "b") => {
                if let Some(v) = dr.boolean() {
                    req.multiple = v;
                }
            }
            ("current_name", "s") => {
                if let Some(v) = dr.string() {
                    req.current_name = Some(v.to_string());
                }
            }
            ("current_folder", "ay") => {
                if let Some(bytes) = dr.byte_array() {
                    let trimmed = bytes.strip_suffix(&[0]).unwrap_or(bytes);
                    if !trimmed.is_empty() {
                        use std::os::unix::ffi::OsStrExt;
                        let p = PathBuf::from(std::ffi::OsStr::from_bytes(trimmed));
                        if p.is_absolute() {
                            req.current_folder = Some(p);
                        }
                    }
                }
            }
            (_, "b") => {
                if dr.boolean().is_none() {
                    break;
                }
            }
            (_, "s" | "o") => {
                if dr.string().is_none() {
                    break;
                }
            }
            (_, "u" | "i") => {
                if dr.u32().is_none() {
                    break;
                }
            }
            (_, "ay") => {
                if dr.byte_array().is_none() {
                    break;
                }
            }
            (_, "as") => {
                if dr.string_array().is_none() {
                    break;
                }
            }
            _ => break,
        }
    }
    Some(req)
}

pub(crate) fn encode_response(code: u32, paths: &[PathBuf]) -> Vec<u8> {
    let mut w = Writer::new();
    w.u32(code);
    w.array(8, |w| {
        if !paths.is_empty() {
            w.pad(8);
            w.string("uris");
            w.signature("as");
            w.array(4, |w| {
                for p in paths {
                    w.string(&crate::clipboard::path_to_file_uri(p));
                }
            });
        }
    });
    w.into_bytes()
}

/// Convenience helper for callers that just want the `.portal` path for a given XDG data dir.
pub fn portal_path_in(data_dir: &Path) -> PathBuf {
    data_dir.join("xdg-desktop-portal").join("portals").join(PORTAL_FILE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_and_service_files_name_the_right_bus_and_interface() {
        let portal = portal_file_text();
        assert!(portal.contains(&format!("DBusName={BUS_NAME}")));
        assert!(portal.contains(&format!("Interfaces={INTERFACE};")));
        let svc = service_text("/home/u/My Apps/rustyfiles");
        assert!(svc.contains(&format!("Name={BUS_NAME}")));
        assert!(svc.contains("Exec=\"/home/u/My Apps/rustyfiles\" --no-window"));
    }

    #[test]
    fn request_options_and_response_uris_round_trip() {
        let mut bw = Writer::new();
        bw.string("/org/freedesktop/portal/desktop/request/1/t");
        bw.string("org.mozilla.firefox");
        bw.string("wayland:abc");
        bw.string("Open folder");
        bw.array(8, |w| {
            w.pad(8);
            w.string("directory");
            w.signature("b");
            w.boolean(true);
            w.pad(8);
            w.string("multiple");
            w.signature("b");
            w.boolean(true);
            w.pad(8);
            w.string("current_name");
            w.signature("s");
            w.string("report.pdf");
            w.pad(8);
            w.string("current_folder");
            w.signature("ay");
            w.bytes(b"/tmp/docs\0");
        });
        let req = decode_request(&bw.into_bytes(), true).unwrap();
        assert_eq!(req.app_id, "org.mozilla.firefox");
        assert_eq!(req.title, "Open folder");
        assert!(req.directory);
        assert!(req.multiple);
        assert_eq!(req.current_name.as_deref(), Some("report.pdf"));
        assert_eq!(req.current_folder, Some(PathBuf::from("/tmp/docs")));

        let resp = encode_response(0, &[PathBuf::from("/tmp/my doc.pdf")]);
        let mut r = Reader::new(&resp, true);
        assert_eq!(r.u32(), Some(0));
        let _dict_len = r.u32().unwrap();
        r.pad(8).unwrap();
        assert_eq!(r.string(), Some("uris"));
        assert_eq!(r.signature(), Some("as"));
        assert_eq!(r.string_array(), Some(vec!["file:///tmp/my%20doc.pdf".to_string()]));
    }
}
