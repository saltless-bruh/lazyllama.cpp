//! Live config reload (REQ-CFG-011): SIGHUP and `POST /admin/config/reload` both end in
//! `reload_config`, which re-runs the loader the daemon used at startup, then swaps the config
//! and the labeled keys in one step. An invalid file changes nothing.
use super::runtime_identity::{HeldProfiles, RuntimeIdentity};
use super::server::Shared;
use crate::config::reload::{
    ReloadOutcome, START_INPUTS, apply, changed_profile, changed_start_inputs,
};
use crate::config::{self, ConfigError, ConfigV2, Profile, ResolvedKey};
use crate::proxy::keys::KeyStore;
use crate::runtime::external::External;
use crate::runtime::helper_board::HelperBoard;
use crate::runtime::instances::Instances;
use crate::runtime::resolved::effective_env;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::RwLock;

/// What `/v1/status.config` reports (REQ-CFG-011/AC2, AC3).
#[derive(Default)]
pub struct ConfigStatus {
    inner: Mutex<StatusInner>,
}

#[derive(Default)]
struct StatusInner {
    revision: u64,
    pending_restart: Vec<String>,
    /// The running config; `None` before the first reload.
    config: Option<Arc<ConfigV2>>,
    last_error: Option<String>,
    /// `daemon.fallback_profile` of the running config.
    fallback: Option<String>,
}

/// The `fallback_warning` of `/v1/status` (REQ-PROF-008/AC2). A profile is marked stable only
/// by the record of a completed validation workload (REQ-ORC-014), never by a load (INV-05).
fn fallback_warning(profile: Option<&str>, marked_stable: bool) -> Option<serde_json::Value> {
    let profile = profile.filter(|_| !marked_stable)?;
    Some(serde_json::json!({
        "profile": profile,
        "stable": false,
        "reason": "no validation workload has run on this profile; `runtime validate` does not \
                   set this mark, and this version cannot set it yet, so no action is needed",
    }))
}

/// The reload's list, corrected by what the daemon knows (REQ-CFG-011/AC3).
///
/// External mode: the daemon starts no runtime, and its status reads every runtime table from
/// the config as it is now, so no `runtimes.*` setting waits for a restart.
///
/// Managed mode, once a runtime was started: `server` and the start settings are pending
/// exactly while the process that runs holds other values than the config, whatever started
/// it: a stopped runtime starts with the configured ones. Before any start the list stands.
fn pending(s: &StatusInner, identity: &RuntimeIdentity, helpers: &HelperBoard) -> Vec<String> {
    let mut out = main_pending(s, identity);
    if let Some(cfg) = s.config.as_ref() {
        out.extend(helpers.pending_changes(&cfg.runtimes));
    }
    out
}

fn main_pending(s: &StatusInner, identity: &RuntimeIdentity) -> Vec<String> {
    let mut out = s.pending_restart.clone();
    let Some(cfg) = s.config.as_ref() else {
        return out;
    };
    let runtimes = &cfg.runtimes;
    if identity.is_external() {
        out.retain(|k| !k.starts_with("runtimes."));
        return out;
    }
    let Some(last) = identity.last_start() else {
        return out;
    };
    let is_key = |k: &str, keys: &[&str]| {
        k.strip_prefix("runtimes.")
            .and_then(|rest| rest.rsplit_once('.'))
            .is_some_and(|(_, key)| keys.contains(&key))
    };
    out.retain(|k| !is_key(k, &["server"]) && !is_key(k, &START_INPUTS));
    if let Some(held) = &last.held {
        out.retain(|k| !k.starts_with("profiles."));
        // a stopped runtime starts with the configured values
        if last.alive {
            out.extend(profiles_pending(cfg, &last.runtime, held));
        }
    }
    let id = &last.runtime;
    // a stopped runtime starts with the configured values
    let Some(now) = runtimes.get(id).filter(|_| last.alive) else {
        return out;
    };
    if now.server != last.server {
        out.insert(0, format!("runtimes.{id}.server"));
    }
    if let Some(held) = &last.def {
        out.extend(changed_start_inputs(id, held, now));
    }
    out
}

/// The profiles for which the process of `runtime` holds other values than `cfg`
/// (REQ-CFG-011/AC3): each that it holds, and each that its router's env group would serve.
/// A held one that moved to another group or runtime stays: while its model is resident, a
/// request is still answered with the old values.
fn profiles_pending(cfg: &ConfigV2, runtime: &str, held: &HeldProfiles) -> Vec<String> {
    let serves = |p: &Profile| {
        held.group.as_ref().is_some_and(|g| {
            p.runtime == runtime
                && effective_env(cfg, &g.daemon_env, runtime, Some(p))
                    .is_ok_and(|(env, _)| env.hash() == g.env_hash)
        })
    };
    let ids: BTreeSet<&String> = held
        .profiles
        .keys()
        .chain(
            cfg.profiles
                .iter()
                .filter(|(_, p)| serves(p))
                .map(|(id, _)| id),
        )
        .collect();
    ids.into_iter()
        .flat_map(|id| changed_profile(id, held.profiles.get(id), cfg.profiles.get(id)))
        .collect()
}

