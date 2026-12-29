//! What one helper process is started with (REQ-RT-023/AC1, AC2, AC3): its role flags in the
//! spelling the runtime's help lists, no layer on a GPU, and an env that shows no GPU.
use super::capability::CapabilitySet;
use super::env::{self, EffectiveEnv};
use crate::config::{HelperDef, HelperRole};
use crate::error::ErrorCode;
use std::collections::BTreeMap;

const GPU_ENV: &str = "CUDA_VISIBLE_DEVICES";

/// What shows a GPU to the other backends: HIP and ROCm, Vulkan, SYCL and Level Zero.
/// Sources: rocm.docs.amd.com/en/latest/reference/env-variables.html; `getenv` in llama.cpp's
/// ggml/src/ggml-vulkan/ggml-vulkan.cpp; intel/llvm sycl/doc/EnvironmentVariables.md; the
/// Level Zero specification, "Affinity Mask".
const OTHER_GPU_ENV: [&str; 6] = [
    "HIP_VISIBLE_DEVICES",
    "ROCR_VISIBLE_DEVICES",
    "GPU_DEVICE_ORDINAL",
    "GGML_VK_VISIBLE_DEVICES",
    "ONEAPI_DEVICE_SELECTOR",
    "ZE_AFFINITY_MASK",
];

/// Why a helper is not started, as `<ERROR CODE>: <text>`. No host path (REQ-RT-023/AC1).
pub(super) fn refusal(code: ErrorCode, why: impl std::fmt::Display) -> String {
    format!("{}: {why}", code.as_str())
}

/// The first of `spellings` that the help lists, else the capability that is missing.
fn listed<'a>(
    caps: &CapabilitySet,
    runtime: &str,
    spellings: &[&'a str],
) -> Result<&'a str, String> {
    let found = spellings.iter().find(|f| caps.is_live(f));
    found.copied().ok_or_else(|| {
        refusal(
            ErrorCode::RuntimeCapabilityMissing,
            format!(
                "the help of runtime {runtime:?} lists no {}",
                spellings.join(" or ")
            ),
        )
    })
}

/// The arguments of the helper beside the model, the alias, the listener and the key. A flag
/// that the help does not list is never passed (INV-03).
pub(super) fn role_args(def: &HelperDef, caps: &CapabilitySet) -> Result<Vec<String>, String> {
    let rt = def.runtime.as_str();
    let (role, spellings): (&str, [&str; 2]) = match def.role {
        HelperRole::Embedding => ("embedding", ["--embedding", "--embeddings"]),
        HelperRole::Rerank => ("rerank", ["--rerank", "--reranking"]),
    };
    if !caps.has(role) {
        return Err(refusal(
            ErrorCode::RuntimeCapabilityMissing,
            format!(
                "runtime {rt:?} has no {role} capability ({} or {})",
                spellings[0], spellings[1]
            ),
        ));
    }
    let mut args = vec![listed(caps, rt, &spellings)?.to_string()];
    if def.role == HelperRole::Rerank {
        args.extend([listed(caps, rt, &["--pooling"])?.into(), "rank".into()]);
    }
    let layers = listed(caps, rt, &["--n-gpu-layers", "--gpu-layers", "-ngl"])?;
    args.extend([layers.into(), "0".into()]);
    // no layer on a GPU still lets other backends than CUDA take single operations
    if let Some(flag) = ["--device", "-dev"].iter().find(|f| caps.takes_none(f)) {
        args.extend([(*flag).into(), "none".into()]);
    }
    if let Some(n) = def.threads {
        args.extend([
            listed(caps, rt, &["--threads", "-t"])?.into(),
            n.to_string(),
        ]);
    }
    if let Some(n) = def.ctx_size {
        args.extend([
            listed(caps, rt, &["--ctx-size", "-c"])?.into(),
            n.to_string(),
        ]);
    }
    Ok(args)
}

/// The options, as `preset_key` lists them, whose env name a helper takes: what tunes it on
/// the CPU, and how it logs. Every other name that the help gives is left out.
const HELPER_OPTIONS: [&str; 22] = [
    "batch-size",
    "cache-type-k",
    "cache-type-v",
    "cont-batching",
    "ctx-size",
    "direct-io",
    "flash-attn",
    "load-mode",
    "log-colors",
    "log-prefix",
    "log-timestamps",
    "log-verbosity",
    "mlock",
    "mmap",
    "numa",
    "offline",
    "parallel",
    "pooling",
    "threads",
    "threads-http",
    "timeout",
    "ubatch-size",
];

/// The log file of a runtime, in the spellings of the builds. A helper would open the main
/// runtime's log and write over it; its own output is in the daemon log.
const LOG_FILE_ENV: [&str; 2] = ["LLAMA_ARG_LOG_FILE", "LLAMA_LOG_FILE"];

