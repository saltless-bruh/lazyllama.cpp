//! `--help` and `--version` text to a `CapabilitySet` (REQ-RT-003/AC1, REQ-RT-004). Pure: the
//! same text always gives the same set, whatever the runtime's id or path. Only the flag list
//! at the head of an option decides: a flag named in a description, or one that only contains
//! the searched flag, decides nothing. An option that the build marks as removed is recorded
//! as removed and never counts as supported.
use super::capability::{Capability, CapabilitySet, Provenance};
use std::collections::BTreeSet;

/// A line that starts an option is indented less than this; the runtime indents the
/// description lines far more.
const HEADER_MAX_INDENT: usize = 16;
/// The words with which the runtime marks an option that does nothing any more.
const REMOVED_MARK: &str = "has been removed";

/// One option of the help: its flags and everything the help says about it.
struct HelpOption {
    flags: Vec<String>,
    /// The first line, trimmed: the evidence for a capability that this option decides.
    line: String,
    /// The first line and its continuation lines.
    text: String,
}

impl HelpOption {
    fn removed(&self) -> bool {
        self.text.contains(REMOVED_MARK)
    }

    fn lists(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f == flag)
    }
}

/// `-x` or `--long`; a rule such as `-----` in a section title is not a flag.
fn is_flag(t: &str) -> bool {
    t.starts_with('-')
        && t.trim_start_matches('-')
            .starts_with(|c: char| c.is_ascii_alphanumeric())
}

fn header_flags(trimmed: &str) -> Vec<String> {
    trimmed
        .split_whitespace()
        .map(|t| t.trim_end_matches(','))
        .take_while(|t| is_flag(t))
        .map(str::to_string)
        .collect()
}

fn options(help: &str) -> Vec<HelpOption> {
    let mut out: Vec<HelpOption> = Vec::new();
    for raw in help.lines() {
        let trimmed = raw.trim();
        let indent = raw.len() - raw.trim_start().len();
        let flags = header_flags(trimmed);
        if trimmed.starts_with('-') && indent < HEADER_MAX_INDENT && !flags.is_empty() {
            out.push(HelpOption {
                flags,
                line: trimmed.to_string(),
                text: trimmed.to_string(),
            });
        } else if let Some(last) = out.last_mut() {
            last.text.push('\n');
            last.text.push_str(trimmed);
        }
    }
    out
}

/// How a capability is decided from the options.
enum Rule {
    /// Every listed flag has a live option.
    All(&'static [&'static str]),
    /// Any listed flag has a live option; the variant, when there is one, belongs to the flag.
    Any(&'static [(&'static str, Option<&'static str>)]),
    /// No spelling is verified against a captured help yet: never detected from help, so only
    /// `capability_overrides` can set it (INV-02). The text is the evidence.
    Unverified(&'static str),
    /// The live option `flag` lists a value that starts with one of `prefixes`.
    Value {
        flag: &'static str,
        prefixes: &'static [&'static str],
    },
}

/// Appendix C: the capabilities a help text decides.
const RULES: &[(&str, Rule)] = &[
    (
        "native_router",
        Rule::All(&["--models-preset", "--models-max"]),
    ),
    ("no_autoload", Rule::Any(&[("--no-models-autoload", None)])),
    ("metrics", Rule::Any(&[("--metrics", None)])),
    (
        "cpu_moe",
        Rule::Any(&[("--n-cpu-moe", None), ("-ncmoe", None)]),
    ),
    (
        "override_tensor",
        Rule::Any(&[("--override-tensor", None), ("-ot", None)]),
    ),
    ("jinja", Rule::Any(&[("--jinja", None)])),
    (
        "draft_model",
        Rule::Any(&[("--model-draft", None), ("--spec-draft-model", None)]),
    ),
    ("alias", Rule::Any(&[("--alias", None)])),
    ("api_key", Rule::Any(&[("--api-key", None)])),
    (
        "moe_cache",
        Rule::Any(&[
            ("--moe-cache-slots", Some("slots")),
            ("--moe-cache", Some("mib")),
        ]),
    ),
    (
        "moe_cache_profile",
        Rule::Any(&[("--moe-cache-profile", None)]),
    ),
    (
        "mtp",
        Rule::Value {
            flag: "--spec-type",
            prefixes: &["draft-mtp"],
        },
    ),
    (
        "async_cpu_split",
        Rule::Any(&[("--no-sched-async-cpu", Some("default-on"))]),
    ),
    (
        "turboquant_kv",
        Rule::Unverified("no fixture-verified spelling; T4.13"),
    ),
    (
        "embedding",
        Rule::Any(&[("--embedding", None), ("--embeddings", None)]),
    ),
    (
        "rerank",
        Rule::Any(&[("--rerank", None), ("--reranking", None)]),
    ),
];

