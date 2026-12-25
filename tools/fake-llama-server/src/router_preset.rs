//! The preset behavior of the real router (`tools/server/server-models.cpp`): the file named by
//! `--models-preset` is read once at start and again only on `GET /models?reload=1`; a reload
//! unloads a running model whose section changed before it answers; `GET /models` shows each
//! model's section as `status.preset`. The unload timing is `Scenario::async_unload`.
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

pub(crate) struct Presets {
    path: Option<PathBuf>,
    sections: Mutex<BTreeMap<String, String>>,
}

impl Presets {
    pub(crate) fn new(path: Option<PathBuf>) -> Self {
        let sections = path.as_ref().map(read).unwrap_or_default();
        Presets {
            path,
            sections: Mutex::new(sections),
        }
    }

    /// The INI text of one model, as the listing shows it.
    pub(crate) fn text(&self, id: &str) -> Option<String> {
        self.sections.lock().expect("preset lock").get(id).cloned()
    }

    /// Read the file again. Returns the ids whose section changed or went away.
    pub(crate) fn reload(&self) -> Vec<String> {
        let Some(path) = self.path.as_ref() else {
            return Vec::new();
        };
        let new = read(path);
        let mut old = self.sections.lock().expect("preset lock");
        let changed = old
            .iter()
            .filter(|(id, text)| new.get(*id) != Some(text))
            .map(|(id, _)| id.clone())
            .collect();
        *old = new;
        changed
    }
}

/// `[*]` keys are defaults of every section.
fn read(path: &PathBuf) -> BTreeMap<String, String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current = String::new();
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = name.to_string();
            sections.entry(current.clone()).or_default();
        } else if let Some((k, v)) = line.split_once('=')
            && !line.starts_with(['#', ';'])
        {
            sections
                .entry(current.clone())
                .or_default()
                .insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let globals = sections.remove("*").unwrap_or_default();
    sections.remove("");
    sections
        .into_iter()
        .map(|(name, own)| {
            let mut all = globals.clone();
            all.extend(own);
            let body: String = all.iter().map(|(k, v)| format!("{k} = {v}\n")).collect();
            let text = format!("[{name}]\n{body}\n");
            (name, text)
        })
        .collect()
}
