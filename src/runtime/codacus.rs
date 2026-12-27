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

/// Which of the two reasons refused a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueProblem {
    NoCapability,
    NotListed,
}
