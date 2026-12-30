//! KDE / Dolphin KIO Service Menus (`kio/servicemenus/*.desktop`).
//!
//! Apps like KDE Connect, Ark, Kleopatra, Filelight, and Konsole install `.desktop` files
//! under `$XDG_DATA_HOME/kio/servicemenus/` and `$XDG_DATA_DIRS/kio/servicemenus/`.
//! Parsing them lets RustyFiles' right-click menu offer the same third-party actions as Dolphin.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use crate::ctxmenu::ShellItem;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServiceAction {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub exec: String,
    pub try_exec: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServiceMenu {
    pub file_id: String,
    pub submenu: Option<String>,
    pub mime_types: Vec<String>,
    pub min_urls: Option<usize>,
    pub max_urls: Option<usize>,
    pub actions: Vec<ServiceAction>,
}

struct Session {
    paths: Vec<PathBuf>,
    commands: HashMap<u32, ServiceAction>,
}

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
static SESSIONS: LazyLock<Mutex<HashMap<u64, Session>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = dirs::data_dir() {
        dirs.push(d);
    }
    let sys = crate::openwith::xdg_list("XDG_DATA_DIRS", "/usr/local/share:/usr/share");
    dirs.extend(sys.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    dirs
}

pub(crate) fn parse_service_menu(file_id: &str, text: &str, lang: &str) -> Option<ServiceMenu> {
    let name_keys = crate::openwith::name_keys(lang);
    let mut section = String::new();
    let mut declared_actions: Vec<String> = Vec::new();
    let mut mime_types: Vec<String> = Vec::new();
    let mut submenu_names = vec![String::new(); name_keys.len()];
    let mut min_urls = None;
    let mut max_urls = None;

    #[derive(Default)]
    struct RawAction {
        names: Vec<String>,
        icon: String,
        exec: String,
        try_exec: Option<String>,
    }
    let mut raw_actions: BTreeMap<String, RawAction> = BTreeMap::new();

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        if section == "Desktop Entry" {
            match k {
                "Actions" => {
                    declared_actions = v.split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
                }
                "MimeType" => {
                    mime_types = v.split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
                }
                "X-KDE-MinNumberOfUrls" => min_urls = v.parse::<usize>().ok(),
                "X-KDE-MaxNumberOfUrls" => max_urls = v.parse::<usize>().ok(),
                k if k.starts_with("X-KDE-Submenu") => {
                    let mapped = k.replacen("X-KDE-Submenu", "Name", 1);
                    if let Some(i) = name_keys.iter().position(|n| n == &mapped) {
                        submenu_names[i] = v.to_string();
                    }
                }
                _ => {}
            }
        } else if let Some(action_id) = section.strip_prefix("Desktop Action ") {
            let entry = raw_actions.entry(action_id.trim().to_string()).or_insert_with(|| RawAction {
                names: vec![String::new(); name_keys.len()],
                ..Default::default()
            });
            match k {
                k if k.starts_with("Name") => {
                    if let Some(i) = name_keys.iter().position(|n| n == k) {
                        entry.names[i] = v.to_string();
                    }
                }
                "Icon" => entry.icon = v.to_string(),
                "Exec" => entry.exec = v.to_string(),
                "TryExec" => entry.try_exec = Some(v.to_string()),
                _ => {}
            }
        }
    }

    if declared_actions.is_empty() {
        return None;
    }

    let mut actions = Vec::new();
    for id in declared_actions {
        if id == "_SEPARATOR_" {
            continue;
        }
        let Some(raw) = raw_actions.remove(&id) else { continue };
        let name = raw.names.into_iter().find(|n| !n.is_empty()).unwrap_or_default();
        if name.is_empty() || raw.exec.is_empty() {
            continue;
        }
        if let Some(t) = raw.try_exec.as_deref().filter(|t| !t.is_empty()) {
            let present = if t.contains('/') { Path::new(t).is_file() } else { crate::on_path(t) };
            if !present {
                continue;
            }
        }
        actions.push(ServiceAction { id, name, icon: raw.icon, exec: raw.exec, try_exec: raw.try_exec });
    }

    if actions.is_empty() {
        return None;
    }
    let submenu = submenu_names.into_iter().find(|n| !n.is_empty());
    Some(ServiceMenu {
        file_id: file_id.to_string(),
        submenu,
        mime_types,
        min_urls,
        max_urls,
        actions,
    })
}

