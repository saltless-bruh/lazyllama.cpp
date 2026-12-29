//! T4.17: `docs/configuration.md` against the real schema.
//! Keys come from serde and the parameter registry, so a new key with no row fails.
#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
use lazyllama::config::{ConfigV2, Profile};
use lazyllama::model::params::{FlagSpec, Kind, PARAMS, Scope};
use lazyllama::runtime::capability::KNOWN_CAPABILITIES;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

const PROBE: &str = "zz_probe";
const APPLIES: [&str; 6] = [
    "reload",
    "model reload",
    "runtime restart",
    "daemon restart",
    "TUI restart",
    "no effect",
];
/// The smallest document with one of each named table; its keys are the required ones.
const MINIMAL: &str = r#"
schema_version = 2
security.keys = [{ label = "l", scope = "inference" }]
runtimes.x = { type = "llama.cpp", server = "/s", previous = { server = "/p" } }
profiles.x = { runtime = "x", model = "/m" }
helpers.x = { role = "rerank", runtime = "x", model = "/m", port = 1 }
"#;
const REQUIRED: [&str; 11] = [
    "security.keys[].label",
    "security.keys[].scope",
    "runtimes.<id>.type",
    "runtimes.<id>.server",
    "runtimes.<id>.previous.server",
    "profiles.<id>.runtime",
    "profiles.<id>.model",
    "helpers.<id>.role",
    "helpers.<id>.runtime",
    "helpers.<id>.model",
    "helpers.<id>.port",
];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The backticked words that follow "expected" in a serde message.
fn expected(message: &str) -> Vec<String> {
    let tail = message.split("expected").nth(1).unwrap_or("");
    tail.split('`').skip(1).step_by(2).map(Into::into).collect()
}

fn refusal(toml: &str) -> Option<String> {
    toml::from_str::<ConfigV2>(toml)
        .err()
        .map(|e| e.to_string())
}

/// How a path is written in TOML: a value inside a table, a map entry or an array of tables.
#[derive(Clone)]
struct At {
    doc: String,
    open: String,
    close: String,
}

impl At {
    fn text(&self, value: &str) -> String {
        format!("{} = {value}{}", self.open, self.close)
    }
    fn child(&self, key: &str, open: &str, close: &str) -> At {
        At {
            doc: format!("{}.{key}", self.doc),
            open: format!("{} = {open}{key}", self.open),
            close: format!("{close}{}", self.close),
        }
    }
}

/// The keys of the table at `at`, if it is one: serde names them when it meets an unknown key.
fn table(at: &At) -> Option<(Vec<String>, &'static str, &'static str, &'static str)> {
    let shapes = [
        ("", "{ ", " }"),
        ("[]", "[{ ", " }]"),
        (".<id>", "{ x = { ", " } }"),
    ];
    shapes.into_iter().find_map(|(suffix, open, close)| {
        let m = refusal(&at.text(&format!("{open}{PROBE} = 1{close}")))?;
        m.contains(&format!("unknown field `{PROBE}`"))
            .then(|| (expected(&m), suffix, open, close))
    })
}

/// Every leaf key under `at`, with the values of the keys that serde restricts to a set.
fn walk(at: &At, out: &mut BTreeMap<String, Vec<String>>) {
    let Some((keys, suffix, open, close)) = table(at) else {
        let variants = refusal(&at.text(&format!("\"{PROBE}\"")))
            .filter(|m| m.contains(&format!("unknown variant `{PROBE}`")))
            .map(|m| expected(&m));
        out.insert(at.doc.clone(), variants.unwrap_or_default());
        return;
    };
    for key in keys {
        let mut child = at.child(&key, open, close);
        child.doc = format!("{}{suffix}.{key}", at.doc);
        walk(&child, out);
    }
}

