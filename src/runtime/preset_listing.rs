//! What a router's model listing says about a preset (REQ-PROF-003). The router prints every
//! option under the last long spelling of its help line, whatever key the file used, so both
//! sides are brought to that spelling before they are compared. The spellings are the probed
//! runtime's own (INV-02).
use super::capability::CapabilitySet;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The router adds these for the child itself and leaves them out of the listing.
const STRIPPED: [&str; 4] = ["host", "port", "alias", "tags"];

fn truth(value: &str) -> Option<bool> {
    match value {
        "true" | "1" | "on" | "enabled" => Some(true),
        "false" | "0" | "off" | "disabled" => Some(false),
        _ => None,
    }
}

/// One key and value as the router lists them; a key without a help line stays as written.
fn normal(caps: &CapabilitySet, key: &str, value: &str) -> (String, String) {
    let Some(k) = caps.preset_key(key) else {
        return (key.to_string(), value.to_string());
    };
    let value = match truth(value) {
        // the router stores a negating spelling as the switch it turns off
        t if k.boolean && k.negated => (t != Some(true)).to_string(),
        Some(t) if k.boolean => t.to_string(),
        _ => value.to_string(),
    };
    (k.listed.clone(), value)
}

/// Keys and values of one model: the `[*]` defaults and then its own section. Keys are
/// canonical before the two are merged, as the router maps them to options before it cascades.
pub(super) fn section_of(caps: &CapabilitySet, ini: &str, id: &str) -> BTreeMap<String, String> {
    let (mut globals, mut own) = (BTreeMap::new(), BTreeMap::new());
    let mut current = "";
    for line in ini.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = name;
        } else if let Some((k, v)) = line.split_once('=') {
            let (k, v) = normal(caps, k.trim(), v.trim());
            if current == "*" {
                globals.insert(k, v);
            } else if current == id {
                own.insert(k, v);
            }
        }
    }
    globals.extend(own);
    globals.retain(|k, _| !STRIPPED.contains(&k.as_str()));
    globals
}

/// The keys that `id`'s own section of `ini` sets, as the router lists them.
fn own_keys(caps: &CapabilitySet, ini: &str, id: &str) -> BTreeSet<String> {
    let mut current = "";
    let mut keys = BTreeSet::new();
    for line in ini.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = name;
        } else if let Some((k, v)) = line.split_once('=')
            && current == id
        {
            keys.insert(normal(caps, k.trim(), v.trim()).0);
        }
    }
    keys
}

/// Does the listing prove that the router has every `[*]` key of `written` that differs from
/// what it `held`? Only a model whose own section does not set the key can show that: for one
/// that sets it, the old and the new preset look the same.
pub(super) fn globals_shown(
    caps: &CapabilitySet,
    listing: &Value,
    written: &str,
    held: &BTreeMap<String, String>,
    now: &BTreeMap<String, String>,
) -> bool {
    let canonical = |globals: &BTreeMap<String, String>| -> BTreeMap<String, String> {
        globals.iter().map(|(k, v)| normal(caps, k, v)).collect()
    };
    let (held, now) = (canonical(held), canonical(now));
    // the values as the file has them
    let file = section_of(caps, written, "*");
    let models = listing["data"].as_array().map_or(&[][..], Vec::as_slice);
    let shows = |key: &String| {
        models.iter().any(|m| {
            let (Some(id), Some(preset)) = (m["id"].as_str(), m["status"]["preset"].as_str())
            else {
                return false;
            };
            !own_keys(caps, written, id).contains(key)
                && section_of(caps, preset, id).get(key) == file.get(key)
        })
    };
    held.keys()
        .chain(now.keys())
        .filter(|k| held.get(*k) != now.get(*k) && !STRIPPED.contains(&k.as_str()))
        .all(shows)
}

