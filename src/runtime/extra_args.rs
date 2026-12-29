//! How `extra_args` are read, in one place: the validation, the router preset, the baseline,
//! the config check and the redaction of records all see the same flags and values
//! (REQ-RT-008/AC1).
use super::capability::CapabilitySet;
use crate::config::{ConfigV2, secret_option};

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
     be told whether that is its value; set the credential through the runtime's `env`";

/// A credential and its value in one entry, with white space between them.
const ONE_ENTRY: &str = "is written with its value in one entry; write the flag and the value \
     as two entries, or set the credential through the runtime's `env`";

/// A token that starts a flag: `-x` or `--long`, not a negative number.
pub(crate) fn is_flag(t: &str) -> bool {
    t.len() > 1 && t.starts_with('-') && t.parse::<f64>().is_err()
}

/// Is the value of `flag` a credential? By its name, and by the spellings that `caps` give.
pub(crate) fn secret(flag: &str, caps: Option<&CapabilitySet>) -> bool {
    secret_option(flag) || caps.is_some_and(|c| c.is_secret_spelling(flag))
}

/// `"--api-key sk-1"` in one entry: the credential flag and the text after it.
fn one_entry<'a>(token: &'a str, caps: Option<&CapabilitySet>) -> Option<(&'a str, &'a str)> {
    let (head, rest) = token.trim_start().split_once(char::is_whitespace)?;
    (!head.contains('=') && secret(head, caps)).then(|| (head, rest.trim()))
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
        let hidden = flagged && secret(flag, caps);
        let next = extra
            .get(at + 1)
            .filter(|n| flagged && inline.is_none() && (hidden || !is_flag(n)));
        let len = 1 + usize::from(next.is_some());
        out.push(ExtraArg {
            flag,
            value: inline.or(next.map(String::as_str)),
            tokens: &extra[at..at + len],
            refused: (hidden && next.is_some_and(|n| is_flag(n))).then_some(AMBIGUOUS),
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
        let Some(value) = a.value.filter(|_| hidden(a.flag, caps)) else {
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

/// Every credential value that the config hands to a runtime: in `extra_args` and in the
/// preset globals. None of them belongs in a log line.
pub(crate) fn config_secrets(cfg: &ConfigV2, caps: Option<&CapabilitySet>) -> Vec<String> {
    let mut out = Vec::new();
    for p in cfg.profiles.values() {
        redact(&p.extra_args, caps, &mut out);
    }
    let globals = cfg.runtimes.values().flat_map(|r| &r.preset_globals);
    out.extend(
        globals
            .filter(|(k, _)| hidden(k, caps))
            .map(|(_, v)| v.clone()),
    );
    out.retain(|v| !v.is_empty());
    out
}
