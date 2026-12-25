//! The preset behavior of the real router (`tools/server/server-models.cpp`): the file named by
//! `--models-preset` is read once at start and again only on `GET /models?reload=1`; a reload
//! unloads a running model whose section changed before it answers; `GET /models` shows each
//! model's section as `status.preset`, under the last long spelling of each option of the served
//! help, with HOST, PORT, ALIAS and TAGS left out. The unload timing is `Scenario::async_unload`.
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// How one accepted key is listed.
#[derive(Clone)]
struct Listed {
    key: String,
    boolean: bool,
    negated: bool,
}

/// What the listing leaves out.
const STRIPPED: [&str; 4] = ["host", "port", "alias", "tags"];

/// Every spelling and env name of the help's options, as the router's option table has them.
fn spellings(help: &str) -> BTreeMap<String, Listed> {
    let mut options: Vec<(Vec<&str>, Vec<&str>)> = Vec::new();
    for line in help.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('-') && line.len() - line.trim_start().len() < 16 {
            let flags = trimmed
                .split_whitespace()
                .map(|t| t.trim_end_matches(','))
                .take_while(|t| t.starts_with('-'))
                .filter(|t| t.trim_start_matches('-').starts_with(char::is_alphanumeric))
                .collect::<Vec<_>>();
            if !flags.is_empty() {
                options.push((flags, Vec::new()));
            }
        }
        if let Some((_, envs)) = options.last_mut()
            && let Some((_, rest)) = line.split_once("(env: ")
            && let Some((env, _)) = rest.split_once(')')
        {
            envs.push(env);
        }
    }
    let mut map = BTreeMap::new();
    for (flags, envs) in options {
        let boolean = flags.iter().any(|f| f.starts_with("--no-"));
        let last = flags
            .iter()
            .rposition(|f| f.starts_with("--") && !f.starts_with("--no-"))
            .unwrap_or(flags.len() - 1);
        let key = flags[last].trim_start_matches('-').to_string();
        let listed = |negated| Listed {
            key: key.clone(),
            boolean,
            negated,
        };
        for (i, f) in flags.iter().enumerate() {
            let name = f.trim_start_matches('-').to_string();
            map.insert(name, listed(boolean && i > last));
        }
        for env in envs {
            map.insert(env.to_string(), listed(false));
            if boolean {
                map.insert(env.replace("LLAMA_ARG_", "LLAMA_ARG_NO_"), listed(false));
            }
        }
    }
    map
}

fn listed(spellings: &BTreeMap<String, Listed>, key: &str, value: &str) -> (String, String) {
    let Some(l) = spellings.get(key) else {
        return (key.to_string(), value.to_string());
    };
    let truthy = matches!(value, "on" | "enabled" | "true" | "1");
    let value = if l.boolean && l.negated {
        (!truthy).to_string()
    } else {
        value.to_string()
    };
    (l.key.clone(), value)
}

pub(crate) struct Presets {
    path: Option<PathBuf>,
    spellings: BTreeMap<String, Listed>,
    /// The router's command line, which wins over the file.
    overrides: BTreeMap<String, String>,
    sections: Mutex<BTreeMap<String, String>>,
}

impl Presets {
    pub(crate) fn new(
        path: Option<PathBuf>,
        help: Option<&str>,
        overrides: BTreeMap<String, String>,
    ) -> Self {
        let spellings = spellings(help.unwrap_or_default());
        let sections = path
            .as_ref()
            .map(|p| read(p, &spellings, &overrides))
            .unwrap_or_default();
        Presets {
            path,
            spellings,
            overrides,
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
        let new = read(path, &self.spellings, &self.overrides);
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
fn read(
    path: &PathBuf,
    spellings: &BTreeMap<String, Listed>,
    overrides: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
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
            let (k, v) = listed(spellings, k.trim(), v.trim());
            sections.entry(current.clone()).or_default().insert(k, v);
        }
    }
    let globals = sections.remove("*").unwrap_or_default();
    sections.remove("");
    sections
        .into_iter()
        .map(|(name, own)| {
            let mut all = globals.clone();
            all.extend(own);
            all.extend(overrides.clone());
            all.retain(|k, _| !STRIPPED.contains(&k.as_str()));
            let body: String = all.iter().map(|(k, v)| format!("{k} = {v}\n")).collect();
            let text = format!("[{name}]\n{body}\n");
            (name, text)
        })
        .collect()
}
