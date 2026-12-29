//! `--help` and `--version` text to a `CapabilitySet` (REQ-RT-003/AC1, REQ-RT-004). Pure: the
//! same text always gives the same set, whatever the runtime's id or path. Only the flag list
//! at the head of an option decides: a flag named in a description, or one that only contains
//! the searched flag, decides nothing. An option that the build marks as removed is recorded
//! as removed and never counts as supported.
use super::capability::{Capability, CapabilitySet, PresetKey, Provenance};
use super::fork_caps::{self, Decision};
use crate::config::secret_key;
use std::collections::{BTreeMap, BTreeSet};

/// A line that starts an option is indented less than this; the runtime indents the
/// description lines far more.
const HEADER_MAX_INDENT: usize = 16;
/// The words with which the runtime marks an option that does nothing any more.
const REMOVED_MARK: &str = "has been removed";

/// One option of the help: its flags and everything the help says about it.
pub(super) struct HelpOption {
    flags: Vec<String>,
    /// The first line, trimmed: the evidence for a capability that this option decides.
    line: String,
    /// The first line and its continuation lines.
    text: String,
}

impl HelpOption {
    pub(super) fn line(&self) -> &str {
        &self.line
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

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

/// The preset keys the live options take, as the router's option table has them: every flag
/// without its dashes and the env name. Switches list their negating flags after the positive
/// ones, and the router also takes `LLAMA_ARG_NO_…` for them.
fn preset_keys(opts: &[HelpOption]) -> BTreeMap<String, PresetKey> {
    let mut keys = BTreeMap::new();
    for o in opts.iter().filter(|o| !o.removed()) {
        let boolean = o.flags.iter().any(|f| f.starts_with("--no-"));
        let last = o
            .flags
            .iter()
            .rposition(|f| f.starts_with("--") && !f.starts_with("--no-"))
            .unwrap_or(o.flags.len().saturating_sub(1));
        let Some(listed) = o.flags.get(last).map(|f| f.trim_start_matches('-')) else {
            continue;
        };
        let key = |negated| PresetKey {
            listed: listed.to_string(),
            boolean,
            negated,
        };
        for (i, f) in o.flags.iter().enumerate() {
            let negated = boolean && i > last;
            keys.insert(f.trim_start_matches('-').to_string(), key(negated));
        }
        let envs = o.text.split("(env: ").skip(1);
        for env in envs.filter_map(|rest| rest.split_once(')').map(|(env, _)| env)) {
            keys.insert(env.to_string(), key(false));
            if boolean {
                keys.insert(env.replace("LLAMA_ARG_", "LLAMA_ARG_NO_"), key(false));
            }
        }
    }
    keys
}

/// How a capability is decided from the options.
enum Rule {
    /// Every listed flag has a live option.
    All(&'static [&'static str]),
    /// Any listed flag has a live option; the variant, when there is one, belongs to the flag.
    Any(&'static [(&'static str, Option<&'static str>)]),
    /// The options need more than their names read: a value list or a default.
    Read(fn(&[HelpOption]) -> Decision),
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
    ("moe_cache", Rule::Read(fork_caps::moe_cache)),
    (
        "moe_cache_profile",
        Rule::Any(&[("--moe-cache-profile", None)]),
    ),
    ("mtp", Rule::Read(fork_caps::mtp)),
    ("async_cpu_split", Rule::Read(fork_caps::async_cpu_split)),
    ("turboquant_kv", Rule::Read(fork_caps::turboquant_kv)),
    (
        "embedding",
        Rule::Any(&[("--embedding", None), ("--embeddings", None)]),
    ),
    (
        "rerank",
        Rule::Any(&[("--rerank", None), ("--reranking", None)]),
    ),
];

pub(super) fn live_option<'a>(opts: &'a [HelpOption], flag: &str) -> Option<&'a HelpOption> {
    opts.iter().find(|o| !o.removed() && o.lists(flag))
}

/// `(present, variant, evidence)` of one rule.
fn decide(rule: &Rule, opts: &[HelpOption]) -> Decision {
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
        Rule::Read(read) => read(opts),
    }
}

/// The text at `from` and, while it ends in a list separator or is empty, the lines after it.
fn whole_list<'a>(from: &str, mut rest: impl Iterator<Item = &'a str>) -> String {
    let mut out = from.trim().to_string();
    while out.is_empty() || out.ends_with(',') {
        match rest.next() {
            Some(l) => out.push_str(l.trim()),
            None => break,
        }
    }
    out.trim_end_matches(',').to_string()
}

