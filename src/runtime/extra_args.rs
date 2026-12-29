//! How `extra_args` are read, in one place: the validation, the router preset, the baseline,
//! the config check and the redaction of records all see the same flags and values
//! (REQ-RT-008/AC1).
use super::capability::CapabilitySet;
use crate::config::{ConfigV2, closest, literal_secret, secret_option};
use crate::model::params;

/// What the value of a credential is shown and stored as.
pub(crate) const REDACTED: &str = "<redacted>";

/// One flag of `extra_args` with the tokens it holds.
pub(crate) struct ExtraArg<'a> {
    /// The flag without an inline value; a token that belongs to no flag stands here alone.
    pub(crate) flag: &'a str,
    pub(crate) value: Option<&'a str>,
    pub(crate) tokens: &'a [String],
    /// Why the validation refuses this credential flag, when it does.
    pub(crate) refused: Option<&'static str>,
}

/// A credential-named flag followed by a token that starts like a flag: it cannot be told
/// whether that token is its value.
pub(crate) const AMBIGUOUS: &str = "is followed by a token that starts like a flag, so it cannot \
     be told whether that is its value; LazyLlama \
     gives the runtime its own API key, and a key file can be named";

/// A credential and its value in one entry, with white space between them.
const ONE_ENTRY: &str = "is written with its value in one entry; write the flag and the value \
     as two entries, or LazyLlama \
     gives the runtime its own API key, and a key file can be named";

/// A token that starts a flag: `-x` or `--long`, not a negative number.
pub(crate) fn is_flag(t: &str) -> bool {
    t.len() > 1 && t.starts_with('-') && t.parse::<f64>().is_err()
}

/// Is the value of `flag` a credential? By its name, and by the spellings that `caps` give.
pub(crate) fn secret(flag: &str, caps: Option<&CapabilitySet>) -> bool {
    secret_option(flag) || caps.is_some_and(|c| c.is_secret_spelling(flag))
}

/// The flag that `word` begins with: quotes removed, up to the first character that no flag
/// name holds. What follows (`:VALUE`, `"VALUE`) may be a credential and is never said.
pub(crate) fn flag_name(word: &str) -> &str {
    let word = word.trim_start_matches(['"', '\'']);
    let end = word.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    end.map_or(word, |end| &word[..end])
}

/// The listed flag that `flag` begins with, the only part of a refused entry that is said.
/// The credential options of the captured helps.
const CREDENTIAL_FLAGS: &[&str] = &[
    "--api-key",
    "--api-key-file",
    "--hf-token",
    "-hft",
    "--ssl-key-file",
    "--model-url",
    "-mu",
    "--ui-mcp-proxy-header",
];

/// Is `flag` a flag that LazyLlama knows with no help at hand: of the parameter registry or of
/// its fixed lists?
pub(crate) fn known_flag(flag: &str) -> bool {
    params::is_registry_flag(flag)
        || params::is_preset_only_flag(flag)
        || params::is_switch_flag(flag)
        || CREDENTIAL_FLAGS.contains(&flag)
}

pub(crate) fn listed_name<'a>(flag: &'a str, caps: &CapabilitySet) -> Option<&'a str> {
    let name = flag_name(flag);
    (caps.is_live(name) || caps.is_removed(name)).then_some(name)
}

/// The entry at `at`, counted from 1: what a refused entry is called when no name may be said.
pub(crate) fn place(at: usize) -> String {
    format!("extra_args entry {at}")
}

/// `; did you mean ...` with the listed flag that is close to a mistyped `flag`.
pub(crate) fn near(flag: &str, caps: &CapabilitySet) -> String {
    let name = flag_name(flag);
    let long = |f: &&String| f.starts_with("--");
    let known: Vec<String> = caps.live_flags().filter(long).cloned().collect();
    closest(name, &known)
        .filter(|_| name.starts_with("--") && name.len() > 5)
        .map_or_else(String::new, |f| format!("; did you mean `{f}`?"))
}

/// Is `flag` written as a flag that may be shown: the help lists it, or it is one of the
/// fixed spellings that LazyLlama knows?
fn showable(flag: &str, caps: Option<&CapabilitySet>) -> bool {
    flag_name(flag) == flag
        && caps.is_none_or(|c| {
            c.is_live(flag)
                || c.is_removed(flag)
                || params::is_preset_only_flag(flag)
                || params::is_switch_flag(flag)
        })
}

/// An entry with white space in which a word, also after `=`, is a credential flag, as
/// `"--api-key sk-1"` or `"--alias=x --api-key sk-1"`: that flag and the text after it.
fn one_entry<'a>(token: &'a str, caps: Option<&CapabilitySet>) -> Option<(&'a str, &'a str)> {
    if !token.contains(char::is_whitespace) {
        return None;
    }
    let between = |c: char| c.is_whitespace() || c == '=';
    let flag = token
        .split(between)
        .map(flag_name)
        .find(|w| is_flag(w) && secret(w, caps))?;
    // the name is a slice of the token
    let after = flag.as_ptr() as usize - token.as_ptr() as usize + flag.len();
    let rest = token.get(after..).unwrap_or_default();
    let around = |c: char| between(c) || matches!(c, '"' | '\'' | ':');
    Some((flag, rest.trim_matches(around)))
}

