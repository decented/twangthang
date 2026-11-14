//! Game invites you joined or dismissed, remembered for 30 days.
//!
//! The inbox looks back nine days at every launch and a relay replays what it
//! holds, so a wrap that was already answered (or turned away) comes back
//! after a restart or an upgrade. Its id is kept here, on this phone only, and
//! [`Online::push_invite`](super::Online::push_invite) never lists it again.
//! The ids are wrap event ids: they say nothing about who sent them.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// How long an answered invite is remembered (seconds).
pub const REMEMBER_SECS: u64 = 30 * 86_400;
/// Most ids kept; the oldest go first.
const MAX_IDS: usize = 512;
const FILE: &str = "invites-handled.json";

#[derive(Serialize, Deserialize, Default)]
struct File {
    /// `[wrap id hex, unix seconds it was answered]`, oldest first.
    ids: Vec<(String, u64)>,
}

pub struct HandledInvites {
    path: PathBuf,
    ids: Vec<(String, u64)>,
}

impl HandledInvites {
    /// Read the file in `dir` (a missing or unreadable one is empty), dropping
    /// ids older than 30 days.
    pub fn open(dir: &Path, now: u64) -> HandledInvites {
        let path = dir.join(FILE);
        let mut ids = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<File>(&b).ok())
            .map(|f| f.ids)
            .unwrap_or_default();
        ids.retain(|(_, at)| now.saturating_sub(*at) < REMEMBER_SECS);
        let skip = ids.len().saturating_sub(MAX_IDS);
        ids.drain(..skip);
        HandledInvites { path, ids }
    }

    pub fn contains(&self, id: &str) -> bool {
        self.ids.iter().any(|(i, _)| i == id)
    }

    /// Remember `id` from `now` on (and save). An empty id is ignored.
    pub fn add(&mut self, id: &str, now: u64) {
        if id.is_empty() || self.contains(id) {
            return;
        }
        self.ids.push((id.to_string(), now));
        let skip = self.ids.len().saturating_sub(MAX_IDS);
        self.ids.drain(..skip);
        self.save();
    }

    fn save(&self) {
        let Ok(bytes) = serde_json::to_vec(&File {
            ids: self.ids.clone(),
        }) else {
            return;
        };
        if let Err(e) = crate::game::solo::atomic_write(&self.path, &bytes) {
            log::warn!("handled invites: could not save: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tt-handled-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn ids_are_kept_for_thirty_days_and_survive_a_reopen() {
        let d = dir("keep");
        let now = 10_000_000;
        let mut h = HandledInvites::open(&d, now);
        h.add("aaa", now - REMEMBER_SECS + 5);
        h.add("bbb", now);
        h.add("", now);
        let h = HandledInvites::open(&d, now);
        assert!(h.contains("aaa") && h.contains("bbb") && !h.contains(""));
        // Five seconds later "aaa" is 30 days old and goes.
        let h = HandledInvites::open(&d, now + 5);
        assert!(!h.contains("aaa") && h.contains("bbb"));
    }

    #[test]
    fn the_list_is_bounded_and_a_corrupt_file_is_empty() {
        let d = dir("cap");
        let mut h = HandledInvites::open(&d, 1_000);
        for i in 0..(MAX_IDS + 3) {
            h.add(&format!("id{i}"), 1_000);
        }
        let h = HandledInvites::open(&d, 1_000);
        assert!(!h.contains("id0") && h.contains(&format!("id{}", MAX_IDS + 2)));
        std::fs::write(d.join(FILE), b"{nonsense").unwrap();
        assert!(!HandledInvites::open(&d, 1_000).contains("id5"));
    }
}