/// The values that the help gives for an option: `[a|b]`, `{a,b}` or `a,b` after its flags,
/// else the list after `allowed values:`. A list may run over several lines. A placeholder such
/// as `N`, `N0,N1,...` or `<a|b>` text is not a list.
pub(super) fn choices_of(o: &HelpOption) -> Vec<String> {
    let value = |part: &str| {
        let v = part.trim().trim_matches('\'');
        let plain = !v.is_empty()
            && v.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        plain.then(|| v.to_string())
    };
    let list = |text: &str, by: char| -> Vec<String> {
        text.split(by)
            .map(value)
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default()
    };
    // a list with no brackets: only lower-case names, so that `N0,N1,...` is not one
    let bare = |t: &str| -> Option<Vec<String>> {
        let name = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "_-,".contains(c);
        (t.contains(',') && t.chars().all(name)).then(|| {
            let whole = whole_list(t, o.text.lines().skip(1));
            list(&whole, ',')
        })
    };
    let head = o
        .line
        .split_whitespace()
        .find(|t| !is_flag(t.trim_end_matches(',')));
    let listed = head.and_then(|t| {
        let square = t.strip_prefix('[').and_then(|t| t.strip_suffix(']'));
        let curly = t.strip_prefix('{').and_then(|t| t.strip_suffix('}'));
        square
            .map(|t| list(t, '|'))
            .or_else(|| curly.map(|t| list(t, ',')))
            .or_else(|| bare(t))
    });
    if let Some(found) = listed.filter(|v| v.len() > 1) {
        return found;
    }
    let mut lines = o.text.lines();
    lines
        .find_map(|l| l.split_once("allowed values:"))
        .map(|(_, rest)| list(&whole_list(rest, lines), ','))
        .unwrap_or_default()
}

fn flag_choices(opts: &[HelpOption]) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    for o in opts.iter().filter(|o| !o.removed()) {
        let found = choices_of(o);
        if !found.is_empty() {
            out.extend(o.flags.iter().map(|f| (f.clone(), found.clone())));
        }
    }
    out
}

/// Every spelling of each option that one of its names shows to carry a credential. A
/// `...-tokens` option is a count, not a credential.
fn secret_spellings(opts: &[HelpOption]) -> BTreeSet<String> {
    let secret = |f: &String| secret_key(f) && !f.ends_with("tokens");
    opts.iter()
        .filter(|o| o.flags.iter().any(secret))
        .flat_map(|o| o.flags.iter())
        .map(|f| f.trim_start_matches('-').to_string())
        .collect()
}

/// The build number and the commit of a `version:` line, in either form that a capture shows:
/// `9105 (8cef8201a)` or `0.3.0-dev (build 10818, commit 27c54b4bb)`.
pub(super) fn version_parts(version: &str) -> Option<(&str, &str)> {
    let (name, inside) = version.strip_suffix(')')?.rsplit_once('(')?;
    let (build, commit) = match inside.strip_prefix("build ") {
        Some(rest) => rest.split_once(", commit ")?,
        None => (name.trim(), inside),
    };
    let number = !build.is_empty() && build.bytes().all(|b| b.is_ascii_digit());
    (number && !commit.is_empty()).then_some((build, commit))
}

/// What follows `version:` on its line of the `--version` text.
pub(super) fn version_value(version: &str) -> Option<&str> {
    version
        .lines()
        .find_map(|l| l.trim().strip_prefix("version:"))
        .map(str::trim)
}

/// The build line of `--version`, when it has one of the two known forms.
fn build_line(version: &str) -> Option<String> {
    version_value(version)
        .filter(|v| version_parts(v).is_some())
        .map(str::to_string)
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
    let offers_none = opts
        .iter()
        .filter(|o| !o.removed() && o.text.contains("(none = "));
    set.set_takes_none(offers_none.flat_map(|o| o.flags.iter().cloned()).collect());
    set.set_keys(preset_keys(&opts));
    set.set_secret_spellings(secret_spellings(&opts));
    set.set_choices(flag_choices(&opts));
    let lists = opts.iter().filter(|o| {
        let words = o.text.split_whitespace().collect::<Vec<_>>().join(" ");
        !o.removed() && words.contains("comma-separated list")
    });
    set.set_list_values(lists.flat_map(|o| o.flags.iter().cloned()).collect());
    set.set_build(build_line(version));
    set.set_version_text(version);
    set
}