fn live_option<'a>(opts: &'a [HelpOption], flag: &str) -> Option<&'a HelpOption> {
    opts.iter().find(|o| !o.removed() && o.lists(flag))
}

/// Words of an option's text: values such as `draft-mtp` in `[none|draft-mtp]`.
fn values(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || "|[](){},:;=".contains(c))
        .filter(|w| !w.is_empty())
}

/// `(present, variant, evidence)` of one rule.
fn decide(rule: &Rule, opts: &[HelpOption]) -> (bool, Option<String>, String) {
    match rule {
        Rule::All(flags) => {
            let found: Vec<Option<&HelpOption>> =
                flags.iter().map(|f| live_option(opts, f)).collect();
            if found.iter().all(Option::is_some) {
                let lines: Vec<&str> = found.iter().flatten().map(|o| o.line.as_str()).collect();
                (true, None, lines.join(" | "))
            } else {
                (
                    false,
                    None,
                    format!("the help lists no option for {}", flags.join(" and ")),
                )
            }
        }
        Rule::Any(flags) => {
            for (flag, variant) in *flags {
                if let Some(o) = live_option(opts, flag) {
                    return (true, variant.map(str::to_string), o.line.clone());
                }
            }
            let names: Vec<&str> = flags.iter().map(|(f, _)| *f).collect();
            (
                false,
                None,
                format!("the help lists no option {}", names.join(" or ")),
            )
        }
        Rule::Unverified(why) => (false, None, (*why).to_string()),
        Rule::Value { flag, prefixes } => match live_option(opts, flag) {
            Some(o) if values(&o.text).any(|w| prefixes.iter().any(|p| w.starts_with(p))) => {
                (true, None, o.line.clone())
            }
            Some(_) => (
                false,
                None,
                format!(
                    "the help lists {flag} but none of its values starts with {}",
                    prefixes.join(" or ")
                ),
            ),
            None => (false, None, format!("the help lists no option {flag}")),
        },
    }
}

/// The build line of `--version`: `version: 9105 (8cef8201a)` gives `9105 (8cef8201a)`.
fn build_line(version: &str) -> Option<String> {
    version
        .lines()
        .find_map(|l| l.trim().strip_prefix("version:"))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// The capabilities that a help text decides, with the help line as evidence. A capability
/// whose option is not listed is recorded as absent and says what was missing.
pub fn from_help(help: &str, version: &str) -> CapabilitySet {
    let opts = options(help);
    let mut set = CapabilitySet::from_entries(RULES.iter().map(|(name, rule)| {
        let (present, variant, evidence) = decide(rule, &opts);
        (
            (*name).to_string(),
            Capability {
                present,
                variant,
                provenance: Provenance::ProbeHelp,
                evidence: Some(evidence),
            },
        )
    }));
    let mut live = BTreeSet::new();
    let mut removed = BTreeSet::new();
    for o in &opts {
        let into = if o.removed() { &mut removed } else { &mut live };
        into.extend(o.flags.iter().cloned());
    }
    set.set_flags(live, removed);
    set.set_build(build_line(version));
    set
}
