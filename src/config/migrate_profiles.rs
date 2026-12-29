//! One router INI section as a v2 profile (REQ-CFG-010/AC1, AC2). A key becomes a registry
//! param when the preset generated from that param reads back as the same key and value, else
//! an `extra_args` entry that does. A key neither can carry exactly is an error: nothing is
//! dropped or reworded (INV-03, INV-10).
use super::ini::{IniKey, IniSection, ini_error};
use super::schema_v2_defs::Profile;
use super::validation::ConfigError;
use crate::model::params::{self, FlagSpec, Kind, ParamSpec};
use crate::runtime::resolved::resolve_args;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// A profile read from a router section: what the INI says, before the v1 entry is merged in.
pub(super) struct SectionProfile {
    pub model: PathBuf,
    pub extra_args: Vec<String>,
    pub params: BTreeMap<String, toml::Value>,
    pub notes: Vec<String>,
}

/// The param whose primary flag is `--key`, or (not for a boolean, whose short forms can mean
/// the negation) whose alias is `-key` or `--key`. The flag is a plain `--flag` spelling.
fn find_spec(key: &str) -> Option<(&'static ParamSpec, bool)> {
    let long = format!("--{key}");
    let short = format!("-{key}");
    params::PARAMS.iter().find_map(|s| {
        if matches!(s.flag, FlagSpec::Flag(f) if f == long) {
            return Some((s, false));
        }
        let alias = s.kind != Kind::Bool && s.aliases.iter().any(|a| *a == long || *a == short);
        alias.then_some((s, true))
    })
}

/// The registry params the `[*]` keys set, so a short spelling in a section cannot sit beside
/// the same setting under another spelling in the globals.
pub(super) fn global_params(globals: &[IniKey]) -> BTreeSet<&'static str> {
    globals
        .iter()
        .filter_map(|g| find_spec(&g.key).map(|(s, _)| s.name))
        .collect()
}

fn typed(spec: &ParamSpec, value: &str) -> Option<toml::Value> {
    match spec.kind {
        Kind::Int { .. } => value.parse::<i64>().ok().map(toml::Value::Integer),
        Kind::Float => value.parse::<f64>().ok().map(toml::Value::Float),
        Kind::Bool => value.parse::<bool>().ok().map(toml::Value::Boolean),
        Kind::Enum | Kind::Path => Some(toml::Value::String(value.to_string())),
        Kind::List => Some(toml::Value::Array(
            value
                .split(',')
                .map(|i| toml::Value::String(i.to_string()))
                .collect(),
        )),
    }
}

fn trial(params: BTreeMap<String, toml::Value>, extra_args: Vec<String>) -> Profile {
    Profile {
        runtime: String::new(),
        model: PathBuf::new(),
        extra_args,
        process_env: BTreeMap::new(),
        serve: true,
        description: None,
        tags: Vec::new(),
        est_vram_gb: None,
        est_ram_gb: None,
        params,
    }
}

/// Does the profile give exactly `want` as its preset pairs?
fn reads_back(p: &Profile, want: &[(&str, &str)]) -> bool {
    resolve_args(p).is_ok_and(|a| {
        a.preset
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .eq(want.iter().copied())
    })
}

