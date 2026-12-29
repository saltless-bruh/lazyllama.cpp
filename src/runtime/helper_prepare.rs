//! What is looked at before a helper process is started (REQ-RT-023/AC3): its model, what its
//! runtime can do, its env and its port.
use super::backend::Backend;
use super::capability::CapabilitySet;
use super::helper_instances::Helper;
use super::helper_launch::{helper_env, refusal, role_args};
use super::launch::{LaunchSpec, single_model_args};
use super::validate::ServeMode;
use crate::config::{self, ConfigV2, availability};
use crate::error::ErrorCode;
use std::sync::Arc;

pub(super) type Prepared = (Arc<dyn Backend>, LaunchSpec, Option<config::RuntimeDef>);

/// Why no process was started.
pub(super) struct Refused {
    pub(super) reason: String,
    pub(super) retry: Retry,
}

pub(super) enum Retry {
    Backoff,
    /// The runtime cannot do it: not tried again until its binary or its config changes.
    Changed(Box<Seen>),
    /// The config of the helper is refused, and the daemon reads it once.
    DaemonRestart,
}

/// What a missing capability was judged from.
#[derive(PartialEq)]
pub(super) struct Seen {
    def: Option<config::RuntimeDef>,
    caps: CapabilitySet,
}

impl From<String> for Refused {
    fn from(reason: String) -> Self {
        Refused {
            reason,
            retry: Retry::Backoff,
        }
    }
}

impl Helper {
    /// The model, the runtime's capabilities, the env and the port, in this order.
    pub(super) async fn prepare(&self) -> Result<Prepared, Refused> {
        let cfg = self.inst.config();
        let runtime = self.def.runtime.as_str();
        self.model_readable()?;
        let (backend, caps) = self.probe(&cfg).await?;
        let needs = |reason: String| Refused {
            reason,
            retry: Retry::Changed(Box::new(Seen {
                def: cfg.runtimes.get(runtime).cloned(),
                caps: caps.clone(),
            })),
        };
        let role = role_args(&self.def, &caps).map_err(needs)?;
        if !role.iter().any(|a| a == "none") {
            self.log(
                "the help of its build lists no `--device none`: it can use a non-CUDA GPU for \
                 single operations",
            );
        }
        let runtime_env = cfg.runtimes.get(runtime).map(|r| r.env.clone());
        let env = helper_env(
            &self.inst.daemon_env,
            &runtime_env.unwrap_or_default(),
            &self.def,
            &caps,
        )
        .map_err(|reason| Refused {
            reason,
            retry: Retry::DaemonRestart,
        })?;
        self.report_dropped(&env.dropped);
        // what this process gets of the two env tables is judged as a main start's env is
        let def = &self.def.process_env;
        let declared = |name: &str| {
            def.contains_key(name)
                || cfg
                    .runtimes
                    .get(runtime)
                    .is_some_and(|r| r.env.contains_key(name))
        };
        let given = env.env.vars().iter().filter(|(n, _)| declared(n));
        let given = given.map(|(n, v)| (n.clone(), v.clone())).collect();
        super::validate::runtime_settings(None, given, &caps, ServeMode::Single)
            .map_err(|e| needs(e.to_string()))?;
        if let Err(holder) = super::health::port_free(self.def.port).await {
            let by = holder.map_or_else(|| "an unknown process".into(), |p| format!("pid {p}"));
            let why = format!("port {} is held by {by}", self.def.port);
            return Err(refusal(ErrorCode::RuntimeStartFailed, why).into());
        }
        self.inst.warn_unlisted_env(runtime, &env.env, &caps);
        let argv = single_model_args(
            &self.def.model.to_string_lossy(),
            &self.id,
            &role,
            self.def.port,
            &self.key_file.to_string_lossy(),
        );
        self.log(format!(
            "argv {}; env CUDA_VISIBLE_DEVICES={:?}, hash {}",
            argv.join(" "),
            env.env
                .vars()
                .get("CUDA_VISIBLE_DEVICES")
                .map_or("unset", String::as_str),
            super::env::hex(&env.env.hash())
        ));
        let spec = LaunchSpec {
            argv: argv.into_iter().map(Into::into).collect(),
            env: env.env,
            port: self.def.port,
            log_tag: format!("helper:{}", self.id),
            on_line: self.line_sink(),
        };
        Ok((backend, spec, cfg.runtimes.get(runtime).cloned()))
    }

    fn model_readable(&self) -> Result<(), String> {
        let mut only = ConfigV2::default();
        only.helpers.insert(self.id.clone(), self.def.clone());
        let Some(Err(why)) = availability(&only).helpers.remove(&self.id) else {
            return Ok(());
        };
        // the path stays in the log: status is an inference-scope answer
        self.log(format!("{}: {}", why.code, why.reason));
        Err(refusal(
            ErrorCode::ModelNotFound,
            "the model file is missing, unreadable or not a GGUF file (see the daemon log)",
        ))
    }

    /// What the runtime of this helper can do. Nothing is published to the capability board,
    /// which describes what the main runtime runs.
    async fn probe(&self, cfg: &ConfigV2) -> Result<(Arc<dyn Backend>, CapabilitySet), String> {
        let runtime = self.def.runtime.as_str();
        let failed = |why: String| {
            self.log(why);
            refusal(
                ErrorCode::RuntimeNotFound,
                format!("runtime {runtime:?} cannot be probed (see the daemon log)"),
            )
        };
        let backend = self
            .inst
            .backend(runtime)
            .ok_or_else(|| failed(format!("unknown runtime {runtime:?}")))?;
        let def = cfg.runtimes.get(runtime);
        if let Some(known) = def.and_then(|d| self.inst.facts.get(runtime, d)) {
            return Ok((backend, known.caps));
        }
        let (env, _) = self
            .inst
            .env_of(cfg, runtime, None)
            .map_err(|e| failed(e.to_string()))?;
        let (caps, _) = self
            .inst
            .capabilities(backend.as_ref(), &env, cfg)
            .await
            .map_err(|e| failed(e.to_string()))?;
        Ok((backend, caps))
    }

    /// Returns when the runtime's settings or the capabilities of its build are not `seen`.
    pub(super) async fn changed(&self, seen: &Seen) {
        loop {
            tokio::time::sleep(self.timing.backoff_initial).await;
            let cfg = self.inst.config();
            let def = cfg.runtimes.get(&self.def.runtime).cloned();
            if def != seen.def {
                return;
            }
            match self.probe(&cfg).await {
                Ok((_, caps)) if caps == seen.caps => {}
                _ => return,
            }
        }
    }

    /// One line per name, once: the operator set it for the main runtime.
    fn report_dropped(&self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let line = format!(
            "runtime env {} dropped from the env of helper {}: a CPU-only helper does not take them",
            names.join(", "),
            self.id
        );
        let mut seen = self.inst.warned.lock().unwrap_or_else(|p| p.into_inner());
        if seen.insert(line.clone()) {
            self.inst.shared.log(format!(">>> ENV: {line}"));
        }
    }
}
