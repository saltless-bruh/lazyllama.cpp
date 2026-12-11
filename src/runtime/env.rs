//! The hermetic runtime environment (REQ-RT-021): an empty environment plus an allowlist from
//! the daemon's own environment, plus the runtime's `env`, plus the profile's `process_env`
//! (later wins). Nothing else reaches the runtime, so an ambient `LLAMA_ARG_*` can never change
//! what a profile means (INV-14).
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Variables copied from the daemon's environment.
const ALLOWED: &[&str] = &["PATH", "HOME", "LANG", "TZ"];
/// Prefix of the locale variables copied from the daemon's environment.
const ALLOWED_PREFIX: &str = "LC_";
/// Families that configure the runtime. When the daemon has them, they are dropped and logged.
const AMBIENT_FAMILIES: &[&str] = &["LLAMA_ARG_", "GGML_", "MOE_"];

/// The environment a runtime process gets, exactly.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EffectiveEnv(BTreeMap<String, String>);

impl EffectiveEnv {
    pub fn vars(&self) -> &BTreeMap<String, String> {
        &self.0
    }

    /// SHA-256 over the sorted `k=v` lines (REQ-PROF-009, REQ-PROF-011).
    pub fn hash(&self) -> [u8; 32] {
        let mut h = Sha256::new();
        for (k, v) in &self.0 {
            h.update(k.as_bytes());
            h.update(b"=");
            h.update(v.as_bytes());
            h.update(b"\n");
        }
        h.finalize().into()
    }
}

/// Lower-case hex of a digest.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The daemon's environment as text pairs; entries that are not valid UTF-8 are skipped, as
/// they could never match an allowlist name.
pub fn daemon_env() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

fn allowed(name: &str) -> bool {
    ALLOWED.contains(&name) || name.starts_with(ALLOWED_PREFIX)
}

fn ambient_family(name: &str) -> bool {
    AMBIENT_FAMILIES.iter().any(|p| name.starts_with(p))
}

/// Build the effective env. The second value holds one warning per ambient `LLAMA_ARG_*`,
/// `GGML_*` or `MOE_*` variable of the daemon that is not configured; it names the variable
/// and never its value.
pub fn build(
    daemon_env: &[(String, String)],
    runtime_env: &BTreeMap<String, String>,
    process_env: &BTreeMap<String, String>,
) -> (EffectiveEnv, Vec<String>) {
    let mut out: BTreeMap<String, String> = daemon_env
        .iter()
        .filter(|(k, _)| allowed(k))
        .cloned()
        .collect();
    out.extend(runtime_env.iter().map(|(k, v)| (k.clone(), v.clone())));
    out.extend(process_env.iter().map(|(k, v)| (k.clone(), v.clone())));
    let mut warnings: Vec<String> = daemon_env
        .iter()
        .map(|(k, _)| k)
        .filter(|k| ambient_family(k) && !runtime_env.contains_key(*k) && !process_env.contains_key(*k))
        .map(|k| {
            format!(
                "the daemon environment has {k}; it is not passed to the runtime. Set it in the runtime env to pass it"
            )
        })
        .collect();
    warnings.sort();
    warnings.dedup();
    (EffectiveEnv(out), warnings)
}