/// The keys of the schema as documented paths. A profile takes any key (its params are
/// flattened), so its fixed keys come from a serialized profile and the rest from the registry.
fn schema_keys() -> BTreeMap<String, Vec<String>> {
    let message = refusal(&format!("{PROBE} = 1")).expect("unknown keys are refused");
    let mut out = BTreeMap::new();
    for key in expected(&message) {
        if key == "profiles" {
            continue;
        }
        let at = At {
            doc: key.clone(),
            open: key,
            close: String::new(),
        };
        walk(&at, &mut out);
    }
    // destructured without `..`: a new field does not compile until it is here, and needs a row
    macro_rules! fixed {
        ($profile:expr; $($field:ident),*) => {{
            let Profile { $($field: _,)* params: _ } = $profile;
            [$(stringify!($field)),*]
        }};
    }
    let minimal: ConfigV2 = toml::from_str(MINIMAL).unwrap();
    let fields = fixed!(
        minimal.profiles["x"].clone();
        runtime, model, extra_args, process_env, serve, description, tags, est_vram_gb, est_ram_gb
    );
    for key in fields {
        out.insert(format!("profiles.<id>.{key}"), Vec::new());
    }
    for p in PARAMS {
        out.insert(format!("profiles.<id>.{}", p.name), Vec::new());
    }
    out
}

/// `path -> cells` for every table row of the reference that starts with a backticked path.
fn rows() -> BTreeMap<String, Vec<String>> {
    let text = std::fs::read_to_string(root().join("docs/configuration.md"))
        .expect("docs/configuration.md exists");
    let mut out = BTreeMap::new();
    for line in text.lines().filter(|l| l.starts_with("| `")) {
        let cells: Vec<String> = line
            .trim_matches('|')
            .split(" | ")
            .map(|c| c.trim().to_string())
            .collect();
        assert_eq!(cells.len(), 6, "a key row has six cells: {line}");
        let path = cells[0].trim_matches('`').to_string();
        assert!(out.insert(path, cells).is_none(), "a key twice: {line}");
    }
    out
}

/// Verifies: REQ-DOC-002/AC1
#[test]
fn every_v2_key_has_a_row_and_no_row_is_invented() {
    let keys: BTreeSet<String> = schema_keys().into_keys().collect();
    for probe in [
        "daemon.timeouts.idle_ms",
        "runtimes.<id>.previous.server",
        "security.keys[].scope",
        "helpers.<id>.port",
    ] {
        assert!(keys.contains(probe), "the discovery lost {probe}: {keys:?}");
    }
    let documented: BTreeSet<String> = rows().into_keys().collect();
    let missing: Vec<_> = keys.difference(&documented).collect();
    let invented: Vec<_> = documented.difference(&keys).collect();
    assert!(
        missing.is_empty() && invented.is_empty(),
        "undocumented: {missing:?}\nnot in the schema: {invented:?}"
    );
}

/// Verifies: REQ-DOC-002/AC1
#[test]
fn every_row_states_how_a_change_applies_and_the_allowed_words() {
    let rows = rows();
    for (path, variants) in schema_keys() {
        let Some(row) = rows.get(&path) else {
            continue; // the completeness test names it
        };
        assert!(APPLIES.contains(&row[4].as_str()), "{path}: {}", row[4]);
        assert!(!row[5].is_empty(), "{path} has no meaning");
        for v in variants {
            assert!(row[3].contains(&format!("`{v}`")), "{path}: {v} missing");
        }
    }
}

fn leaves(value: &Value, at: &str, out: &mut BTreeMap<String, Value>) {
    match value {
        Value::Object(m) if !m.is_empty() => {
            for (k, v) in m {
                let path = match at {
                    "" => k.clone(),
                    "runtimes" | "profiles" | "helpers" => format!("{at}.<id>"),
                    _ => format!("{at}.{k}"),
                };
                leaves(v, &path, out);
            }
        }
        Value::Array(a) if at == "security.keys" => {
            a.iter().for_each(|v| leaves(v, "security.keys[]", out));
        }
        _ => {
            out.insert(at.to_string(), value.clone());
        }
    }
}

