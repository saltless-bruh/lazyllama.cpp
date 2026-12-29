//! Parameter registry and baseline derivation (T4.3).
#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
use lazyllama::config::Profile;
use lazyllama::model::params::{
    self, FlagSpec, Kind, OffValue, PARAMS, ParamSpec, Scope, derive_baseline,
};
use lazyllama::runtime::capability::{Capability, CapabilitySet, Provenance};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

/// Appendix D, one name per row (`a` / `b` rows are two params).
const APPENDIX_D: &[&str] = &[
    "ctx_size",
    "ngl",
    "n_cpu_moe",
    "override_tensor",
    "batch",
    "ubatch",
    "threads",
    "threads_batch",
    "parallel",
    "flash_attention",
    "cache_type_k",
    "cache_type_v",
    "mlock",
    "no_mmap",
    "jinja",
    "cont_batching",
    "ctx_shift",
    "rope_freq_base",
    "rope_freq_scale",
    "draft_model",
    "draft_max",
    "draft_min",
    "spec_type",
    "moe_cache_capacity",
    "moe_cache_profile",
    "async_cpu",
    "host_register",
    "expert_prefetch",
];

const DEFAULT_ON: &str = "default-on";

fn cap(present: bool, variant: Option<&str>) -> Capability {
    Capability {
        present,
        variant: variant.map(str::to_string),
        provenance: Provenance::Override,
        evidence: Some("synthetic".into()),
    }
}

fn caps_with_async(variant: Option<&str>) -> CapabilitySet {
    CapabilitySet::from_entries([("async_cpu_split".to_string(), cap(true, variant))])
}

fn profile(params: BTreeMap<String, toml::Value>) -> Profile {
    Profile {
        runtime: "rt".into(),
        model: "/m/a.gguf".into(),
        extra_args: vec![],
        process_env: BTreeMap::new(),
        serve: true,
        description: None,
        tags: vec![],
        est_vram_gb: None,
        est_ram_gb: None,
        params,
    }
}

/// A valid value for a registry row (so generated profiles pass config validation).
fn value_for(spec: &ParamSpec, n: i64) -> toml::Value {
    match spec.kind {
        Kind::Int { min, max } => toml::Value::Integer(min.max(0).saturating_add(n).min(max)),
        Kind::Float => toml::Value::Float(n as f64 + 0.5),
        Kind::Bool => toml::Value::Boolean(n % 2 == 0),
        Kind::Enum | Kind::Path => toml::Value::String(format!("v{n}")),
        Kind::List => toml::Value::Array(vec![toml::Value::String(format!("t{n}"))]),
    }
}

fn arb_profile() -> impl Strategy<Value = Profile> {
    let picks = proptest::collection::vec((any::<bool>(), 0i64..9), PARAMS.len());
    // Upstream spellings written out here, independent of the registry table.
    let flag_pool: Vec<String> = [
        "--ctx-size",
        "-c",
        "-ngl",
        "--gpu-layers",
        "--n-gpu-layers",
        "-ncmoe",
        "--n-cpu-moe",
        "-ot",
        "--override-tensor",
        "-b",
        "-ub",
        "-t",
        "-tb",
        "-np",
        "--parallel",
        "-fa",
        "--flash-attn",
        "-ctk",
        "--cache-type-k",
        "-ctv",
        "--cache-type-v",
        "--mlock",
        "--no-mmap",
        "--mmap",
        "--jinja",
        "--no-jinja",
        "-cb",
        "-nocb",
        "--cont-batching",
        "--no-cont-batching",
        "--context-shift",
        "--no-context-shift",
        "--rope-freq-base",
        "--rope-freq-scale",
        "--spec-draft-model",
        "-md",
        "--model-draft",
        "--draft",
        "--draft-n",
        "--draft-max",
        "--spec-draft-n-max",
        "--draft-min",
        "--draft-n-min",
        "--spec-draft-n-min",
        "--spec-type=draft-mtp",
        "--moe-cache-slots",
        "--moe-cache=8",
        "--moe-cache-profile",
    ]
    .map(String::from)
    .to_vec();
    let args = proptest::collection::vec(
        prop_oneof![
            "[a-z-]{1,6}".prop_map(String::from),
            proptest::sample::select(flag_pool)
        ],
        0..4,
    );
    let env_keys = proptest::collection::vec(any::<bool>(), 2);
    (picks, args, env_keys).prop_map(|(picks, args, env_keys)| {
        let mut params = BTreeMap::new();
        for (spec, (on, n)) in PARAMS.iter().zip(picks) {
            if on {
                params.insert(spec.name.to_string(), value_for(spec, n));
            }
        }
        let mut p = profile(params);
        p.extra_args = args;
        for (flag, key) in env_keys.iter().zip(["GGML_CUDA_REGISTER_HOST", "OTHER"]) {
            if *flag {
                p.process_env.insert(key.to_string(), "1".to_string());
            }
        }
        p
    })
}

