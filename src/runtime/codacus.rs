//! The capability mappings of the Codacus `perf` build (REQ-RT-015/AC1): which names in a
//! `--help` text give which capability and variant. Every name is one that the capture under
//! `tests/fixtures/runtimes/codacus/` holds, except `--moe-cache`, the MiB variant of DEC-17
//! (REQ-MOE-011/AC1). A help text decides, never the name of a runtime, so a build that lists
//! a name has the capability. There is no code here for start, health or lifecycle: that build
//! runs as any llama.cpp build does. Its bench and trace executables are the runtime's own
//! `bench` and `moe_trace` keys, and its env names are rows of the parameter registry.
use super::capability::{CapabilitySet, Provenance};
use super::capability_help::{HelpOption, choices_of, live_option};

/// `(present, variant, evidence)` of one capability.
pub(super) type Decision = (bool, Option<String>, String);

/// The spellings of the expert cache and the variant each one names: the unit of its value is
/// slots (routed experts per layer) or MiB (DEC-17). The registry picks the flag from this.
pub(crate) const MOE_CACHE: &[(&str, &str)] =
    &[("--moe-cache-slots", "slots"), ("--moe-cache", "mib")];
const ASYNC_CPU_OFF: &str = "--no-sched-async-cpu";
/// The variant of `async_cpu_split` when the help says the overlap is on by default.
pub(crate) const DEFAULT_ON: &str = "default-on";
const MTP_TYPE: &str = "draft-mtp";
const KV_TYPE_FLAGS: &[&str] = &["--cache-type-k", "--cache-type-v"];
const TURBO: &str = "turbo";
/// How the listed spelling of every KV type option starts.
const KV_TYPE_PREFIX: &str = "cache-type-";

fn absent(why: String) -> Decision {
    (false, None, why)
}

fn present(variant: Option<&str>, lines: &[&str]) -> Decision {
    (true, variant.map(str::to_string), lines.join(" | "))
}

pub(super) fn moe_cache(opts: &[HelpOption]) -> Decision {
    for (flag, variant) in MOE_CACHE {
        if let Some(o) = live_option(opts, flag) {
            return present(Some(variant), &[o.line()]);
        }
    }
    let names: Vec<&str> = MOE_CACHE.iter().map(|(f, _)| *f).collect();
    absent(format!("the help lists no option {}", names.join(" or ")))
}

/// The split of CPU graph work onto a worker thread: present when it can be turned off, and
/// the variant says what the help gives as its default.
pub(super) fn async_cpu_split(opts: &[HelpOption]) -> Decision {
    let Some(o) = live_option(opts, ASYNC_CPU_OFF) else {
        return absent(format!("the help lists no option {ASYNC_CPU_OFF}"));
    };
    // the words may be split over lines
    let words = o.text().split_whitespace().collect::<Vec<_>>().join(" ");
    let (variant, said) = if words.contains("(default: true)") {
        (Some(DEFAULT_ON), "true)")
    } else if words.contains("(default: false)") {
        (Some("default-off"), "false)")
    } else {
        (None, "")
    };
    let mut lines = vec![o.line()];
    lines.extend(
        o.text()
            .lines()
            .skip(1)
            .find(|l| variant.is_some() && l.ends_with(said)),
    );
    present(variant, &lines)
}

pub(super) fn mtp(opts: &[HelpOption]) -> Decision {
    let listed =
        live_option(opts, "--spec-type").filter(|o| choices_of(o).iter().any(|v| v == MTP_TYPE));
    match listed {
        Some(o) => present(Some(MTP_TYPE), &[o.line()]),
        None => absent(format!("the help lists no --spec-type value {MTP_TYPE}")),
    }
}

