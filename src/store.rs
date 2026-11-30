//! On-disk message cache. Only channel history and unread counts are stored,
//! never the token. The file is rewritten at most every few seconds and keeps
//! a bounded amount of data so it can't grow without limit.

use std::collections::HashMap;
use std::path::PathBuf;

use rustcord::discord::model::Message;
use serde::{Deserialize, Serialize};

const VERSION: u32 = 1;
const MAX_MESSAGES_PER_CHANNEL: usize = 100;
const MAX_CHANNELS: usize = 50;

#[derive(Serialize, Deserialize, Default)]
pub struct Store {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    messages: HashMap<String, Vec<Message>>,
    #[serde(default)]
    unread: HashMap<String, usize>,
}

impl Store {
    pub fn load() -> Self {
        let Some(path) = path() else {
            return Self::default();
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        let store: Store = serde_json::from_str(&text).unwrap_or_default();
        if store.version != VERSION {
            return Self::default();
        }
        store
    }

    pub fn capture(
        messages: &HashMap<String, Vec<Message>>,
        unread: &HashMap<String, usize>,
    ) -> Self {
        let mut channels: Vec<(&String, &Vec<Message>)> = messages
            .iter()
            .filter(|(_, list)| !list.is_empty())
            .collect();
        channels.sort_by(|a, b| latest(b.1).cmp(latest(a.1)));
        channels.truncate(MAX_CHANNELS);

        let messages = channels
            .into_iter()
            .map(|(channel_id, list)| {
                let start = list.len().saturating_sub(MAX_MESSAGES_PER_CHANNEL);
                (channel_id.clone(), list[start..].to_vec())
            })
            .collect();

        Self {
            version: VERSION,
            messages,
            unread: unread.clone(),
        }
    }

    pub fn save(&self) {
        let Some(path) = path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let Ok(text) = serde_json::to_string(self) else {
            return;
        };
        let temp = path.with_extension("json.tmp");
        if std::fs::write(&temp, text).is_ok() {
            let _ = std::fs::rename(&temp, &path);
        }
    }

    pub fn into_parts(self) -> (HashMap<String, Vec<Message>>, HashMap<String, usize>) {
        (self.messages, self.unread)
    }
}

fn latest(list: &[Message]) -> &str {
    list.last().map(|message| message.timestamp.as_str()).unwrap_or("")
}

/// Directory holding the cache (and the opt-in debug log).
pub fn cache_dir() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
    }?;
    Some(base.join("rustcord"))
}

fn path() -> Option<PathBuf> {
    cache_dir().map(|dir| dir.join("cache.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: &str, timestamp: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "channel_id": "c",
            "content": "hi",
            "timestamp": timestamp,
            "author": {"id": "u", "username": "max"}
        }))
        .unwrap()
    }

    #[test]
    fn caps_channels_and_messages() {
        let mut messages = HashMap::new();
        for channel in 0..60 {
            let list: Vec<Message> = (0..150)
                .map(|index| {
                    message(
                        &format!("m{channel}-{index}"),
                        &format!("2026-11-25T12:{:02}:00.000000+00:00", index % 60),
                    )
                })
                .collect();
            messages.insert(format!("c{channel}"), list);
        }
        let store = Store::capture(&messages, &HashMap::new());
        assert_eq!(store.messages.len(), MAX_CHANNELS);
        assert!(store
            .messages
            .values()
            .all(|list| list.len() == MAX_MESSAGES_PER_CHANNEL));
    }

    #[test]
    fn round_trips_through_json() {
        let mut unread = HashMap::new();
        unread.insert("c1".to_string(), 3usize);
        let mut messages = HashMap::new();
        messages.insert(
            "c1".to_string(),
            vec![message("m1", "2026-11-25T12:00:00.000000+00:00")],
        );
        let text = serde_json::to_string(&Store::capture(&messages, &unread)).unwrap();
        let back: Store = serde_json::from_str(&text).unwrap();
        assert_eq!(back.version, VERSION);
        assert_eq!(back.unread["c1"], 3);
        assert_eq!(back.messages["c1"][0].content, "hi");
        assert_eq!(back.messages["c1"][0].author.username, "max");
    }
}