/// `extra_args` flag by flag: `flag value` or `flag=value`. The token after a credential flag
/// stays with it whatever it looks like, so it is never read, or named, as a flag.
pub(crate) fn split<'a>(extra: &'a [String], caps: Option<&CapabilitySet>) -> Vec<ExtraArg<'a>> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(token) = extra.get(at) {
        if let Some((flag, value)) = one_entry(token, caps) {
            out.push(ExtraArg {
                flag,
                value: Some(value),
                tokens: &extra[at..=at],
                refused: Some(ONE_ENTRY),
            });
            at += 1;
            continue;
        }
        let flagged = is_flag(token);
        let (flag, inline) = match token.split_once('=') {
            Some((head, v)) if flagged => (head, Some(v)),
            _ => (token.as_str(), None),
        };
        // a count (`...-tokens`) takes no flag as its value
        let value_next = flagged && hidden(flag, caps);
        let next = extra
            .get(at + 1)
            .filter(|_| flagged && inline.is_none())
            .filter(|n| value_next || (!is_flag(n) && one_entry(n, caps).is_none()));
        let len = 1 + usize::from(next.is_some());
        out.push(ExtraArg {
            flag,
            value: inline.or(next.map(String::as_str)),
            tokens: &extra[at..at + len],
            refused: (value_next && next.is_some_and(|n| is_flag(n))).then_some(AMBIGUOUS),
        });
        at += len;
    }
    out
}

/// The first credential flag that is refused, and why. It names no other token.
pub(crate) fn refused<'a>(
    extra: &'a [String],
    caps: Option<&CapabilitySet>,
) -> Option<(&'a str, &'static str)> {
    split(extra, caps)
        .into_iter()
        .find_map(|a| a.refused.map(|why| (a.flag, why)))
}

/// Is the value of this flag or preset key hidden? A `...-tokens` flag is a count
/// (`--image-max-tokens`), and hiding "1024" hides nothing.
pub(crate) fn hidden(flag: &str, caps: Option<&CapabilitySet>) -> bool {
    secret(flag, caps) && !flag.to_ascii_lowercase().ends_with("tokens")
}

/// The arguments as they are shown and stored. The hidden values go to `secrets`, so that no
/// log line or failure text shows one.
pub(crate) fn redact(
    args: &[String],
    caps: Option<&CapabilitySet>,
    secrets: &mut Vec<String>,
) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    for a in split(args, caps) {
        let hide = |v: &&str| {
            // also a header or a proxy URL, whose flag has no credential name
            hidden(a.flag, caps) || a.refused == Some(ONE_ENTRY) || literal_secret(a.flag, v)
        };
        let Some(value) = a.value.filter(hide) else {
            out.extend_from_slice(a.tokens);
            continue;
        };
        secrets.push(value.to_string());
        if a.tokens.len() == 1 {
            out.push(format!("{}={REDACTED}", a.flag));
        } else {
            out.push(a.flag.to_string());
            out.push(REDACTED.to_string());
        }
    }
    out
}

/// The list as `profile show` and `config check` print it. A list that no start takes (a
/// refused credential, or a token that belongs to no flag) may hold a credential anywhere:
/// only its plain flags are shown.
pub(crate) fn shown(args: &[String], caps: Option<&CapabilitySet>) -> Vec<String> {
    let split = split(args, caps);
    let runs = split
        .iter()
        .all(|a| a.refused.is_none() && is_flag(a.flag) && showable(a.flag, caps));
    if runs {
        return redact(args, caps, &mut Vec::new());
    }
    let plain = |a: &str| is_flag(a) && showable(a, caps);
    let tokens = split.iter().flat_map(|a| {
        // the token after a credential flag is its value, also when it looks like a flag
        let hide = move |(at, t): (usize, &String)| {
            let value = at > 0 && secret(a.flag, caps);
            if plain(t) && !value {
                t.as_str()
            } else {
                REDACTED
            }
            .to_string()
        };
        a.tokens.iter().enumerate().map(hide)
    });
    tokens.collect()
}

/// Every credential value that the config hands to a runtime: in `extra_args`, the preset
/// globals and the env tables. None of them belongs in a log line.
pub(crate) fn config_secrets(cfg: &ConfigV2, caps: Option<&CapabilitySet>) -> Vec<String> {
    let mut out = Vec::new();
    for p in cfg.profiles.values() {
        redact(&p.extra_args, caps, &mut out);
    }
    let globals = cfg.runtimes.values().flat_map(|r| &r.preset_globals);
    out.extend(
        globals
            .filter(|(k, v)| hidden(k, caps) || literal_secret(k, v))
            .map(|(_, v)| v.clone()),
    );
    let envs = cfg.runtimes.values().map(|r| &r.env);
    let envs = envs.chain(cfg.profiles.values().map(|p| &p.process_env));
    let envs = envs.chain(cfg.helpers.values().map(|h| &h.process_env));
    out.extend(
        envs.flatten()
            .filter(|(k, v)| literal_secret(k, v))
            .map(|(_, v)| v.clone()),
    );
    out.retain(|v| !v.is_empty());
    // the longest first: a value that begins another must not leave the rest of it
    out.sort_by_key(|v| std::cmp::Reverse(v.len()));
    out
}

#[cfg(test)]
mod tests {
    use super::redact;

    /// Verifies: REQ-SEC-006/AC1
    ///
    /// The second line behind the config's refusal of a literal credential.
    #[test]
    fn the_short_form_of_a_credential_is_redacted() {
        let args = ["-hft", "hf_1", "--alias", "a"].map(String::from);
        let mut secrets = Vec::new();
        let shown = redact(&args, None, &mut secrets);
        assert_eq!(shown, ["-hft", "<redacted>", "--alias", "a"]);
        assert_eq!(secrets, ["hf_1"]);
    }
}