/// The default cell each serialized value asks for: a scalar as written, else `unset`/`empty`.
/// Verifies: REQ-DOC-002/AC1
#[test]
fn every_default_is_the_value_in_the_code() {
    let rows = rows();
    let mut values = BTreeMap::new();
    let empty = ConfigV2::default();
    leaves(&serde_json::to_value(&empty).unwrap(), "", &mut values);
    let minimal: ConfigV2 = toml::from_str(MINIMAL).unwrap();
    leaves(&serde_json::to_value(&minimal).unwrap(), "", &mut values);
    for path in REQUIRED {
        assert_eq!(rows[path][2], "required", "{path}");
        values.remove(path);
    }
    for (path, value) in values {
        let Some(row) = rows.get(&path) else {
            continue; // a whole table, or a key that the completeness test names
        };
        let cell = row[2].as_str();
        let ok = match &value {
            Value::Null => cell.starts_with("unset"),
            Value::Array(_) | Value::Object(_) => cell.starts_with("empty"),
            Value::String(s) => cell == format!("`{s}`"),
            other => cell == format!("`{other}`"),
        };
        assert!(ok, "{path}: documented `{cell}`, the code has {value}");
    }
}

/// Verifies: REQ-DOC-002/AC1
#[test]
fn every_param_row_matches_the_registry() {
    let rows = rows();
    for p in PARAMS {
        let row = &rows[&format!("profiles.<id>.{}", p.name)];
        let kind = match p.kind {
            Kind::Int { .. } => "integer",
            Kind::Float => "number",
            Kind::Bool => "boolean",
            Kind::Enum => "string",
            Kind::Path => "path",
            Kind::List => "string array",
        };
        assert_eq!(row[1], kind, "{}", p.name);
        assert!(row[2].starts_with("unset"), "{}: {}", p.name, row[2]);
        if let Kind::Int { min, .. } = p.kind {
            assert!(
                row[3].contains(&format!("`{min}`")),
                "{}: {}",
                p.name,
                row[3]
            );
        }
        let applies = match p.scope {
            Scope::Model => "model reload",
            Scope::Process => "runtime restart",
        };
        assert_eq!(row[4], applies, "{}", p.name);
        let target = match p.flag {
            FlagSpec::Flag(f) | FlagSpec::Env(f) | FlagSpec::Variant(f) => f,
        };
        assert!(
            row[5].contains(&format!("`{target}`")),
            "{}: {target}",
            p.name
        );
    }
}

/// Verifies: REQ-DOC-002/AC1
#[test]
fn the_capability_names_are_the_known_ones() {
    let text = std::fs::read_to_string(root().join("docs/configuration.md")).unwrap();
    let list = text.split("The capability names are").nth(1).unwrap();
    let list = list.split(". ").next().unwrap();
    let named: BTreeSet<&str> = list.split('`').skip(1).step_by(2).collect();
    assert_eq!(named, KNOWN_CAPABILITIES.iter().copied().collect());
}

/// Verifies: REQ-PRX-015/AC2
///
/// `docs/cli.md` names every code that `/v1/status.unavailable` can hold.
#[test]
fn the_cli_reference_lists_every_unavailable_code() {
    use lazyllama::config::{MODEL_NOT_FOUND, RUNTIME_NOT_FOUND};
    use lazyllama::runtime::validate::{CONFIG_INVALID, RUNTIME_CAPABILITY_MISSING};
    let doc = include_str!("../docs/cli.md");
    let row = doc
        .lines()
        .find(|l| l.starts_with("Codes of `unavailable`"))
        .expect("the list of codes");
    for code in [
        RUNTIME_NOT_FOUND,
        MODEL_NOT_FOUND,
        RUNTIME_CAPABILITY_MISSING,
        CONFIG_INVALID,
    ] {
        assert!(row.contains(&format!("`{code}`")), "{code}: {row}");
    }
}
