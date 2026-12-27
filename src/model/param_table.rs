//! Appendix D as data. One row per param; the types and builders are in `params.rs`.
//! Aliases are the spellings `common/arg.cpp` of upstream llama.cpp (8cef8201a) lists for each
//! option; T4.7 re-checks them against the captured `--help` fixture.
//! Bounds are sign limits only: Appendix D states no ranges (to be confirmed against fixtures).
//! A `-1` minimum is the runtime's "auto" value.

use super::controls::Page::{Compute, ContextKv, Server, Speculation};
use super::controls::Step::{Add, AddFloat, Double};
use super::controls::{Control, control};
use super::params::FlagSpec::{Env, Flag, Variant};
use super::params::Kind::{Bool, Enum, Float, Int, List, Path};
use super::params::OffValue::{Flag as OffFlag, Unset, Value};
use super::params::Scope::{Model, Process};
use super::params::{Kind, ParamSpec};
use crate::runtime::fork_caps::{DEFAULT_ON, MOE_CACHE};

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

/// The spellings of each param whose flag depends on the build: `(capability, [(flag,
/// variant)])`. The capability's probed variant picks the flag (REQ-RT-004/AC2).
pub static VARIANT_FLAGS: &[(&str, &[(&str, &str)])] = &[("moe_cache", MOE_CACHE)];

/// One way to turn an optimization on.
#[derive(Debug)]
pub struct Source {
    /// The optimization: a param of `PARAMS`.
    pub param: &'static str,
    /// The flag spellings, in every build; for a param that is a variable, its name.
    pub spellings: &'static [&'static str],
    /// The option takes a value. A switch takes none.
    pub value: bool,
    /// The values that are documented to turn nothing on. A switch without one is on whatever
    /// is written after it.
    pub off: &'static [&'static str],
}

const fn with_value(
    param: &'static str,
    spellings: &'static [&'static str],
    off: &'static [&'static str],
) -> Source {
    Source {
        param,
        spellings,
        value: true,
        off,
    }
}

const fn switch(
    param: &'static str,
    spellings: &'static [&'static str],
    off: &'static [&'static str],
) -> Source {
    Source {
        param,
        spellings,
        value: false,
        off,
    }
}

/// What llama.cpp reads as "no" for a switch.
pub const FALSY: &[&str] = &["false", "0", "off", "disabled"];

/// Everything that turns an optimization on, however it reaches the runtime: the one table that
/// a derived baseline is judged by (REQ-PROF-006/AC1).
pub static TURNS_ON: &[Source] = &[
    with_value("cache_type_k", &["--cache-type-k", "-ctk"], &["f16"]),
    with_value("cache_type_v", &["--cache-type-v", "-ctv"], &["f16"]),
    with_value(
        "draft_model",
        &[
            "--model-draft",
            "-md",
            "--spec-draft-model",
            "--hf-repo-draft",
            "--spec-draft-hf",
            "-hfd",
            "-hfrd",
        ],
        &[],
    ),
    // presets that bring a draft model
    switch(
        "draft_model",
        &["--fim-qwen-7b-spec", "--fim-qwen-14b-spec"],
        &[],
    ),
    with_value(
        "draft_max",
        &["--draft-max", "--draft", "--draft-n", "--spec-draft-n-max"],
        &[],
    ),
    with_value(
        "draft_min",
        &["--draft-min", "--draft-n-min", "--spec-draft-n-min"],
        &[],
    ),
    with_value("spec_type", &["--spec-type"], &["none"]),
    switch("spec_type", &["--spec-default"], &[]),
    with_value(
        "moe_cache_capacity",
        &["--moe-cache-slots", "--moe-cache"],
        &["0"],
    ),
    switch("async_cpu", &["--sched-async-cpu"], FALSY),
    with_value("host_register", &["GGML_CUDA_REGISTER_HOST"], &[]),
    with_value("expert_prefetch", &["GGML_SCHED_PREFETCH_EXPERTS"], &[]),
];