impl ConfigStatus {
    fn lock(&self) -> std::sync::MutexGuard<'_, StatusInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The revision counter, bumped on every applied reload (0 = the startup config).
    fn applied(
        &self,
        raw: Vec<String>,
        cfg: Arc<ConfigV2>,
        identity: &RuntimeIdentity,
        helpers: &HelperBoard,
    ) -> (u64, Vec<String>) {
        let mut s = self.lock();
        s.revision += 1;
        s.fallback = cfg.daemon.fallback_profile.clone();
        s.pending_restart = raw;
        s.config = Some(cfg);
        s.last_error = None;
        (s.revision, pending(&s, identity, helpers))
    }

    /// The fallback profile of the startup config; a reload brings its own.
    fn set_fallback(&self, profile: Option<String>) {
        self.lock().fallback = profile;
    }

    pub(super) fn fallback_warning(&self) -> Option<serde_json::Value> {
        // Nothing writes a stable mark yet: the validation workload record arrives in P5
        // (REQ-ORC-014), and P5 passes it in here.
        fallback_warning(self.lock().fallback.as_deref(), false)
    }

    fn rejected(&self, error: String) {
        self.lock().last_error = Some(error);
    }

    pub fn snapshot(&self, identity: &RuntimeIdentity, helpers: &HelperBoard) -> serde_json::Value {
        let s = self.lock();
        serde_json::json!({
            "revision": s.revision,
            "pending_restart": pending(&s, identity, helpers),
            "last_error": s.last_error,
        })
    }
}

/// An applied reload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reloaded {
    pub revision: u64,
    pub pending_restart: Vec<String>,
}

/// Everything a reload needs: where the config came from, what runs now, and what to swap.
pub struct ReloadCtx {
    flag: Option<PathBuf>,
    /// What the process started with: the baseline for pending-restart settings.
    startup: ConfigV2,
    current: RwLock<Arc<ConfigV2>>,
    keys: Arc<KeyStore>,
    shared: Arc<Shared>,
    /// One reload at a time, so two triggers cannot interleave their compare and swap.
    gate: tokio::sync::Mutex<()>,
    /// One config edit at a time (read, change, write, reload), so no edit is lost.
    pub(super) edit: tokio::sync::Mutex<()>,
    /// The managed runtime, which starts and switches from the running config.
    instances: std::sync::OnceLock<Arc<Instances>>,
    /// External mode: the report of the configured runtimes follows the running config.
    external: std::sync::OnceLock<Arc<External>>,
    /// The control API's profile table, swapped on a reload so `serve` and model paths apply.
    catalog: std::sync::OnceLock<crate::proxy::Catalog>,
}

impl ReloadCtx {
    pub fn new(
        flag: Option<PathBuf>,
        current: ConfigV2,
        keys: Arc<KeyStore>,
        shared: Arc<Shared>,
    ) -> Arc<Self> {
        keys.set_require_auth(current.security.require_auth);
        shared
            .config
            .set_fallback(current.daemon.fallback_profile.clone());
        Arc::new(Self {
            flag,
            startup: current.clone(),
            current: RwLock::new(Arc::new(current)),
            keys,
            shared,
            gate: tokio::sync::Mutex::new(()),
            edit: tokio::sync::Mutex::new(()),
            instances: std::sync::OnceLock::new(),
            external: std::sync::OnceLock::new(),
            catalog: std::sync::OnceLock::new(),
        })
    }

    /// Give the reload the control API's profile table (set once, when the API is built).
    pub fn attach_catalog(&self, catalog: crate::proxy::Catalog) {
        // ignored: a second attach would be the same table; the first one stays
        let _ = self.catalog.set(catalog);
    }

    /// Give the reload the managed runtime (set once).
    pub fn attach_instances(&self, instances: Arc<Instances>) {
        // ignored: a second attach would be the same instances; the first one stays
        let _ = self.instances.set(instances);
    }

    /// Give the reload the external-mode report (set once).
    pub fn attach_external(&self, external: Arc<External>) {
        // ignored: as above
        let _ = self.external.set(external);
    }

    /// The key table the proxy checks.
    pub fn keys(&self) -> Arc<KeyStore> {
        self.keys.clone()
    }

    /// The file the config was read from: the same resolution the loader used.
    pub fn config_path(&self) -> PathBuf {
        config::resolve_path(self.flag.as_deref(), &|k| std::env::var(k).ok()).0
    }

    /// The running config.
    pub async fn config(&self) -> Arc<ConfigV2> {
        self.current.read().await.clone()
    }
}

