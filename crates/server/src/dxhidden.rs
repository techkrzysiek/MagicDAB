//! Transmitters and multiplexes left out of the list of the scanner (dxlog.rs):
//! the local ones a receiver hears all the time, so that what is new stands
//! out. Kept in `data/dx-hidden.json` for everybody who uses the scanner of
//! this receiver; the results themselves stay as they were received.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// A transmitter: the multiplex (UEID as the results give it) and its TII code.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HiddenTx {
    pub ueid: String,
    pub main: u8,
    pub sub: u8,
    /// The multiplex and the place, as shown when it was hidden.
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub location: Option<String>,
}

/// A whole multiplex, every transmitter of it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HiddenMux {
    pub ueid: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Lists {
    #[serde(default)]
    transmitters: Vec<HiddenTx>,
    #[serde(default)]
    multiplexes: Vec<HiddenMux>,
}

/// So many of each at most (a list made by hand stays far below).
const MAX: usize = 2000;

pub struct DxHidden {
    path: PathBuf,
    lists: Lists,
}

/// The text of a label or a place as kept: trimmed, not endless.
fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").trim().chars().take(64).collect()
}

/// A UEID as the results give it (hex, 6 digits at most).
fn ueid_of(v: &Value) -> Option<String> {
    let s = v.as_str()?.trim().to_ascii_uppercase();
    (!s.is_empty() && s.len() <= 6 && s.chars().all(|c| c.is_ascii_hexdigit())).then_some(s)
}

impl DxHidden {
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("dx-hidden.json");
        let lists = std::fs::read_to_string(&path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        Self { path, lists }
    }

    fn save(&self) {
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_vec_pretty(&self.lists).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }

    pub fn json(&self) -> Value {
        json!({"type": "dxHidden", "transmitters": self.lists.transmitters, "multiplexes": self.lists.multiplexes})
    }

    /// A message of the scanner's page: `{"action": "hide" | "show", "ueid",
    /// "main"?, "sub"?, "label"?, "location"?}` (with a TII code a transmitter,
    /// without one the whole multiplex). Whether the lists changed.
    pub fn apply(&mut self, msg: &Value) -> bool {
        let Some(ueid) = ueid_of(&msg["ueid"]) else { return false };
        // (a TII code given: a transmitter, none: the multiplex; a broken one: nothing)
        let code = match (msg.get("main").filter(|v| !v.is_null()), msg.get("sub").filter(|v| !v.is_null())) {
            (None, None) => None,
            (Some(m), Some(s)) => match (m.as_u64(), s.as_u64()) {
                (Some(m), Some(s)) if m < 100 && s < 100 => Some((m as u8, s as u8)),
                _ => return false,
            },
            _ => return false,
        };
        let before = (self.lists.transmitters.len(), self.lists.multiplexes.len());
        match (msg["action"].as_str(), code) {
            (Some("hide"), Some((main, sub))) => {
                let l = &mut self.lists.transmitters;
                if l.len() >= MAX || l.iter().any(|t| t.ueid == ueid && t.main == main && t.sub == sub) {
                    return false;
                }
                let location = Some(text(&msg["location"])).filter(|s| !s.is_empty());
                l.push(HiddenTx { ueid, main, sub, label: text(&msg["label"]), location });
            }
            (Some("hide"), None) => {
                let l = &mut self.lists.multiplexes;
                if l.len() >= MAX || l.iter().any(|m| m.ueid == ueid) {
                    return false;
                }
                l.push(HiddenMux { ueid, label: text(&msg["label"]) });
            }
            (Some("show"), Some((main, sub))) => self.lists.transmitters.retain(|t| !(t.ueid == ueid && t.main == main && t.sub == sub)),
            (Some("show"), None) => self.lists.multiplexes.retain(|m| m.ueid != ueid),
            _ => return false,
        }
        let changed = before != (self.lists.transmitters.len(), self.lists.multiplexes.len());
        if changed {
            self.save();
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_transmitters_and_multiplexes_are_kept() {
        let dir = std::env::temp_dir().join(format!("magicdab-dxhidden-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut h = DxHidden::load(&dir);
        assert!(h.apply(&json!({"action": "hide", "ueid": "e01234", "main": 12, "sub": 3, "label": " Local Mux ", "location": "Hill"})));
        // the same again, a multiplex, a code out of range, an odd UEID
        assert!(!h.apply(&json!({"action": "hide", "ueid": "E01234", "main": 12, "sub": 3})));
        assert!(h.apply(&json!({"action": "hide", "ueid": "E05678", "label": "Other"})));
        assert!(!h.apply(&json!({"action": "hide", "ueid": "E01234", "main": 120, "sub": 3})));
        assert!(!h.apply(&json!({"action": "hide", "ueid": "E01234", "main": 12})));
        assert_eq!(h.lists.multiplexes.len(), 1);
        assert!(!h.apply(&json!({"action": "hide", "ueid": "../x", "label": "x"})));
        let again = DxHidden::load(&dir);
        assert_eq!(
            again.lists.transmitters,
            vec![HiddenTx { ueid: "E01234".into(), main: 12, sub: 3, label: "Local Mux".into(), location: Some("Hill".into()) }]
        );
        assert_eq!(again.json()["multiplexes"][0]["ueid"], "E05678");
        assert!(h.apply(&json!({"action": "show", "ueid": "E01234", "main": 12, "sub": 3})));
        assert!(h.apply(&json!({"action": "show", "ueid": "E05678"})));
        assert!(!h.apply(&json!({"action": "show", "ueid": "E05678"})));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