/// The other options that belong to an optimization: each only tunes it, and does nothing
/// while nothing of `TURNS_ON` is set. A test goes through both captured helps, so that a new
/// option of this kind is put in one of the two lists.
pub static INERT: &[&str] = &[
    // the draft model's own settings
    "--cache-type-k-draft",
    "--cache-type-v-draft",
    "--threads-draft",
    "--threads-batch-draft",
    "--cpu-mask-draft",
    "--cpu-range-draft",
    "--cpu-strict-draft",
    "--prio-draft",
    "--poll-draft",
    "--cpu-mask-batch-draft",
    "--cpu-strict-batch-draft",
    "--prio-batch-draft",
    "--poll-batch-draft",
    "--override-tensor-draft",
    "--cpu-moe-draft",
    "--n-cpu-moe-draft",
    "--draft-p-split",
    "--draft-p-min",
    "--ctx-size-draft",
    "--device-draft",
    "--n-gpu-layers-draft",
    "--spec-replace",
    "--spec-draft-backend-sampling",
    // tuning of a speculation type
    "--spec-ngram-mod-n-min",
    "--spec-ngram-mod-n-max",
    "--spec-ngram-mod-n-match",
    "--spec-ngram-simple-size-n",
    "--spec-ngram-simple-size-m",
    "--spec-ngram-simple-min-hits",
    "--spec-ngram-map-k-size-n",
    "--spec-ngram-map-k-size-m",
    "--spec-ngram-map-k-min-hits",
    "--spec-ngram-map-k4v-size-n",
    "--spec-ngram-map-k4v-size-m",
    "--spec-ngram-map-k4v-min-hits",
    "--spec-ngram-size-n",
    "--spec-ngram-size-m",
    "--spec-ngram-min-hits",
    "--lookup-cache-static",
    "--lookup-cache-dynamic",
    "--spec-synth-len",
    "--spec-synth-rates",
    // which experts the MoE cache takes
    "--moe-cache-profile",
];