/// The TurboQuant KV types that the type lists name; the variant is that list of names.
pub(super) fn turboquant_kv(opts: &[HelpOption]) -> Decision {
    let mut types: Vec<String> = Vec::new();
    let mut lines: Vec<&str> = Vec::new();
    for o in KV_TYPE_FLAGS.iter().filter_map(|f| live_option(opts, f)) {
        let found: Vec<String> = choices_of(o)
            .into_iter()
            .filter(|v| v.starts_with(TURBO))
            .collect();
        if found.is_empty() {
            continue;
        }
        let naming = o.text().lines().find(|l| l.contains(TURBO));
        for l in std::iter::once(o.line()).chain(naming) {
            if !lines.contains(&l) {
                lines.push(l);
            }
        }
        types.extend(
            found
                .into_iter()
                .filter(|v| !types.contains(v))
                .collect::<Vec<_>>(),
        );
    }
    if types.is_empty() {
        let flags = KV_TYPE_FLAGS.join(" or ");
        return absent(format!("the help lists no {TURBO}* value for {flags}"));
    }
    present(Some(&types.join(",")), &lines)
}

/// Why a value of the setting `key` needs more than this build has: `None` when it may go to
/// the runtime. `key` is a flag without its dashes (any spelling) or an env name, as a router
/// preset takes it; the parsed help says which option it is. A `turbo*` KV type, of the model or
/// of the draft, is taken only when the help lists that value for that option, or when an
/// override says that the build has the types. The answer never holds the value.
pub(crate) fn value_refused(
    caps: &CapabilitySet,
    key: &str,
    value: &str,
) -> Option<(&'static str, ValueProblem)> {
    if !value.starts_with(TURBO) {
        return None;
    }
    let option = caps.preset_key(key).map_or(key, |k| k.listed.as_str());
    if !option.starts_with(KV_TYPE_PREFIX) {
        return None;
    }
    let capability = "turboquant_kv";
    let Some(c) = caps.get(capability).filter(|c| c.present) else {
        return Some((capability, ValueProblem::NoCapability));
    };
    let listed = caps
        .choices(&format!("--{option}"))
        .is_some_and(|types| types.iter().any(|t| t == value));
    (!listed && c.provenance != Provenance::Override)
        .then_some((capability, ValueProblem::NotListed))
}

/// Whether an operator's override, not the help, is what says that this build takes `value`
/// for the option `option` (its listed spelling, without dashes). The help's list does not
/// judge such a value.
pub(crate) fn override_takes(caps: &CapabilitySet, option: &str, value: &str) -> bool {
    let overridden = |capability: &str| {
        caps.get(capability)
            .is_some_and(|c| c.present && c.provenance == Provenance::Override)
    };
    (option.starts_with(KV_TYPE_PREFIX) && value.starts_with(TURBO) && overridden("turboquant_kv"))
        || (option == "spec-type" && value == MTP_TYPE && overridden("mtp"))
}

/// Which of the two reasons refused a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueProblem {
    NoCapability,
    NotListed,
}

