//! Cloud sync status overlays on Linux via the ownCloud / Nextcloud desktop client socket protocol
//! (the same local Unix socket Dolphin's overlay plugin talks to).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rf_core::syncstate::{SyncMark, SyncState, SyncStatus};

fn socket_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()).map(PathBuf::from) {
        for app in ["Nextcloud", "ownCloud"] {
            let sock = dir.join(app).join("socket");
            if sock.exists() {
                out.push(sock);
            }
        }
    }
    out
}

pub(crate) fn parse_status_line(line: &str) -> Option<(String, SyncStatus)> {
    let rest = line.trim().strip_prefix("STATUS:")?;
    let (raw_state, path) = rest.split_once(':')?;
    let mut parts = raw_state.split('+');
    let base = parts.next()?.trim();
    let state = match base {
        "OK" => SyncState::Available,
        "SYNC" => SyncState::Syncing,
        "NEW" => SyncState::Pending,
        "IGNORE" => SyncState::Excluded,
        "ERROR" => SyncState::Error,
        "WARNING" => SyncState::Warning,
        "NOP" => return None,
        _ => return None,
    };
    let mut marks = Vec::new();
    for flag in parts {
        if flag.trim() == "SWM" {
            marks.push(SyncMark { label: "Shared".into(), icon: None });
        }
    }
    Some((path.to_string(), SyncStatus { state: Some(state), marks }))
}

fn query_socket(sock: &Path, dir: &Path, names: &[String], cancel: &AtomicBool) -> Vec<(String, SyncStatus)> {
    let Ok(mut stream) = UnixStream::connect(sock) else { return Vec::new() };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    let Ok(read_stream) = stream.try_clone() else { return Vec::new() };
    let mut reader = BufReader::new(read_stream);
    let mut out = Vec::new();
    let mut line = String::new();

    for name in names {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let full = dir.join(name);
        let cmd = if full.is_dir() { "RETRIEVE_FOLDER_STATUS" } else { "RETRIEVE_FILE_STATUS" };
        let req = format!("{cmd}:{}\n", full.to_string_lossy());
        if stream.write_all(req.as_bytes()).is_err() {
            break;
        }
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if let Some((_path, status)) = parse_status_line(&line) {
                    out.push((name.clone(), status));
                }
            }
        }
    }
    out
}

pub fn read(dir: &Path, names: Vec<String>, cancel: Arc<AtomicBool>) -> Vec<(String, SyncStatus)> {
    if names.is_empty() || cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    for sock in socket_candidates() {
        let got = query_socket(&sock, dir, &names, &cancel);
        if !got.is_empty() {
            return got;
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nextcloud_socket_status_lines() {
        let (path, st) = parse_status_line("STATUS:OK+SWM:/home/u/Nextcloud/shared.pdf\n").unwrap();
        assert_eq!(path, "/home/u/Nextcloud/shared.pdf");
        assert_eq!(st.state, Some(SyncState::Available));
        assert_eq!(st.marks.len(), 1);
        assert_eq!(st.marks[0].label, "Shared");

        assert_eq!(parse_status_line("STATUS:SYNC:/a").unwrap().1.state, Some(SyncState::Syncing));
        assert_eq!(parse_status_line("STATUS:NEW:/a").unwrap().1.state, Some(SyncState::Pending));
        assert_eq!(parse_status_line("STATUS:IGNORE:/a").unwrap().1.state, Some(SyncState::Excluded));
        assert_eq!(parse_status_line("STATUS:ERROR:/a").unwrap().1.state, Some(SyncState::Error));
        assert_eq!(parse_status_line("STATUS:NOP:/a"), None);
    }
}