pub static PARAMS: &[ParamSpec] = &[
    ParamSpec::new("ctx_size", Flag("--ctx-size"), COUNT, Model, true).also(&["-c"]),
    ParamSpec::new("ngl", Flag("--n-gpu-layers"), AUTO, Model, true)
        .also(&["-ngl", "--gpu-layers"]),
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
    .needs("override_tensor")
    .also(&["-ot"]),
    ParamSpec::new("batch", Flag("--batch-size"), COUNT, Model, true).also(&["-b"]),
    ParamSpec::new("ubatch", Flag("--ubatch-size"), COUNT, Model, true).also(&["-ub"]),
    ParamSpec::new("threads", Flag("--threads"), AUTO, Model, false).also(&["-t"]),
    ParamSpec::new("threads_batch", Flag("--threads-batch"), AUTO, Model, false).also(&["-tb"]),
    ParamSpec::new("parallel", Flag("--parallel"), AUTO, Model, true).also(&["-np"]),
    ParamSpec::new("flash_attention", Flag("--flash-attn"), Enum, Model, true).also(&["-fa"]),
    ParamSpec::new("cache_type_k", Flag("--cache-type-k"), Enum, Model, true)
        .off(Value("f16"))
        .also(&["-ctk"]),
    ParamSpec::new("cache_type_v", Flag("--cache-type-v"), Enum, Model, true)
        .off(Value("f16"))
        .also(&["-ctv"]),
    ParamSpec::new("mlock", Flag("--mlock"), Bool, Model, true),
    ParamSpec::new("no_mmap", Flag("--no-mmap"), Bool, Model, true).also(&["--mmap"]),
    ParamSpec::new("jinja", Flag("--jinja"), Bool, Model, false)
        .needs("jinja")
        .also(&["--no-jinja"]),
    ParamSpec::new("cont_batching", Flag("--cont-batching"), Bool, Model, false).also(&[
        "-cb",
        "-nocb",
        "--no-cont-batching",
    ]),
    ParamSpec::new("ctx_shift", Flag("--context-shift"), Bool, Model, false)
        .also(&["--no-context-shift"]),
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
        .off(Unset)
        .also(&["-md", "--spec-draft-model"]),
    ParamSpec::new("draft_max", Flag("--draft-max"), COUNT, Model, true)
        .needs("draft_model")
        .off(Unset)
        .also(&["--draft", "--draft-n", "--spec-draft-n-max"]),
    ParamSpec::new("draft_min", Flag("--draft-min"), COUNT, Model, true)
        .needs("draft_model")
        .off(Unset)
        .also(&["--draft-n-min", "--spec-draft-n-min"]),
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
    .off(Unset)
    .also(&["--moe-cache-slots", "--moe-cache"]),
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

/// The tuner's controls (REQ-TUI-004): each is one registry param with its page and, for a
/// number, its step. No flag is named here. The params of the MoE page of BP §16.3 (CPU MoE
/// layers, host registration, expert prefetch, MoE cache and profile, async CPU split) have no
/// control until P8.
pub static CONTROLS: &[Control] = &[
    control("ngl", Compute, Some(Add(1))),
    control("override_tensor", Compute, None),
    control("threads", Compute, Some(Add(1))),
    control("threads_batch", Compute, Some(Add(1))),
    control("batch", Compute, Some(Double(512))),
    control("ubatch", Compute, Some(Double(128))),
    control("mlock", Compute, None),
    control("no_mmap", Compute, None),
    control("ctx_size", ContextKv, Some(Add(1024))),
    control("flash_attention", ContextKv, None),
    control("cache_type_k", ContextKv, None),
    control("cache_type_v", ContextKv, None),
    control("ctx_shift", ContextKv, None),
    control("rope_freq_base", ContextKv, Some(AddFloat(10000.0))),
    control("rope_freq_scale", ContextKv, Some(AddFloat(0.5))),
    control("draft_model", Speculation, None),
    control("draft_max", Speculation, Some(Add(1))),
    control("draft_min", Speculation, Some(Add(1))),
    control("spec_type", Speculation, None),
    control("parallel", Server, Some(Add(1))),
    control("cont_batching", Server, None),
    control("jinja", Server, None),
];

/// Keys that only a router preset section takes: they are not command-line options, so the
/// `--help` does not list them (upstream `tools/server/README.md`, "Model presets": "options
/// exclusive to presets"). `extra_args` may carry them in router mode.
pub static PRESET_ONLY_FLAGS: &[&str] = &["--load-on-startup", "--stop-timeout"];

/// Sampler options of the runtime (the `sampling params` section of `llama-server --help`,
/// 8cef8201a). They are not profile params: a router preset section ignores them, and each
/// request carries its own (REQ-RT-008/AC3). `validate::profile` rejects them in router mode.
pub static SAMPLER_FLAGS: &[&str] = &[
    "--samplers",
    "-s",
    "--seed",
    "--sampler-seq",
    "--sampling-seq",
    "--ignore-eos",
    "--temp",
    "--temperature",
    "--top-k",
    "--top-p",
    "--min-p",
    "--top-nsigma",
    "--top-n-sigma",
    "--xtc-probability",
    "--xtc-threshold",
    "--typical",
    "--typical-p",
    "--repeat-last-n",
    "--repeat-penalty",
    "--presence-penalty",
    "--frequency-penalty",
    "--dry-multiplier",
    "--dry-base",
    "--dry-allowed-length",
    "--dry-penalty-last-n",
    "--dry-sequence-breaker",
    "--adaptive-target",
    "--adaptive-decay",
    "--dynatemp-range",
    "--dynatemp-exp",
    "--mirostat",
    "--mirostat-lr",
    "--mirostat-ent",
    "-l",
    "--logit-bias",
    "--grammar",
    "--grammar-file",
    "-j",
    "--json-schema",
    "-jf",
    "--json-schema-file",
];
