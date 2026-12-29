//! What a switch will do, decided before anything is stopped: the target is probed, every
//! profile that the target would run is validated against it, and the change is planned
//! (REQ-PROF-005/AC1, REQ-RT-010/AC1). A refusal here leaves the running process untouched.
use super::backend::StartError;
use super::capability::CapabilitySet;
use super::facts::RuntimeFacts;
use super::fingerprint::Fingerprint;
use super::instances::Instances;
use super::on_request::start_profile;
use super::switch::{Change, SwitchError, Target, plan};
use super::validate::ServeMode;
use std::sync::Arc;
use tokio::sync::watch;

/// What was asked for, so it can be prepared again once the wait is over.
#[derive(Debug, Clone)]
enum Request {
    Profile(String),
    /// A client's request for the profile: it loads the model itself.
    Client(String),
    Runtime(String),
}

/// A planned switch: what it needs and what to run.
#[derive(Debug, Clone)]
pub struct Prepared {
    request: Request,
    /// Taken before the target is looked at: a stop from then on cancels the switch.
    pub(super) stop: watch::Receiver<u64>,
    pub change: Change,
    pub target: Target,
}

impl Prepared {
    /// Cancelled also by a stop since `stop` was taken, which is earlier than `self`'s own.
    pub(crate) fn since(mut self, stop: watch::Receiver<u64>) -> Prepared {
        self.stop = stop;
        self
    }

    /// The same request against the config and the resident unit as they are now.
    pub(super) async fn again(&self, i: &Arc<Instances>) -> Result<Prepared, SwitchError> {
        match &self.request {
            Request::Profile(id) => prepare_profile(i, id).await,
            Request::Client(id) => prepare_for_request(i, id).await,
            Request::Runtime(id) => prepare_runtime(i, id).await,
        }
    }
}

/// A start error that is a capability refusal keeps its code; any other is a refusal that says why.
pub(super) fn refuse(e: StartError) -> SwitchError {
    match e {
        StartError::Capability(c) => SwitchError::Capability(c),
        other => SwitchError::Refused(other),
    }
}

fn mode(router: bool) -> ServeMode {
    if router {
        ServeMode::Router
    } else {
        ServeMode::Single
    }
}

/// What profile `id` of `runtime` is judged by. A model reload works on the live process and
/// is judged by what that was started with; anything that restarts it is judged by the
/// configured file.
pub(super) async fn caps_for(
    i: &Arc<Instances>,
    runtime: &str,
    id: &str,
) -> Result<CapabilitySet, SwitchError> {
    let current = i.current_unit().await;
    let env_hash = i.unit_for(runtime, Some(id)).map_err(refuse)?.env_hash;
    let kept = i.live(runtime).filter(|l| {
        l.caps.has("native_router") && current.as_ref().is_some_and(|c| c.env_hash == env_hash)
    });
    match kept {
        Some(l) => Ok(l.caps.clone()),
        None => Ok(i.runtime_facts(runtime).await.map_err(refuse)?.caps),
    }
}

/// What `id` of `runtime` resolves against: the capabilities and the build of the process that
/// would hold it, the live one when there is one.
async fn holder_of(
    i: &Arc<Instances>,
    runtime: &str,
    id: &str,
) -> Result<(CapabilitySet, Option<Fingerprint>), SwitchError> {
    let caps = caps_for(i, runtime, id).await?;
    let build = match i.live(runtime) {
        Some(l) => l.fingerprint.clone(),
        None => i.runtime_facts(runtime).await.ok().map(|f| f.fingerprint),
    };
    Ok((caps, build))
}

/// The configured build of `runtime`, when it is another one than the live process's.
async fn rebuilt(i: &Arc<Instances>, runtime: &str) -> Option<RuntimeFacts> {
    i.live(runtime)?;
    // cached while the server file is unchanged: no probe of its own then
    let now = i.runtime_facts(runtime).await.ok()?;
    i.build_moved(runtime, &now).then_some(now)
}