fn load_menus(data: &[PathBuf], lang: &str) -> Vec<ServiceMenu> {
    let mut by_id: BTreeMap<String, Option<ServiceMenu>> = BTreeMap::new();
    for root in data {
        let dir = root.join("kio").join("servicemenus");
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "desktop") {
                continue;
            }
            let Some(id) = path.file_name().and_then(|n| n.to_str()).map(String::from) else { continue };
            if by_id.contains_key(&id) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                by_id.insert(id, None);
                continue;
            };
            by_id.insert(id.clone(), parse_service_menu(&id, &text, lang));
        }
    }
    by_id.into_values().flatten().collect()
}

fn item_mime(path: &Path) -> String {
    if path.is_dir() {
        return "inode/directory".to_string();
    }
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(crate::openwith::mime_for_ext)
        .unwrap_or_else(|| "application/octet-stream".to_string())
}

pub(crate) fn mime_matches(pattern: &str, mime: &str, is_dir: bool) -> bool {
    let p = pattern.trim();
    if p == "all/all" {
        return true;
    }
    if p == "all/allfiles" {
        return !is_dir;
    }
    if p == "inode/directory" {
        return is_dir;
    }
    if p == mime {
        return true;
    }
    if let Some(prefix) = p.strip_suffix("/*") {
        return mime.split_once('/').is_some_and(|(kind, _)| kind == prefix);
    }
    p == "application/octet-stream" && !is_dir
}

pub(crate) fn menu_applies(menu: &ServiceMenu, items: &[(bool, String)]) -> bool {
    let count = items.len();
    if count == 0 {
        return false;
    }
    if let Some(min) = menu.min_urls
        && count < min
    {
        return false;
    }
    if let Some(max) = menu.max_urls
        && count > max
    {
        return false;
    }
    if menu.mime_types.is_empty() {
        return true;
    }
    items.iter().all(|(is_dir, mime)| menu.mime_types.iter().any(|p| mime_matches(p, mime, *is_dir)))
}