/// Why a helper does not take this variable, or `None`: it would show it a GPU, place a
/// tensor, add a model or a projector, make a router of it, move its listener, or set what is
/// not its own. The runtime's help says which option each of its variables sets; one that it
/// does not name passes, unless it is named here.
fn not_for_a_helper(caps: &CapabilitySet, name: &str, value: &str) -> Option<String> {
    let gpu = || Some("would let the helper use a GPU".to_string());
    if name == GPU_ENV || OTHER_GPU_ENV.contains(&name) {
        return gpu().filter(|_| !value.is_empty());
    }
    // whether or not the help names it: a device of the draft model or of the projector
    if (name.starts_with("LLAMA_ARG_") && name.contains("DEVICE")) || name.starts_with("MTMD_") {
        return gpu();
    }
    // the help gives none of them: `AIP_MODE` with `AIP_HTTP_PORT` overrides `--port`
    if name.starts_with("AIP_") {
        return Some("would move the listener of the helper".to_string());
    }
    if LOG_FILE_ENV.contains(&name) {
        return Some("names a log file, which a helper does not take".to_string());
    }
    // an env name; `preset_key` also knows the flag spellings, which are lower case
    if name.bytes().any(|b| b.is_ascii_lowercase()) {
        return None;
    }
    let option = caps.preset_key(name)?.listed.as_str();
    (!HELPER_OPTIONS.contains(&option))
        .then(|| format!("sets --{option}, which a CPU-only helper does not take"))
}

pub(super) struct HelperEnv {
    pub(super) env: EffectiveEnv,
    /// Names of the runtime's env that the helper does not get.
    pub(super) dropped: Vec<String>,
}

/// The hermetic env (REQ-RT-021) with the runtime's env, then the helper's `process_env`, then
/// no GPU. A `process_env` entry that would undo that is refused; one of the runtime env, which
/// the main runtime needs, is left out.
pub(super) fn helper_env(
    daemon_env: &[(String, String)],
    runtime_env: &BTreeMap<String, String>,
    def: &HelperDef,
    caps: &CapabilitySet,
) -> Result<HelperEnv, String> {
    let refused = def
        .process_env
        .iter()
        .find_map(|(k, v)| Some((k, not_for_a_helper(caps, k, v)?)));
    if let Some((name, why)) = refused {
        return Err(refusal(
            ErrorCode::ConfigInvalid,
            format!("process_env.{name} {why}"),
        ));
    }
    let (dropped, kept): (BTreeMap<_, _>, BTreeMap<_, _>) = runtime_env
        .clone()
        .into_iter()
        .partition(|(k, v)| not_for_a_helper(caps, k, v).is_some());
    let mut own = def.process_env.clone();
    own.insert(GPU_ENV.into(), String::new());
    let (env, _) = env::build(daemon_env, &kept, &own);
    Ok(HelperEnv {
        env,
        dropped: dropped.into_keys().collect(),
    })
}

#[cfg(test)]
pub(super) mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use crate::runtime::capability::from_help;

    pub(in crate::runtime) const UPSTREAM: &str =
        include_str!("../../tests/fixtures/runtimes/upstream/8cef8201a/help.txt");

    pub(in crate::runtime) fn def() -> HelperDef {
        let text = "schema_version = 2\n[runtimes.h]\ntype = \"llama.cpp\"\nserver = \"/x/a\"\n\
                    [helpers.e]\nrole = \"embedding\"\nruntime = \"h\"\nmodel = \"/m\"\nport = 9003\n";
        let cfg = crate::config::parse_v2(text, std::path::Path::new("c.toml"), &|_| None).unwrap();
        cfg.helpers["e"].clone()
    }

    /// Verifies: REQ-RT-023/AC2
    #[test]
    fn no_env_entry_gives_a_helper_a_device_back() {
        for name in [
            "LLAMA_ARG_DEVICE",
            "LLAMA_ARG_SPEC_DRAFT_DEVICE",
            "LLAMA_ARG_DEVICE_DRAFT",
        ] {
            let mut d = def();
            d.process_env.insert(name.into(), "Vulkan0".into());
            for help in [UPSTREAM, ""] {
                let caps = from_help(help, "");
                let refused = helper_env(&[], &BTreeMap::new(), &d, &caps);
                assert!(refused.is_err(), "{name}");
                let runtime_env = BTreeMap::from([(name.to_string(), "Vulkan0".to_string())]);
                let env = helper_env(&[], &runtime_env, &def(), &caps).ok().unwrap();
                assert_eq!(env.dropped, [name]);
            }
        }
    }
}