/// Plan `profile apply <id>`: validate against the profile's runtime, resolve it, compare it
/// with what the process holds.
pub async fn prepare_profile(i: &Arc<Instances>, id: &str) -> Result<Prepared, SwitchError> {
    let stop = i.stop_signal();
    let cfg = i.config();
    let p = cfg
        .profiles
        .get(id)
        .ok_or_else(|| SwitchError::UnknownProfile(id.to_string()))?;
    let current = i.current_unit().await;
    let (caps, build) = holder_of(i, &p.runtime, id).await?;
    let router = caps.has("native_router");
    if router && i.main_cfg.router_ini.is_some() {
        return Err(SwitchError::OperatorPreset);
    }
    let backend = i.backend_of(&p.runtime).map_err(refuse)?;
    backend.validate_profile(p, cfg.runtimes.get(&p.runtime), &caps, mode(router))?;
    let unit = i.unit_for(&p.runtime, Some(id)).map_err(refuse)?;
    i.preflight_unit(&unit, &caps).map_err(refuse)?;
    let mut resolved = i.resolve_with(id, &caps, build.as_ref())?;
    let applied = i.applied().await;
    let mut change = match &current {
        None => Change::RestartProcess,
        Some(c) => {
            let hash = applied
                .as_ref()
                .filter(|(profile, _)| profile == id)
                .map(|(_, h)| h.as_str());
            plan(c, &resolved, hash)
        }
    };
    // Nothing but the build differs (REQ-PROF-009/AC1): only a new process can hold that, and it
    // is judged as the new build. A change of the profile itself reloads the model in the live
    // process, as before (REQ-PROF-003/AC1).
    if change == Change::None
        && let Some(now) = rebuilt(i, &p.runtime).await
    {
        let mode = mode(now.caps.has("native_router"));
        backend.validate_profile(p, cfg.runtimes.get(&p.runtime), &now.caps, mode)?;
        resolved = i.resolve_with(id, &now.caps, Some(&now.fingerprint))?;
        change = Change::RestartProcess;
    }
    // applied, but the router may hold another model by now (a proxy request loads one)
    if change == Change::None && router && !i.model_ready(id).await {
        change = Change::ReloadModel;
    }
    if change == Change::ReloadModel && !router {
        // A single-model server has its model on the command line: only a restart changes it.
        change = Change::RestartProcess;
    }
    let resolved_hash = resolved.resolved_hash.clone();
    let load = router.then(|| (id.to_string(), resolved_hash));
    Ok(Prepared {
        request: Request::Profile(id.to_string()),
        stop,
        change,
        target: Target { unit, load },
    })
}

/// `prepare_profile` for a client's request: the runtime is brought to the profile's env, and
/// the load is left to the request.
pub(super) async fn prepare_for_request(
    i: &Arc<Instances>,
    id: &str,
) -> Result<Prepared, SwitchError> {
    // here too, not only before the wait: a reload may have moved the profile meanwhile
    i.refuse_other_runtime(id).await?;
    let mut prepared = prepare_profile(i, id).await?;
    prepared.request = Request::Client(id.to_string());
    prepared.target.load = None;
    Ok(prepared)
}

/// Plan `runtime use <id>`: probe the runtime, validate every profile it would run, and switch
/// unless it is the active runtime and holds what the config gives now (REQ-RT-010/AC1).
pub async fn prepare_runtime(i: &Arc<Instances>, runtime: &str) -> Result<Prepared, SwitchError> {
    let stop = i.stop_signal();
    let cfg = i.config();
    if !cfg.runtimes.contains_key(runtime) {
        return Err(SwitchError::UnknownRuntime(runtime.to_string()));
    }
    let facts = i.runtime_facts(runtime).await.map_err(refuse)?;
    let router = facts.caps.has("native_router");
    let backend = i.backend_of(runtime).map_err(refuse)?;
    for (id, p) in cfg
        .profiles
        .iter()
        .filter(|(_, p)| p.runtime == runtime && p.serve)
    {
        let def = cfg.runtimes.get(runtime);
        let checked = backend.validate_profile(p, def, &facts.caps, mode(router));
        checked.map_err(|mut e| {
            for r in &mut e.reasons {
                *r = format!("profile {id:?}: {r}");
            }
            e
        })?;
    }
    let active = i.current_unit().await.filter(|c| c.runtime == runtime);
    // the active runtime keeps its resident profile, as `service restart` does
    let resident = active
        .as_ref()
        .and_then(|c| c.profile.as_deref())
        .filter(|id| cfg.profiles.get(*id).is_some_and(|p| p.runtime == runtime))
        .map(str::to_string)
        // with no router there is no start without a profile
        .or_else(|| start_profile(&cfg, runtime).filter(|_| !router));
    let unit = i.unit_for(runtime, resident.as_deref()).map_err(refuse)?;
    i.preflight_unit(&unit, &facts.caps).map_err(refuse)?;
    // another build or another config is a new process (REQ-RT-010/AC1)
    let unchanged = match &active {
        Some(c) => {
            !i.build_moved(runtime, &facts)
                && i.holds_config(c, &unit, &facts.caps).map_err(refuse)?
        }
        None => false,
    };
    Ok(Prepared {
        request: Request::Runtime(runtime.to_string()),
        stop,
        change: if unchanged {
            Change::None
        } else {
            Change::RestartProcess
        },
        target: Target { unit, load: None },
    })
}