/// What a CPU-only helper gets, judged by the captured help of upstream and of this build.
#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use crate::runtime::capability::from_help;
    use crate::runtime::helper_launch::tests::{UPSTREAM, def};
    use crate::runtime::helper_launch::{helper_env, role_args};
    use std::collections::BTreeMap;

    const CODACUS: &str =
        include_str!("../../tests/fixtures/runtimes/codacus/27c54b4bb/llama-server.help.txt");

    /// The device flag and its value, in whatever spelling it is passed.
    fn device(help: &str) -> Option<(String, String)> {
        let args = role_args(&def(), &from_help(help, "")).unwrap();
        let at = args
            .iter()
            .position(|a| ["--device", "-dev"].contains(&a.as_str()) || a == "none")?;
        Some((
            args[at].clone(),
            args.get(at + 1).cloned().unwrap_or_default(),
        ))
    }

    /// Verifies: REQ-RT-023/AC2
    #[test]
    fn no_device_is_given_exactly_when_the_help_offers_none() {
        let none = Some(("--device".to_string(), "none".to_string()));
        assert_eq!(device(UPSTREAM), none);
        assert_eq!(device(CODACUS), none);
        // neither spelling is listed
        let without = UPSTREAM.replace("-dev,  --device <", "--devices-of <");
        assert_eq!(device(&without), None);
        let no_none = UPSTREAM.replacen("(none = don't", "(all = every", 1);
        assert_eq!(device(&no_none), None);
    }

    /// What places a tensor, loads a second model or a projector, or is not the helper's to
    /// set, by the names the two captured helps give.
    const NOT_FOR_A_HELPER: [&str; 12] = [
        "LLAMA_ARG_OVERRIDE_TENSOR",
        "LLAMA_ARG_SPEC_DRAFT_MODEL",
        "LLAMA_ARG_SPEC_DRAFT_HF_REPO",
        "LLAMA_ARG_SPEC_DRAFT_CPU_MOE",
        "LLAMA_ARG_SPEC_TYPE",
        "LLAMA_ARG_MMPROJ",
        "LLAMA_ARG_MMPROJ_URL",
        "LLAMA_ARG_MMPROJ_OFFLOAD",
        "MTMD_BACKEND_DEVICE",
        "LLAMA_ARG_MODEL",
        "LLAMA_API_KEY",
        "HF_TOKEN",
    ];

    /// What tunes a helper on the CPU, or its log.
    const FOR_A_HELPER: [&str; 6] = [
        "LLAMA_ARG_THREADS",
        "LLAMA_ARG_BATCH",
        "LLAMA_ARG_UBATCH",
        "LLAMA_ARG_POOLING",
        "LLAMA_ARG_MLOCK",
        "LLAMA_ARG_THREADS_HTTP",
    ];

    /// Verifies: REQ-RT-023/AC2
    #[test]
    fn a_helper_takes_only_the_env_names_of_the_help_that_it_needs() {
        let set = |names: &[&str]| -> BTreeMap<String, String> {
            names
                .iter()
                .map(|n| (n.to_string(), "1".to_string()))
                .collect()
        };
        for help in [UPSTREAM, CODACUS] {
            let caps = from_help(help, "");
            let mut runtime_env = set(&NOT_FOR_A_HELPER);
            runtime_env.extend(set(&FOR_A_HELPER));
            runtime_env.insert("NOT_IN_THE_HELP".into(), "1".into());
            let got = helper_env(&[], &runtime_env, &def(), &caps).ok().unwrap();
            for name in NOT_FOR_A_HELPER {
                // a name that this help does not give is not the business of this build
                let known = caps.preset_key(name).is_some() || name.starts_with("MTMD_");
                assert_eq!(got.dropped.contains(&name.to_string()), known, "{name}");
            }
            for name in FOR_A_HELPER {
                assert_eq!(
                    got.env.vars().get(name).map(String::as_str),
                    Some("1"),
                    "{name}"
                );
            }
            assert!(got.env.vars().contains_key("NOT_IN_THE_HELP"));
            for name in NOT_FOR_A_HELPER {
                if caps.preset_key(name).is_none() {
                    continue;
                }
                let mut d = def();
                d.process_env.insert(name.into(), "1".into());
                let why = helper_env(&[], &BTreeMap::new(), &d, &caps).err().unwrap();
                assert!(why.contains(&format!("process_env.{name}")), "{why}");
                let text = if name.starts_with("MTMD_") {
                    "use a GPU"
                } else {
                    "helper does not take"
                };
                assert!(why.contains(text), "{why}");
            }
        }
    }

    /// Names that the help does not give, which would move the listener of the helper or make it
    /// log into the file of the main runtime.
    ///
    /// Verifies: REQ-RT-023/AC1, REQ-RT-023/AC2
    #[test]
    fn a_listener_or_log_file_name_never_reaches_a_helper() {
        for name in [
            "AIP_MODE",
            "AIP_HTTP_PORT",
            "AIP_PREDICT_ROUTE",
            "LLAMA_ARG_LOG_FILE",
            "LLAMA_LOG_FILE",
        ] {
            for help in [UPSTREAM, CODACUS, ""] {
                let caps = from_help(help, "");
                let runtime_env = BTreeMap::from([(name.to_string(), "1".to_string())]);
                let got = helper_env(&[], &runtime_env, &def(), &caps).ok().unwrap();
                assert_eq!(got.dropped, [name]);
                let mut d = def();
                d.process_env.insert(name.into(), "1".into());
                let why = helper_env(&[], &BTreeMap::new(), &d, &caps).err().unwrap();
                assert!(why.contains(&format!("process_env.{name}")), "{why}");
            }
        }
    }
}