pub(crate) fn expand_exec(exec: &str, paths: &[PathBuf]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let first_path = paths.first()?;
    let first_str = first_path.to_string_lossy();
    let first_uri = crate::clipboard::path_to_file_uri(first_path);
    let first_dir = if first_path.is_dir() {
        first_path.to_string_lossy().into_owned()
    } else {
        first_path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
    };

    for w in crate::openwith::split_exec(exec) {
        match w.as_str() {
            "%F" => {
                for p in paths {
                    out.push(p.to_string_lossy().into_owned());
                }
            }
            "%U" => {
                for p in paths {
                    out.push(crate::clipboard::path_to_file_uri(p));
                }
            }
            "%D" => {
                for p in paths {
                    let d = if p.is_dir() { p } else { p.parent().unwrap_or(p) };
                    out.push(d.to_string_lossy().into_owned());
                }
            }
            "%f" => out.push(first_str.clone().into_owned()),
            "%u" => out.push(first_uri.clone()),
            "%d" => out.push(first_dir.clone()),
            _ => {
                let mut word = String::new();
                let mut chars = w.chars();
                while let Some(c) = chars.next() {
                    if c != '%' {
                        word.push(c);
                        continue;
                    }
                    match chars.next() {
                        Some('f') => word.push_str(&first_str),
                        Some('u') => word.push_str(&first_uri),
                        Some('d') => word.push_str(&first_dir),
                        Some('%') => word.push('%'),
                        Some(other) => {
                            word.push('%');
                            word.push(other);
                        }
                        None => word.push('%'),
                    }
                }
                if !word.is_empty() {
                    out.push(word);
                }
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

pub(crate) fn build_for_paths(paths: &[PathBuf]) -> (u64, Vec<ShellItem>) {
    if paths.is_empty() {
        return (0, Vec::new());
    }
    let data = data_dirs();
    let lang = crate::openwith::language(|k| std::env::var(k).ok());
    let typed: Vec<(bool, String)> = paths.iter().map(|p| (p.is_dir(), item_mime(p))).collect();
    let menus = load_menus(&data, &lang);
    let mut commands = HashMap::new();
    let mut items = Vec::new();
    let mut next_id = 100u32;

    for menu in menus {
        if !menu_applies(&menu, &typed) {
            continue;
        }
        let mut children = Vec::new();
        for action in menu.actions {
            let id = next_id;
            next_id += 1;
            let icon = crate::openwith::find_icon(&action.icon, &data);
            children.push(ShellItem {
                id,
                label: action.name.clone(),
                hint: None,
                mnemonic: None,
                verb: format!("kio:{}:{}", menu.file_id, action.id),
                icon,
                enabled: true,
                checked: false,
                separator: false,
                children: Vec::new(),
                deferred: None,
            });
            commands.insert(id, action);
        }
        if let Some(submenu_title) = menu.submenu {
            items.push(ShellItem {
                id: 0,
                label: submenu_title,
                hint: None,
                mnemonic: None,
                verb: format!("kio-submenu:{}", menu.file_id),
                icon: None,
                enabled: true,
                checked: false,
                separator: false,
                children,
                deferred: None,
            });
        } else {
            items.extend(children);
        }
    }

    if items.is_empty() {
        return (0, Vec::new());
    }
    let session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
    SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).insert(
        session,
        Session {
            paths: paths.to_vec(),
            commands,
        },
    );
    (session, items)
}

pub(crate) fn invoke(session: u64, id: u32) -> anyhow::Result<Option<String>> {
    let (action, paths) = {
        let map = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(sess) = map.get(&session) else { return Ok(None) };
        let Some(action) = sess.commands.get(&id).cloned() else { return Ok(None) };
        (action, sess.paths.clone())
    };
    let argv = expand_exec(&action.exec, &paths).ok_or_else(|| anyhow::anyhow!("{}: empty Exec", action.id))?;
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| anyhow::anyhow!("{}: {e}", argv[0]))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(Some(action.id))
}

pub(crate) fn release(session: u64) {
    SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).remove(&session);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kde_service_menu_with_localization_and_submenu() {
        let text = "\
[Desktop Entry]
Type=Service
MimeType=inode/directory;
X-KDE-MaxNumberOfUrls=1
X-KDE-Submenu=Tools
X-KDE-Submenu[es]=Herramientas
Actions=filelight;_SEPARATOR_;

[Desktop Action filelight]
Name=View Disk Usage
Name[es]=Ver uso de disco
Icon=filelight
Exec=filelight %u
";
        let menu = parse_service_menu("filelight.desktop", text, "es_ES.UTF-8").unwrap();
        assert_eq!(menu.submenu.as_deref(), Some("Herramientas"));
        assert_eq!(menu.max_urls, Some(1));
        assert_eq!(menu.actions.len(), 1);
        assert_eq!(menu.actions[0].name, "Ver uso de disco");
        assert!(menu_applies(&menu, &[(true, "inode/directory".into())]));
        assert!(!menu_applies(&menu, &[(false, "text/plain".into())]));
        assert!(!menu_applies(&menu, &[(true, "inode/directory".into()), (true, "inode/directory".into())]));
    }

    #[test]
    fn mime_matching_and_exec_expansion_work() {
        assert!(mime_matches("all/all", "image/png", false));
        assert!(mime_matches("all/allfiles", "text/plain", false));
        assert!(!mime_matches("all/allfiles", "inode/directory", true));
        assert!(mime_matches("image/*", "image/webp", false));
        assert!(!mime_matches("image/*", "video/mp4", false));

        let argv = expand_exec("kate %F", &[PathBuf::from("/tmp/a b.txt"), PathBuf::from("/tmp/c.txt")]).unwrap();
        assert_eq!(argv, vec!["kate", "/tmp/a b.txt", "/tmp/c.txt"]);
        let uris = expand_exec("filelight %u", &[PathBuf::from("/tmp/my dir")]).unwrap();
        assert_eq!(uris, vec!["filelight", "file:///tmp/my%20dir"]);
    }
}
