//! How `extra_args` are read, in one place: the validation, the router preset, the baseline,
//! the config check and the redaction of records all see the same flags and values
//! (REQ-RT-008/AC1).
use crate::config::secret_key;

/// One flag of `extra_args` with the tokens it holds.
pub(crate) struct ExtraArg<'a> {
    /// The flag without an inline value; a token that belongs to no flag stands here alone.
    pub(crate) flag: &'a str,
    pub(crate) value: Option<&'a str>,
    pub(crate) tokens: &'a [String],
    /// A credential-named flag followed by a token that starts like a flag: it cannot be told
    /// whether that token is its value. The validation refuses it.
    pub(crate) ambiguous: bool,
}

/// A token that starts a flag: `-x` or `--long`, not a negative number.
pub(crate) fn is_flag(t: &str) -> bool {
    t.len() > 1 && t.starts_with('-') && t.parse::<f64>().is_err()
}

/// `extra_args` flag by flag: `flag value` or `flag=value`. The token after a credential-named
/// flag stays with it whatever it looks like, so it is never read, or named, as a flag.
pub(crate) fn split(extra: &[String]) -> Vec<ExtraArg<'_>> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(token) = extra.get(at) {
        let flagged = is_flag(token);
        let (flag, inline) = match token.split_once('=') {
            Some((head, v)) if flagged => (head, Some(v)),
            _ => (token.as_str(), None),
        };
        let secret = flagged && secret_key(flag);
        let next = extra
            .get(at + 1)
            .filter(|n| flagged && inline.is_none() && (secret || !is_flag(n)));
        let len = 1 + usize::from(next.is_some());
        out.push(ExtraArg {
            flag,
            value: inline.or(next.map(String::as_str)),
            tokens: &extra[at..at + len],
            ambiguous: secret && next.is_some_and(|n| is_flag(n)),
        });
        at += len;
    }
    out
}

/// The first credential-named flag whose value cannot be told from a flag.
pub(crate) fn ambiguous(extra: &[String]) -> Option<&str> {
    split(extra)
        .into_iter()
        .find(|a| a.ambiguous)
        .map(|a| a.flag)
}

/// What to say of an `ambiguous` flag. It names no token after it.
pub(crate) const AMBIGUOUS: &str = "is followed by a token that starts like a flag, so it cannot \
     be told whether that is its value; set the credential through the runtime's `env`";
