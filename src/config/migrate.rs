//! v1 → v2 config migration (REQ-CFG-010). `to_v2` is the one mapping: the loader runs it in
//! memory for a v1 file (REQ-MIG-007/AC7) and `config migrate` runs it and writes the result.
use super::ini::{self, ini_error};
use super::migrate_profiles::{global_params, section_profile};
use super::schema::{ConfigV1, DEFAULT_CONTROL_PORT, DEFAULT_UPSTREAM_PORT, SCHEMA_VERSION_V2};
use super::schema_v2::{
    ConfigV2, DaemonCfg, LegacyV1, OracleCfg, SecurityCfg, StorageCfg, UpstreamCfg,
};
use super::schema_v2_defs::{Channel, Profile, RUNTIME_TYPE_LLAMA_CPP, RuntimeDef};
use super::validation::ConfigError;
use super::validation_v2::id_ok;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub use super::migrate_write::{MigrateReport, write};

/// The runtime id every migrated profile refers to: v1 has exactly one runtime.
pub const V1_RUNTIME_ID: &str = "default";

/// The text and the path of a router preset INI.
#[derive(Debug, Clone, Copy)]
pub struct RouterIni<'a> {
    pub text: &'a str,
    pub path: &'a Path,
}

fn loopback(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost")
        || h.parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback())
}

fn runtime_def(server: &str) -> RuntimeDef {
    RuntimeDef {
        kind: RUNTIME_TYPE_LLAMA_CPP.to_string(),
        server: PathBuf::from(server),
        bench: None,
        moe_trace: None,
        root: None,
        branch: None,
        repository: None,
        env: BTreeMap::new(),
        capability_overrides: BTreeMap::new(),
        channel: Channel::Stable,
        previous: None,
        preset_globals: BTreeMap::new(),
    }
}

/// Everything v1 has except the router INI.
fn base(v1: &ConfigV1) -> ConfigV2 {
    let mut runtimes = BTreeMap::new();
    let default_runtime = v1.llama_server.as_deref().map(|server| {
        runtimes.insert(V1_RUNTIME_ID.to_string(), runtime_def(server));
        V1_RUNTIME_ID.to_string()
    });
    let profiles = v1
        .profiles
        .iter()
        .map(|(id, p)| {
            let profile = Profile {
                runtime: V1_RUNTIME_ID.to_string(),
                model: PathBuf::from(&p.model),
                extra_args: Vec::new(),
                process_env: BTreeMap::new(),
                serve: true,
                description: None,
                tags: Vec::new(),
                est_vram_gb: p.est_vram_gb,
                est_ram_gb: p.est_ram_gb,
                params: BTreeMap::new(),
            };
            (id.clone(), profile)
        })
        .collect();
    let d = DaemonCfg::default();
    ConfigV2 {
        schema_version: SCHEMA_VERSION_V2,
        daemon: DaemonCfg {
            port: v1.control_port.unwrap_or(DEFAULT_CONTROL_PORT),
            default_runtime,
            fallback_profile: None,
            preload_profile: v1.preload_profile.clone(),
            runtime_process_mode: v1.runtime_process_mode,
            service_name: v1.service_name.clone(),
            max_body_bytes: v1.max_body_bytes.unwrap_or(d.max_body_bytes),
            allow_query_token: v1.allow_query_token.unwrap_or(false),
            timeouts: v1.timeouts.clone(),
            process: v1.process.clone(),
        },
        // v1 never required auth: a token was optional. v2's default does not apply to a v1 file.
        security: SecurityCfg {
            require_auth: false,
            control_token_env: v1.control_token_env.clone(),
            control_token_file: v1.control_token_file.clone(),
            client_key_env: v1.client_key_env.clone(),
            keys: Vec::new(),
        },
        storage: StorageCfg::default(),
        upstream: UpstreamCfg {
            port: v1.port.unwrap_or(DEFAULT_UPSTREAM_PORT),
            ..UpstreamCfg::default()
        },
        oracle: OracleCfg {
            reserve_vram_gb: v1.reserve_vram_gb,
            reserve_ram_gb: v1.reserve_ram_gb,
        },
        runtimes,
        profiles,
        helpers: BTreeMap::new(),
        remote: toml::Table::new(),
        scheduler: toml::Table::new(),
        telemetry: toml::Table::new(),
        legacy: LegacyV1 {
            host: v1.host.clone(),
            default_ngl: v1.default_ngl,
            default_ctx: v1.default_ctx,
            router_base: v1.router_base.clone(),
            router_ini: v1.router_ini.clone(),
            control_token: v1.control_token.clone(),
            infer_bearer: v1.infer_bearer.clone(),
            offload_profiles: v1
                .profiles
                .iter()
                .filter(|(_, p)| p.offload)
                .map(|(id, _)| id.clone())
                .collect(),
        },
    }
}