/// Does the listing show the preset of `id` as `written`, without the keys that were removed?
pub(super) fn confirm(
    caps: &CapabilitySet,
    listing: &Value,
    id: &str,
    before: &str,
    written: &str,
) -> Result<(), String> {
    let entry = listing["data"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["id"] == id)
        .ok_or_else(|| format!("its listing has no model {id:?}"))?;
    let shown = entry["status"]["preset"]
        .as_str()
        .ok_or("its listing shows no preset, so the change cannot be confirmed")?;
    let shown = section_of(caps, shown, id);
    let new = section_of(caps, written, id);
    for (k, v) in &new {
        if shown.get(k) != Some(v) {
            let got = shown.get(k).map_or("nothing", String::as_str);
            return Err(format!("its preset has {k} = {got}, not {v}"));
        }
    }
    match section_of(caps, before, id)
        .keys()
        .find(|k| !new.contains_key(*k) && shown.contains_key(*k))
    {
        Some(k) => Err(format!("its preset still has {k}")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use crate::runtime::capability::from_help;

    fn fixture(rel: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        std::fs::read_to_string(path.join(rel)).unwrap()
    }

    fn real_caps() -> CapabilitySet {
        from_help(&fixture("runtimes/upstream/8cef8201a/help.txt"), "")
    }

    /// The INI as `config migrate` leaves it: short, old, env-name and negated spellings.
    const WRITTEN: &str = "[*]\nngl = 99\nfa = on\nt = 7\nalias = x\ntags = y\n\n\
        [A_STD]\nLLAMA_ARG_CACHE_REUSE = 256\nb = 2048\nc = 65536\nctk = q8_0\nctv = q8_0\n\
        ub = 1024\n";

    /// Verifies: REQ-PROF-003/AC1
    ///
    /// The captured listing of a real router confirms the keys as an operator writes them.
    #[test]
    fn a_captured_listing_confirms_short_spellings() {
        let listing: Value = serde_json::from_str(&fixture("captures/g2/r0/models.json")).unwrap();
        // the model path as the router's own command line for A_STD gives it
        let args = listing["data"]
            .as_array()
            .and_then(|m| m.iter().find(|m| m["id"] == "A_STD"))
            .and_then(|m| m["status"]["args"].as_array())
            .unwrap();
        let at = args.iter().position(|a| a == "--model").unwrap();
        let written = format!("{WRITTEN}model = {}\n", args[at + 1].as_str().unwrap());
        assert_eq!(
            confirm(&real_caps(), &listing, "A_STD", "", &written),
            Ok(())
        );
    }

    /// Verifies: REQ-PROF-003/AC1
    #[test]
    fn spellings_come_from_the_help_lines() {
        let caps = real_caps();
        let pair = |k: &str, v: &str| normal(&caps, k, v);
        let is = |k: &str, v: &str| (k.to_string(), v.to_string());
        assert_eq!(pair("ngl", "99"), is("n-gpu-layers", "99"));
        assert_eq!(pair("gpu-layers", "99"), is("n-gpu-layers", "99"));
        assert_eq!(pair("LLAMA_ARG_CTX_SIZE", "512"), is("ctx-size", "512"));
        assert_eq!(pair("temp", "0.5"), is("temperature", "0.5"));
        assert_eq!(pair("ctx-checkpoints", "8"), is("swa-checkpoints", "8"));
        assert_eq!(pair("no-mmap", "true"), is("mmap", "false"));
        assert_eq!(pair("nkvo", "1"), is("kv-offload", "false"));
        assert_eq!(pair("stop-timeout", "1"), is("stop-timeout", "1"));
        assert_eq!(pair("threads", "1"), is("threads", "1"));
    }

    /// Verifies: REQ-PROF-003/AC1
    ///
    /// A key removed under one spelling and still listed under another is found.
    #[test]
    fn a_removed_key_is_found_under_its_listed_spelling() {
        let listing = serde_json::json!({"data": [{"id": "M", "status": {
            "preset": "[M]\nctx-size = 1\nn-gpu-layers = 99\n"
        }}]});
        let got = confirm(
            &real_caps(),
            &listing,
            "M",
            "[M]\nc = 1\nngl = 99\n",
            "[M]\nc = 1\n",
        );
        assert_eq!(got, Err("its preset still has n-gpu-layers".to_string()));
    }
}
