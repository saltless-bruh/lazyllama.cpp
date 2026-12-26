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

/// Would this variable show a GPU to a helper, offload to one, or make a router of it? The
/// runtime's help says which option each of its variables sets.
fn breaks_cpu_only(caps: &CapabilitySet, name: &str, value: &str) -> bool {
    if name == GPU_ENV || OTHER_GPU_ENV.contains(&name) {
        return !value.is_empty();
    }
    // whether or not the help names it, as for the draft model's device
    if name.starts_with("LLAMA_ARG_") && name.contains("DEVICE") {
        return true;
    }
    if !name.starts_with("LLAMA_") {
        return false;
    }
    caps.preset_key(name).is_some_and(|k| {
        let option = k.listed.as_str();
        option.contains("gpu")
            || option.contains("device")
            || option.starts_with("models-")
            || ["split-mode", "tensor-split", "fit", "fit-target"].contains(&option)
    })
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
    if let Some((name, _)) = def
        .process_env
        .iter()
        .find(|(k, v)| breaks_cpu_only(caps, k, v))
    {
        return Err(refusal(
            ErrorCode::ConfigInvalid,
            format!("process_env.{name} would let the helper use a GPU or serve as a router"),
        ));
    }
    let (dropped, kept): (BTreeMap<_, _>, BTreeMap<_, _>) = runtime_env
        .clone()
        .into_iter()
        .partition(|(k, v)| breaks_cpu_only(caps, k, v));
    let mut own = def.process_env.clone();
    own.insert(GPU_ENV.into(), String::new());
    let (env, _) = env::build(daemon_env, &kept, &own);
    Ok(HelperEnv {
        env,
        dropped: dropped.into_keys().collect(),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use crate::runtime::capability::from_help;

    const UPSTREAM: &str =
        include_str!("../../tests/fixtures/runtimes/upstream/8cef8201a/help.txt");
    const CODACUS: &str =
        include_str!("../../tests/fixtures/runtimes/codacus/27c54b4bb/llama-server.help.txt");

    fn def() -> HelperDef {
        let text = "schema_version = 2\n[runtimes.h]\ntype = \"llama.cpp\"\nserver = \"/x/a\"\n\
                    [helpers.e]\nrole = \"embedding\"\nruntime = \"h\"\nmodel = \"/m\"\nport = 9003\n";
        let cfg = crate::config::parse_v2(text, std::path::Path::new("c.toml"), &|_| None).unwrap();
        cfg.helpers["e"].clone()
    }

    fn device(help: &str) -> Option<String> {
        let args = role_args(&def(), &from_help(help, "")).unwrap();
        let at = args.iter().position(|a| a == "--device")?;
        args.get(at + 1).cloned()
    }

    /// Verifies: REQ-RT-023/AC2
    #[test]
    fn no_device_is_given_exactly_when_the_help_offers_none() {
        assert_eq!(device(UPSTREAM).as_deref(), Some("none"));
        assert_eq!(device(CODACUS).as_deref(), Some("none"));
        let without = UPSTREAM.replace("-dev,  --device <", "-dev,  --devices-of <");
        assert_eq!(device(&without), None);
        let no_none = UPSTREAM.replacen("(none = don't", "(all = every", 1);
        assert_eq!(device(&no_none), None);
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
