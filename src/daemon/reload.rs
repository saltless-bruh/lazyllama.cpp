//! Live config reload (REQ-CFG-011): SIGHUP and `POST /admin/config/reload` both end in
//! `reload_config`, which re-runs the loader the daemon used at startup, then swaps the config
//! and the labeled keys in one step. An invalid file changes nothing.
use super::runtime_identity::RuntimeIdentity;
use super::server::Shared;
use crate::config::reload::{ReloadOutcome, apply};
use crate::config::{self, ConfigError, ConfigV2, ResolvedKey};
use crate::proxy::keys::KeyStore;
use crate::runtime::external::External;
use crate::runtime::instances::Instances;
use std::collections::BTreeMap;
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
    /// The `server` of each runtime in the running config; `None` before the first reload.
    servers: Option<BTreeMap<String, PathBuf>>,
    last_error: Option<String>,
}

/// Once a runtime was started, `runtimes.<id>.server` is pending exactly while the process that
/// runs is not the configured file, whatever started it: a stopped runtime starts the configured
/// one (REQ-CFG-011/AC3). Before any start, and in external mode, the reload's list stands.
fn pending(s: &StatusInner, identity: &RuntimeIdentity) -> Vec<String> {
    let mut out = s.pending_restart.clone();
    let servers = s.servers.as_ref().filter(|_| !identity.is_external());
    let (Some(servers), Some((id, started, alive))) = (servers, identity.started_server()) else {
        return out;
    };
    let is_server = |k: &str| {
        k.strip_prefix("runtimes.")
            .is_some_and(|rest| rest.ends_with(".server"))
    };
    out.retain(|k| !is_server(k));
    if alive
        && servers
            .get(&id)
            .is_some_and(|configured| configured != &started)
    {
        out.insert(0, format!("runtimes.{id}.server"));
    }
    out
}

impl ConfigStatus {
    fn lock(&self) -> std::sync::MutexGuard<'_, StatusInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The revision counter, bumped on every applied reload (0 = the startup config).
    fn applied(
        &self,
        raw: Vec<String>,
        cfg: &ConfigV2,
        identity: &RuntimeIdentity,
    ) -> (u64, Vec<String>) {
        let mut s = self.lock();
        s.revision += 1;
        s.pending_restart = raw;
        let servers = cfg.runtimes.iter();
        s.servers = Some(
            servers
                .map(|(k, v)| (k.clone(), v.server.clone()))
                .collect(),
        );
        s.last_error = None;
        (s.revision, pending(&s, identity))
    }

    fn rejected(&self, error: String) {
        self.lock().last_error = Some(error);
    }

    pub fn snapshot(&self, identity: &RuntimeIdentity) -> serde_json::Value {
        let s = self.lock();
        serde_json::json!({
            "revision": s.revision,
            "pending_restart": pending(&s, identity),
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
            ctx.keys.replace(keys);
            ctx.keys.set_require_auth(cfg.security.require_auth);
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
            let (revision, pending_restart) =
                ctx.shared
                    .config
                    .applied(pending_restart, &running, &ctx.shared.identity);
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