/// What a key that v2 has no place for says. Never a secret value.
fn v1_notes(v1: &ConfigV1) -> Vec<String> {
    let mut n = Vec::new();
    let drop = "`config migrate` drops it";
    if v1.default_ngl.is_some() {
        n.push(format!(
            "default_ngl: no v2 key; {drop} (set `ngl` on a profile)"
        ));
    }
    if v1.default_ctx.is_some() {
        n.push(format!(
            "default_ctx: no v2 key; {drop} (set `ctx_size` on a profile)"
        ));
    }
    if let Some(h) = v1.host.as_deref().filter(|h| *h != "127.0.0.1") {
        n.push(format!(
            "host: no v2 key; v2 always connects to 127.0.0.1, not {h:?}; {drop}"
        ));
    }
    if v1.router_base.is_some() {
        n.push(format!(
            "router_base: no v2 key (the runtime is at 127.0.0.1:<upstream.port>); {drop}"
        ));
    }
    if v1.router_ini.is_some() {
        n.push(format!(
            "router_ini: its sections become profiles and v2 generates the preset into the \
             state dir; {drop}, and the INI file is never changed"
        ));
    }
    for (id, p) in &v1.profiles {
        if p.offload {
            n.push(format!(
                "profiles.{id}.offload: no v2 key; {drop} (set `override_tensor` or `n_cpu_moe`)"
            ));
        }
    }
    if v1.infer_bearer.is_some() {
        n.push(
            "infer_bearer: a literal secret in config.toml is deprecated; to move to v2, remove \
             it, run `config migrate`, then set `upstream.api_key_env` or `upstream.api_key_file` \
             (REQ-SEC-003)"
                .into(),
        );
    }
    if v1.control_token.is_some() {
        n.push(
            "control_token: a literal secret in config.toml is deprecated; set \
             `control_token_env` or `control_token_file` (REQ-SEC-003)"
                .into(),
        );
    }
    n
}

/// A section name must be usable as a profile ID.
fn check_section_id(ini_file: &Path, s: &ini::IniSection) -> Result<(), ConfigError> {
    if id_ok(&s.name) {
        return Ok(());
    }
    Err(ini_error(
        ini_file,
        s.line,
        &format!("profiles.{}", s.name),
        "a section name usable as a profile ID: [A-Za-z0-9][A-Za-z0-9._-]{0,63}",
        format!("{:?}", s.name),
    ))
}

/// A router section becomes the profile of the same name; IDs are unique ignoring ASCII case
/// (CR-14) across the sections and the v1 profiles.
fn check_section_ids(ini_file: &Path, ini: &ini::Ini, v1: &ConfigV1) -> Result<(), ConfigError> {
    let mut seen: BTreeMap<String, (&str, usize)> = BTreeMap::new();
    for s in &ini.sections {
        if let Some((first, line)) = seen.insert(s.name.to_ascii_lowercase(), (&s.name, s.line)) {
            return Err(ini_error(
                ini_file,
                s.line,
                &format!("profiles.{}", s.name),
                "profile IDs unique ignoring ASCII case (CONFIG_INVALID)",
                format!("`{first}` (line {line}) and `{}` (line {})", s.name, s.line),
            ));
        }
    }
    for id in v1.profiles.keys() {
        if let Some((name, line)) = seen.get(&id.to_ascii_lowercase())
            && *name != id
        {
            return Err(ini_error(
                ini_file,
                *line,
                &format!("profiles.{id}"),
                "profile IDs unique ignoring ASCII case (CONFIG_INVALID)",
                format!("router section `{name}` and v1 profile `{id}`"),
            ));
        }
    }
    Ok(())
}

/// An INI part the in-memory load cannot represent: a warning, and the section stays as the
/// v1 file had it (the router still reads the file), so a v1 install keeps starting.
fn skipped(e: &ConfigError, what: &str) -> String {
    format!(
        "router_ini: {what} is not read as a profile ({e}); the router still serves it from the \
         file, and `config migrate` refuses until it is fixed"
    )
}

