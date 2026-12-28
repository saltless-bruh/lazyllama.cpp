//! `lazyllama config migrate` (REQ-CFG-010): convert the v1 config file to v2 in place.
use super::output::{Exit, outln};
use crate::config::{self, migrate};
use crate::runtime::validate;
use serde_json::json;
use std::path::Path;

/// Migrate the config at `flag` (or the default path). Exit 0 on success, 2 when the file
/// cannot be migrated; a refusal writes nothing.
pub async fn run(flag: Option<&Path>, router_ini: Option<&Path>, json_out: bool) -> Exit {
    let env = |k: &str| std::env::var(k).ok();
    let (path, _) = config::resolve_path(flag, &env);
    match migrate::write(&path, router_ini, &env) {
        Ok(mut r) => {
            r.notes.extend(refused_globals(&path, &env).await);
            if json_out {
                outln(json!({
                    "migrated": path.display().to_string(),
                    "backup": r.backup.display().to_string(),
                    "router_ini_backup": r.router_ini_backup.as_ref().map(|p| p.display().to_string()),
                    "notes": r.notes,
                }));
            } else {
                outln(format!("migrated {} to schema v2", path.display()));
                outln(format!("backup: {}", r.backup.display()));
                if let Some(b) = &r.router_ini_backup {
                    outln(format!("router.ini copy: {}", b.display()));
                }
                for n in &r.notes {
                    outln(format!("note: {n}"));
                }
            }
            Exit::Ok
        }
        Err(e) => {
            if json_out {
                outln(json!({ "migrated": false, "error": e.to_string() }));
            } else {
                eprintln!("lazyllama: config not migrated (CONFIG_INVALID)\n{e}");
            }
            Exit::Usage
        }
    }
}

/// The `[*]` keys of the migrated file that `check_extra`'s rule would not take, judged by the
/// runtime's own `--help`. They stay in the file: the operator decides.
async fn refused_globals(path: &Path, env: config::Env<'_>) -> Vec<String> {
    let cfg = match config::load(Some(path), env) {
        Ok(l) => l.config,
        Err(e) => return vec![format!("[*] keys not checked: {e}")],
    };
    let mut notes = Vec::new();
    for (id, def) in cfg
        .runtimes
        .iter()
        .filter(|(_, d)| !d.preset_globals.is_empty())
    {
        match super::config_check::probed(&cfg, id).await {
            Ok(caps) if !caps.has("native_router") => {}
            Ok(caps) => notes.extend(def.preset_globals.keys().filter_map(|key| {
                validate::refused_key(key, &caps).map(|why| {
                    format!("[*] {key}: {why}; the router may ignore or refuse it, check it")
                })
            })),
            Err(e) => notes.push(format!(
                "[*] keys not checked against the help of runtime {id:?}: {e}"
            )),
        }
    }
    notes
}