enum Mapped {
    Param(&'static str, toml::Value),
    Extra(Vec<String>),
}

fn map_key(
    file: &Path,
    section: &str,
    k: &IniKey,
    global_set: &BTreeSet<&'static str>,
) -> Result<Mapped, ConfigError> {
    let err = |expected: &str, found: String| {
        ini_error(
            file,
            k.line,
            &format!("[{section}] {}", k.key),
            expected,
            found,
        )
    };
    if let Some((spec, alias)) = find_spec(&k.key) {
        if matches!(spec.flag, FlagSpec::Variant(_)) {
            return Err(err(
                "a key the runtime's probed flag spelling decides (T4.7)",
                format!(
                    "`{}` is the `{}` param, whose flag differs by build",
                    k.key, spec.name
                ),
            ));
        }
        let primary = match spec.flag {
            FlagSpec::Flag(f) => f.trim_start_matches('-'),
            FlagSpec::Variant(_) | FlagSpec::Env(_) => &k.key,
        };
        if alias && global_set.contains(spec.name) {
            return Err(err(
                "one spelling for a setting that [*] also sets",
                format!(
                    "`{}` is the registry param `{}`; write it as `{primary}` in [*] and here",
                    k.key, spec.name
                ),
            ));
        }
        let value = typed(spec, &k.value);
        if let Some(v) = value.filter(|v| params::check(spec.name, v).is_ok()) {
            let p = trial([(spec.name.to_string(), v.clone())].into(), Vec::new());
            if reads_back(&p, &[(primary, &k.value)]) {
                return Ok(Mapped::Param(spec.name, v));
            }
        }
        // The off switch of a default-on feature is a valid `extra_args` entry; other registry
        // spellings are not (the typed param must be used), and the check below says so.
    }
    let flag = format!("--{}", k.key);
    let args = if k.value.starts_with('-') && k.value.parse::<f64>().is_err() || k.value.is_empty()
    {
        vec![format!("{flag}={}", k.value)]
    } else {
        vec![flag, k.value.clone()]
    };
    if let Err((flag, param)) = params::check_extra_args(&args) {
        return Err(err(
            "a value the registry param can write back exactly",
            format!(
                "`{}` maps to the registry param `{param}` (flag {flag}), but a preset \
                 generated from `{param}` would not read back as this line (value not shown)",
                k.key
            ),
        ));
    }
    if !reads_back(&trial(BTreeMap::new(), args.clone()), &[(&k.key, &k.value)]) {
        return Err(err(
            "a key and value a router preset line can carry",
            format!("`{}` (value not shown)", k.key),
        ));
    }
    Ok(Mapped::Extra(args))
}

/// Resolve a `model` path: used as written when absolute, else relative to the INI's directory.
fn model_path(
    file: &Path,
    section: &str,
    k: &IniKey,
    notes: &mut Vec<String>,
) -> Result<PathBuf, ConfigError> {
    if k.value.is_empty() || k.value.contains('$') || k.value.starts_with('~') {
        return Err(ini_error(
            file,
            k.line,
            &format!("[{section}] model"),
            "a plain model path (v2 expands `~` and `$VAR`, the router does not)",
            "an empty value, or one with `~` or `$`",
        ));
    }
    let p = Path::new(&k.value);
    if p.is_absolute() {
        return Ok(p.to_path_buf());
    }
    let dir = file.parent().unwrap_or_else(|| Path::new("."));
    notes.push(format!(
        "[{section}] model {:?} is relative; it now means {} (relative to the INI's directory)",
        k.value,
        dir.join(p).display()
    ));
    Ok(dir.join(p))
}

pub(super) fn section_profile(
    file: &Path,
    s: &IniSection,
    global_set: &BTreeSet<&'static str>,
) -> Result<SectionProfile, ConfigError> {
    let mut out = SectionProfile {
        model: PathBuf::new(),
        extra_args: Vec::new(),
        params: BTreeMap::new(),
        notes: Vec::new(),
    };
    let mut model = None;
    let mut param_line: BTreeMap<&'static str, (usize, String)> = BTreeMap::new();
    for k in &s.keys {
        if k.key == "model" {
            model = Some(model_path(file, &s.name, k, &mut out.notes)?);
            continue;
        }
        if params::is_sampler_key(&k.key) {
            out.notes.push(format!(
                "[{}] {}: a sampler setting, which a router preset ignores (each request \
                 carries its own); `config migrate` drops it",
                s.name, k.key
            ));
            continue;
        }
        match map_key(file, &s.name, k, global_set)? {
            Mapped::Param(name, v) => {
                if let Some((line, first)) = param_line.insert(name, (k.line, k.key.clone())) {
                    return Err(ini_error(
                        file,
                        k.line,
                        &format!("[{}] {}", s.name, k.key),
                        "one key per setting",
                        format!("`{}` and `{first}` (line {line}) both set `{name}`", k.key),
                    ));
                }
                out.params.insert(name.to_string(), v);
            }
            Mapped::Extra(a) => out.extra_args.extend(a),
        }
    }
    out.model = model.ok_or_else(|| {
        ini_error(
            file,
            s.line,
            &format!("[{}] model", s.name),
            "a `model = <path>` line: every router section becomes a profile",
            "no model key",
        )
    })?;
    Ok(out)
}