fn add_router_profiles(
    cfg: &mut ConfigV2,
    v1: &ConfigV1,
    ri: RouterIni<'_>,
    notes: &mut Vec<String>,
    strict: bool,
) -> Result<(), ConfigError> {
    let ini = match ini::parse(ri.text, ri.path) {
        Ok(i) => i,
        Err(e) if !strict => {
            notes.push(skipped(&e, "the file"));
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    check_section_ids(ri.path, &ini, v1)?;
    if strict {
        super::secret_literal::check_ini(&ini, ri.path)?;
    }
    let globals = if strict {
        preset_globals(&ini.globals, notes)
    } else {
        // the router reads its own INI, which stays in charge: nothing is written from these,
        // so they are not judged and a v1 install keeps starting (REQ-MIG-007)
        BTreeMap::new()
    };
    let global_set = global_params(&ini.globals);
    for s in &ini.sections {
        let sp = match check_section_id(ri.path, s)
            .and_then(|()| section_profile(ri.path, s, &global_set))
        {
            Ok(sp) => sp,
            Err(e) if !strict => {
                notes.push(skipped(&e, &format!("section [{}]", s.name)));
                continue;
            }
            Err(e) => return Err(e),
        };
        notes.extend(sp.notes);
        let old = v1.profiles.get(&s.name);
        if let Some(o) = old
            && Path::new(&o.model) != sp.model
        {
            notes.push(format!(
                "profiles.{}.model: the v1 entry says {:?}; the router section's {} is what \
                 runs, so it is used",
                s.name,
                o.model,
                sp.model.display()
            ));
        }
        cfg.profiles.insert(
            s.name.clone(),
            Profile {
                runtime: V1_RUNTIME_ID.to_string(),
                model: sp.model,
                extra_args: sp.extra_args,
                process_env: BTreeMap::new(),
                serve: true,
                description: None,
                tags: Vec::new(),
                est_vram_gb: old.and_then(|o| o.est_vram_gb),
                est_ram_gb: old.and_then(|o| o.est_ram_gb),
                params: sp.params,
            },
        );
    }
    match cfg.runtimes.get_mut(V1_RUNTIME_ID) {
        Some(rt) => {
            rt.preset_globals = globals;
        }
        None if !ini.globals.is_empty() => notes.push(
            "router_ini [*]: llama_server is not set, so there is no runtime to carry the \
             global keys"
                .into(),
        ),
        None => {}
    }
    Ok(())
}

/// The `[*]` keys that become the runtime's `preset_globals`: a sampler key is left out with a
/// note, as in a section.
fn preset_globals(keys: &[ini::IniKey], notes: &mut Vec<String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for g in keys {
        if crate::model::params::is_sampler_key(&g.key) {
            notes.push(format!(
                "[*] {}: a sampler setting, which a router preset ignores (each request carries \
                 its own); `config migrate` drops it",
                g.key
            ));
            continue;
        }
        out.insert(g.key.clone(), g.value.clone());
    }
    out
}

/// Convert a v1 config. `config_file` names the file in diagnostics; `router_ini` is the
/// preset INI the v1 config points at, if any. Pure: reads and writes nothing.
pub fn to_v2(
    v1: &ConfigV1,
    config_file: &Path,
    router_ini: Option<RouterIni<'_>>,
) -> Result<(ConfigV2, Vec<String>), ConfigError> {
    convert(v1, config_file, router_ini, true)
}

/// The conversion the loader runs for an unmigrated v1 file (REQ-MIG-007/AC7): the same
/// mapping, but a router INI part it cannot represent is a warning in the notes instead of an
/// error, so the install starts as it did before. Case-only duplicate IDs stay errors.
pub fn to_v2_lenient(
    v1: &ConfigV1,
    config_file: &Path,
    router_ini: Option<RouterIni<'_>>,
) -> Result<(ConfigV2, Vec<String>), ConfigError> {
    convert(v1, config_file, router_ini, false)
}

/// An address or a plain host name can hold no secret and says what to change.
fn shown_host(host: &str) -> String {
    let name_part = |l: &str| {
        let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        l.len() <= 20 && l.chars().all(plain)
    };
    let name = host.contains('.') && host.split('.').all(name_part);
    if name || host.parse::<std::net::IpAddr>().is_ok() {
        format!("{host:?}")
    } else {
        "another name (not shown)".to_string()
    }
}

fn convert(
    v1: &ConfigV1,
    config_file: &Path,
    router_ini: Option<RouterIni<'_>>,
    strict: bool,
) -> Result<(ConfigV2, Vec<String>), ConfigError> {
    if let Some(h) = v1.host.as_deref().filter(|h| !loopback(h)) {
        let mut e = ConfigError::at(
            config_file,
            "host",
            "a loopback address (127.0.0.1, ::1, localhost)",
            shown_host(h),
        );
        e.hint =
            Some("LazyLlama binds loopback only; remove `host` or use a loopback value".into());
        return Err(e);
    }
    let mut cfg = base(v1);
    let mut notes = v1_notes(v1);
    if let Some(ri) = router_ini {
        add_router_profiles(&mut cfg, v1, ri, &mut notes, strict)?;
    }
    Ok((cfg, notes))
}
