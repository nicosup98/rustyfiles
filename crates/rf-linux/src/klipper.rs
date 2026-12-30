//! Bridge to KDE Plasma's Klipper clipboard history over D-Bus (`org.kde.klipper`).
//!
//! Lets RustyFiles work *with* Klipper instead of replacing it, using the existing
//! zero-dependency session bus client in [`crate::dbus`].

use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use rf_core::cliphist::{Kept, Store};

use crate::dbus::{MSG_SIGNAL, Reader, SessionBus, Writer, read_message};

pub const BUS_NAME: &str = "org.kde.klipper";
pub const OBJECT_PATH: &str = "/klipper";
pub const INTERFACE: &str = "org.kde.klipper.klipper";

const MATCH_RULE: &str =
    "type='signal',interface='org.kde.klipper.klipper',member='clipboardHistoryUpdated'";

/// Returns `true` if KDE's Klipper service is currently owned on the session bus.
pub fn is_available() -> bool {
    let Ok(mut bus) = SessionBus::connect() else { return false };
    let mut bw = Writer::new();
    bw.string(BUS_NAME);
    let Ok(serial) = bus.send_call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameHasOwner",
        Some("s"),
        &bw.into_bytes(),
    ) else {
        return false;
    };
    let Ok(reply) = bus.wait_reply(serial) else { return false };
    Reader::new(&reply.body, reply.le).boolean().unwrap_or(false)
}

/// Returns the display labels of Klipper's clipboard history (`getClipboardHistoryMenu`).
/// Note that Klipper may truncate long entries here; use [`history_item`] for the exact text.
pub fn history_menu() -> io::Result<Vec<String>> {
    let mut bus = SessionBus::connect()?;
    let serial = bus.send_call(BUS_NAME, OBJECT_PATH, INTERFACE, "getClipboardHistoryMenu", None, &[])?;
    let reply = bus.wait_reply(serial)?;
    decode_history_menu(&reply.body, reply.le)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid getClipboardHistoryMenu reply"))
}

/// Returns the exact full text of entry `index` in Klipper's history (0 = newest).
pub fn history_item(index: i32) -> io::Result<String> {
    let mut bus = SessionBus::connect()?;
    let body = encode_item_index(index);
    let serial = bus.send_call(BUS_NAME, OBJECT_PATH, INTERFACE, "getClipboardHistoryItem", Some("i"), &body)?;
    let reply = bus.wait_reply(serial)?;
    Reader::new(&reply.body, reply.le)
        .string()
        .map(str::to_string)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid getClipboardHistoryItem reply"))
}

/// Replaces the current clipboard content through Klipper (`setClipboardContents`).
pub fn set_contents(text: &str) -> io::Result<()> {
    let mut bus = SessionBus::connect()?;
    let mut bw = Writer::new();
    bw.string(text);
    let serial = bus.send_call(BUS_NAME, OBJECT_PATH, INTERFACE, "setClipboardContents", Some("s"), &bw.into_bytes())?;
    let _ = bus.wait_reply(serial)?;
    Ok(())
}

/// Clears Klipper's clipboard history (`clearClipboardHistory`).
pub fn clear_history() -> io::Result<()> {
    let mut bus = SessionBus::connect()?;
    let serial = bus.send_call(BUS_NAME, OBJECT_PATH, INTERFACE, "clearClipboardHistory", None, &[])?;
    let _ = bus.wait_reply(serial)?;
    Ok(())
}

/// Fetches up to `limit` full-text entries from Klipper (newest first).
pub fn fetch_entries(limit: usize) -> io::Result<Vec<String>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut bus = SessionBus::connect()?;
    let serial = bus.send_call(BUS_NAME, OBJECT_PATH, INTERFACE, "getClipboardHistoryMenu", None, &[])?;
    let reply = bus.wait_reply(serial)?;
    let menu = decode_history_menu(&reply.body, reply.le)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid getClipboardHistoryMenu reply"))?;
    let count = menu.len().min(limit).min(i32::MAX as usize);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let body = encode_item_index(i as i32);
        let serial = bus.send_call(BUS_NAME, OBJECT_PATH, INTERFACE, "getClipboardHistoryItem", Some("i"), &body)?;
        let reply = bus.wait_reply(serial)?;
        if let Some(text) = Reader::new(&reply.body, reply.le).string()
            && !text.is_empty()
        {
            out.push(text.to_string());
        }
    }
    Ok(out)
}

/// Inserts newest-first entries from Klipper into a [`Store`], preserving order so item 0
/// remains the newest entry. Returns the number of entries accepted by the store.
pub fn merge_into_store(store: &mut Store, newest_first: Vec<String>, now_ms: u64) -> usize {
    let mut added = 0usize;
    // Store::add prepends at index 0, so iterate oldest-to-newest.
    for text in newest_first.into_iter().rev() {
        if store.add(Kept::Text(text), now_ms).is_some() {
            added += 1;
        }
    }
    added
}

/// Reads up to `limit` items from Klipper and merges them into `store`.
pub fn sync_into_store(store: &mut Store, limit: usize) -> io::Result<usize> {
    let entries = fetch_entries(limit)?;
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    Ok(merge_into_store(store, entries, now_ms))
}

/// Spawns a background thread that invokes `on_update` whenever Klipper emits
/// `clipboardHistoryUpdated`. Exits cleanly if the session bus disconnects.
pub fn watch(on_update: impl Fn() + Send + 'static) {
    let _ = std::thread::Builder::new().name("rf-klipper-watch".into()).spawn(move || {
        let Ok(mut bus) = SessionBus::connect() else { return };
        let mut bw = Writer::new();
        bw.string(MATCH_RULE);
        let Ok(serial) = bus.send_call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "AddMatch",
            Some("s"),
            &bw.into_bytes(),
        ) else {
            return;
        };
        if bus.wait_reply(serial).is_err() {
            return;
        }
        // Clear handshake timeout so we stay subscribed indefinitely.
        let _ = bus.stream.set_read_timeout(None);
        loop {
            let Ok(msg) = read_message(&mut bus.stream) else { break };
            if msg.msg_type == MSG_SIGNAL
                && msg.interface.as_deref() == Some(INTERFACE)
                && msg.member.as_deref() == Some("clipboardHistoryUpdated")
            {
                on_update();
            }
        }
    });
}

pub(crate) fn encode_item_index(index: i32) -> Vec<u8> {
    let mut w = Writer::new();
    w.i32(index);
    w.into_bytes()
}

pub(crate) fn decode_history_menu(body: &[u8], le: bool) -> Option<Vec<String>> {
    Reader::new(body, le).string_array()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rf_core::cliphist::Limits;

    #[test]
    fn encodes_index_and_decodes_history_menu() {
        let idx_bytes = encode_item_index(3);
        assert_eq!(Reader::new(&idx_bytes, true).u32(), Some(3));

        let mut w = Writer::new();
        w.array(4, |w| {
            w.string("newest item");
            w.string("older item");
        });
        assert_eq!(
            decode_history_menu(&w.into_bytes(), true),
            Some(vec!["newest item".to_string(), "older item".to_string()])
        );
    }

    #[test]
    fn merge_keeps_klipper_newest_first_order_and_deduplicates() {
        let mut store = Store::new(Limits::default());
        let added = merge_into_store(
            &mut store,
            vec!["newest".into(), "middle".into(), "oldest".into(), "middle".into()],
            1000,
        );
        assert_eq!(added, 4);
        assert_eq!(store.len(), 3);
        let texts: Vec<&str> = store
            .entries()
            .filter_map(|e| match &e.kept {
                Kept::Text(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["newest", "middle", "oldest"]);
    }
}
