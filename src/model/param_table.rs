//! Appendix D as data. One row per param; the types and builders are in `params.rs`.
//! Bounds are sign limits only: Appendix D states no ranges (to be confirmed against fixtures).
//! A `-1` minimum is the runtime's "auto" value.

use super::params::FlagSpec::{Env, Flag, Variant};
use super::params::Kind::{Bool, Enum, Float, Int, List, Path};
use super::params::OffValue::{Flag as OffFlag, Unset, Value};
use super::params::Scope::{Model, Process};
use super::params::{Kind, ParamSpec};

/// An integer with no upper limit and a minimum of 0.
const COUNT: Kind = Int {
    min: 0,
    max: i64::MAX,
};
/// An integer that also accepts the runtime's `-1` auto value.
const AUTO: Kind = Int {
    min: -1,
    max: i64::MAX,
};

/// The default state of async CPU overlap in builds that record it as on (Appendix C).
const DEFAULT_ON: &str = "default-on";

pub static PARAMS: &[ParamSpec] = &[
    ParamSpec::new("ctx_size", Flag("--ctx-size"), COUNT, Model, true),
    ParamSpec::new("ngl", Flag("--n-gpu-layers"), AUTO, Model, true).also(&["-ngl"]),
    ParamSpec::new("n_cpu_moe", Flag("--n-cpu-moe"), COUNT, Model, true)
        .needs("cpu_moe")
        .also(&["-ncmoe"]),
    ParamSpec::new(
        "override_tensor",
        Flag("--override-tensor"),
        List,
        Model,
        true,
    )
    .needs("override_tensor"),
    ParamSpec::new("batch", Flag("--batch-size"), COUNT, Model, true),
    ParamSpec::new("ubatch", Flag("--ubatch-size"), COUNT, Model, true),
    ParamSpec::new("threads", Flag("--threads"), AUTO, Model, false),
    ParamSpec::new("threads_batch", Flag("--threads-batch"), AUTO, Model, false),
    ParamSpec::new("parallel", Flag("--parallel"), AUTO, Model, true),
    ParamSpec::new("flash_attention", Flag("--flash-attn"), Enum, Model, true),
    ParamSpec::new("cache_type_k", Flag("--cache-type-k"), Enum, Model, true).off(Value("f16")),
    ParamSpec::new("cache_type_v", Flag("--cache-type-v"), Enum, Model, true).off(Value("f16")),
    ParamSpec::new("mlock", Flag("--mlock"), Bool, Model, true),
    ParamSpec::new("no_mmap", Flag("--no-mmap"), Bool, Model, true),
    ParamSpec::new("jinja", Flag("--jinja"), Bool, Model, false).needs("jinja"),
    ParamSpec::new("cont_batching", Flag("--cont-batching"), Bool, Model, false),
    ParamSpec::new("ctx_shift", Flag("--context-shift"), Bool, Model, false),
    ParamSpec::new(
        "rope_freq_base",
        Flag("--rope-freq-base"),
        Float,
        Model,
        false,
    ),
    ParamSpec::new(
        "rope_freq_scale",
        Flag("--rope-freq-scale"),
        Float,
        Model,
        false,
    ),
    ParamSpec::new("draft_model", Flag("--model-draft"), Path, Model, true)
        .needs("draft_model")
        .off(Unset),
    ParamSpec::new("draft_max", Flag("--draft-max"), COUNT, Model, true)
        .needs("draft_model")
        .off(Unset),
    ParamSpec::new("draft_min", Flag("--draft-min"), COUNT, Model, true)
        .needs("draft_model")
        .off(Unset),
    ParamSpec::new("spec_type", Flag("--spec-type"), Enum, Model, true)
        .needs("mtp")
        .off(Unset),
    ParamSpec::new(
        "moe_cache_capacity",
        Variant("moe_cache"),
        COUNT,
        Model,
        true,
    )
    .needs("moe_cache")
    .also(&["--moe-cache-slots", "--moe-cache"])
    .off(Unset),
    ParamSpec::new(
        "moe_cache_profile",
        Flag("--moe-cache-profile"),
        Path,
        Model,
        false,
    )
    .needs("moe_cache_profile"),
    ParamSpec::new("async_cpu", Flag("--no-sched-async-cpu"), Bool, Model, true)
        .needs("async_cpu_split")
        .off_default_on(OffFlag("--no-sched-async-cpu"), DEFAULT_ON),
    ParamSpec::new(
        "host_register",
        Env("GGML_CUDA_REGISTER_HOST"),
        Bool,
        Process,
        true,
    )
    .needs("host_register_env")
    .off(Unset),
    ParamSpec::new(
        "expert_prefetch",
        Env("GGML_SCHED_PREFETCH_EXPERTS"),
        Bool,
        Process,
        false,
    )
    .needs("expert_prefetch_env")
    .off(Unset),
];