fn arb_caps() -> impl Strategy<Value = CapabilitySet> {
    prop_oneof![
        Just(CapabilitySet::default()),
        Just(caps_with_async(None)),
        Just(caps_with_async(Some(DEFAULT_ON))),
        Just(caps_with_async(Some("other"))),
    ]
}

/// Verifies: REQ-PROF-002/AC1
#[test]
fn every_appendix_d_param_is_one_row() {
    let names: Vec<&str> = PARAMS.iter().map(|p| p.name).collect();
    assert_eq!(names, APPENDIX_D, "registry rows differ from Appendix D");
    let unique: BTreeSet<&str> = names.iter().copied().collect();
    assert_eq!(unique.len(), names.len(), "a param has two rows");
    for n in APPENDIX_D {
        assert_eq!(params::lookup(n).map(|p| p.name), Some(*n));
    }
    assert!(params::lookup("ctx_sise").is_none());

    // Spot rows that carry every column.
    let host = params::lookup("host_register").unwrap();
    assert_eq!(host.scope, Scope::Process);
    assert_eq!(host.flag, FlagSpec::Env("GGML_CUDA_REGISTER_HOST"));
    assert_eq!(host.capability, Some("host_register_env"));
    assert!(host.mem_relevant);
    let async_cpu = params::lookup("async_cpu").unwrap();
    let opt = async_cpu.optimization.as_ref().unwrap();
    assert_eq!(opt.off, OffValue::Flag("--no-sched-async-cpu"));
    assert_eq!(opt.default_on_capability_variant, Some(DEFAULT_ON));
    assert_eq!(
        params::lookup("moe_cache_capacity").unwrap().flag,
        FlagSpec::Variant("moe_cache")
    );
    let k = params::lookup("cache_type_k").unwrap();
    assert_eq!(k.optimization.as_ref().unwrap().off, OffValue::Value("f16"));
    assert_eq!(params::lookup("ctx_size").unwrap().scope, Scope::Model);
    assert!(!params::lookup("threads").unwrap().mem_relevant);
}

/// Every optimization after the baseline is off: absent, or its explicit off value.
fn assert_all_off(base: &Profile, caps: &CapabilitySet) {
    for spec in PARAMS {
        let Some(opt) = &spec.optimization else {
            continue;
        };
        match (&opt.off, base.params.get(spec.name)) {
            (OffValue::Value(v), Some(got)) => assert_eq!(got.as_str(), Some(*v), "{}", spec.name),
            (_, Some(got)) => panic!("{} still set to {got}", spec.name),
            _ => {}
        }
        if let FlagSpec::Env(name) = spec.flag {
            assert!(!base.process_env.contains_key(name), "{name} still in env");
        }
        if let OffValue::Flag(f) = opt.off {
            let default_on = opt
                .default_on_capability_variant
                .is_some_and(|v| spec.capability.is_some_and(|c| caps.variant(c) == Some(v)));
            let has = base.extra_args.iter().any(|a| a == f);
            assert!(has || !default_on, "{f} missing from extra_args");
        }
    }
}

proptest! {
    /// Verifies: REQ-PROF-006/AC1
    #[test]
    fn baseline_turns_every_optimization_off(p in arb_profile(), caps in arb_caps()) {
        // Config validation rejects registry flags in extra_args, so only valid profiles count.
        prop_assume!(params::check_extra_args(&p.extra_args).is_ok());
        let base = derive_baseline(&p, &caps);
        assert_all_off(&base, &caps);
        prop_assert!(params::check_extra_args(&base.extra_args).is_ok());
        // Non-optimization settings and identity are untouched.
        prop_assert_eq!(&base.runtime, &p.runtime);
        prop_assert_eq!(&base.model, &p.model);
        for spec in PARAMS.iter().filter(|s| s.optimization.is_none()) {
            prop_assert_eq!(base.params.get(spec.name), p.params.get(spec.name));
        }
    }

    /// Verifies: REQ-PROF-006/AC3
    #[test]
    fn baseline_is_idempotent(p in arb_profile(), caps in arb_caps()) {
        let once = derive_baseline(&p, &caps);
        let twice = derive_baseline(&once, &caps);
        prop_assert_eq!(once, twice);
    }
}

/// Verifies: REQ-PROF-006/AC2
#[test]
fn default_on_variant_gets_explicit_off_switch() {
    let p = profile(BTreeMap::new());
    let base = derive_baseline(&p, &caps_with_async(Some(DEFAULT_ON)));
    assert_eq!(base.extra_args, vec!["--no-sched-async-cpu".to_string()]);
    // Not default-on, or capability absent: no switch is written.
    assert!(
        derive_baseline(&p, &caps_with_async(None))
            .extra_args
            .is_empty()
    );
    assert!(
        derive_baseline(&p, &CapabilitySet::default())
            .extra_args
            .is_empty()
    );
    // An existing switch is not repeated.
    let mut q = profile(BTreeMap::new());
    q.extra_args = vec!["--no-sched-async-cpu".into()];
    let base = derive_baseline(&q, &caps_with_async(Some(DEFAULT_ON)));
    assert_eq!(base.extra_args.len(), 1);
}