/// The file loaded in full: the config, its token, its keys. The error is boxed because
/// `ConfigError` is large.
fn load_all(
    flag: Option<PathBuf>,
) -> Result<(ConfigV2, Vec<ResolvedKey>, Vec<String>), Box<ConfigError>> {
    let env = |k: &str| std::env::var(k).ok();
    let loaded = config::load(flag.as_deref(), &env).map_err(Box::new)?;
    let mut notes = loaded.notes.clone();
    config::resolve_control_token_v2(&loaded.config, &loaded.path, &env, &mut notes)
        .map_err(Box::new)?;
    let keys = config::resolve_keys(&loaded.config, &loaded.path, &env).map_err(Box::new)?;
    // External mode: a broken upstream key source rejects the reload. The value is not taken:
    // the running key stays until a restart.
    let mode = crate::runtime::effective_mode(&loaded.config, "").0;
    if matches!(mode, crate::runtime::Mode::External { .. }) {
        config::resolve_upstream_key(&loaded.config, &loaded.path, &env, &mut notes)
            .map_err(Box::new)?;
    }
    Ok((loaded.config, keys, notes))
}

/// Reload the config. `Ok` carries the new revision and the settings that need a restart;
/// `Err` carries the validation error text and leaves the running config untouched.
pub async fn reload_config(ctx: &ReloadCtx) -> Result<Reloaded, String> {
    let _one_at_a_time = ctx.gate.lock().await;
    let flag = ctx.flag.clone();
    let loaded = match tokio::task::spawn_blocking(move || load_all(flag)).await {
        Ok(l) => l,
        Err(e) => return Err(reject(ctx, format!("the reload task failed: {e}"))),
    };
    let current = ctx.config().await;
    let (next, keys, notes) = match loaded {
        Ok((mut cfg, keys, notes)) => {
            // Fixed at startup: the upstream key (minted, or read from its source) and the
            // router base the proxy was built with, so a reload keeps them.
            cfg.legacy.infer_bearer = current.legacy.infer_bearer.clone();
            cfg.legacy.router_base = current.legacy.router_base.clone();
            (Ok(cfg), Some(keys), notes)
        }
        Err(e) => (Err(*e), None, Vec::new()),
    };
    let new_cfg = next.as_ref().ok().cloned();
    match (apply(&ctx.startup, next), new_cfg, keys) {
        (ReloadOutcome::Applied { pending_restart }, Some(cfg), Some(keys)) => {
            for n in notes {
                ctx.shared.log(format!(">>> CONFIG: {n}"));
            }
            ctx.keys.replace(keys, cfg.security.require_auth);
            if let Some(catalog) = ctx.catalog.get() {
                let managed = ctx.shared.mode == super::server::RuntimeModeName::Managed;
                catalog.replace(crate::startup::profile_metas(&cfg, managed));
            }
            let cfg = Arc::new(cfg);
            if let Some(i) = ctx.instances.get() {
                i.set_config(cfg.clone());
            }
            if let Some(e) = ctx.external.get() {
                e.set_config(cfg.clone());
            }
            *ctx.current.write().await = cfg;
            let running = ctx.current.read().await.clone();
            let (revision, pending_restart) = ctx.shared.config.applied(
                pending_restart,
                running,
                &ctx.shared.identity,
                &ctx.shared.helpers,
            );
            let pending = if pending_restart.is_empty() {
                "none".to_string()
            } else {
                pending_restart.join(", ")
            };
            ctx.shared.log(format!(
                "config reloaded: revision {revision}, pending restart: {pending}"
            ));
            Ok(Reloaded {
                revision,
                pending_restart,
            })
        }
        (ReloadOutcome::Rejected { error }, _, _) => Err(reject(ctx, error)),
        (ReloadOutcome::Applied { .. }, _, _) => Err(reject(
            ctx,
            "internal: a valid config came without its keys".to_string(),
        )),
    }
}

fn reject(ctx: &ReloadCtx, error: String) -> String {
    ctx.shared.log(format!(
        "config reload rejected (running config kept): {error}"
    ));
    ctx.shared.config.rejected(error.clone());
    error
}

/// Reload on every SIGHUP. The handler is installed before this returns, so a signal sent as
/// soon as the daemon is ready is never lost to the default action.
pub fn watch_sighup(ctx: Arc<ReloadCtx>) -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut hup = signal(SignalKind::hangup())?;
    tokio::spawn(async move {
        while hup.recv().await.is_some() {
            // ignored: reload_config already logged the outcome and recorded it in the status
            let _ = reload_config(&ctx).await;
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::fallback_warning;

    /// Verifies: REQ-PROF-008/AC2
    #[test]
    fn only_a_marked_stable_fallback_profile_is_not_warned_about() {
        assert!(fallback_warning(Some("B"), false).is_some());
        assert!(fallback_warning(Some("B"), true).is_none());
        assert!(fallback_warning(None, false).is_none());
    }
}
