//! A literal secret in the tables that reach a runtime makes a v2 config invalid
//! (REQ-SEC-003/AC3, INV-16). The same judgement says what `config check` hides and what is
//! taken out of runtime output.
use super::ini::{Ini, ini_error};
use super::schema_v2::ConfigV2;
use super::validation::ConfigError;
use super::{secret_key, secret_option};
use crate::runtime::extra_args::{flag_name, is_flag, known_flag, split};
use std::collections::BTreeMap;
use std::path::Path;

/// What the diagnostic says instead: no key of the config can hold such a value.
const EXPECTED: &str = "no literal secret: LazyLlama gives the runtime its own API key, and a \
     key file can be named (`--api-key-file`, `--ssl-key-file`, `*_FILE`)";

/// The short spelling that a value can be written against (`-hftVALUE`).
const HF_SHORT: &str = "-hft";

/// Nothing or a switch is no secret. A number can be one: a key of digits is a key.
fn harmless(value: &str) -> bool {
    let v = value.trim();
    v.is_empty()
        || ["true", "false", "on", "off", "yes", "no", "auto"]
            .iter()
            .any(|w| v.eq_ignore_ascii_case(w))
}

/// Is `name` a credential's by plural words alone (`n-tokens`, `API_KEYS`)? With a number as
/// its value such a name is a count. `lower` is `name` in lower case with `-` for `_`.
fn only_plural(lower: &str) -> bool {
    let plural = |w: &str| {
        w.trim_end_matches(|c: char| c.is_ascii_digit())
            .ends_with('s')
    };
    let mut words = lower.split('-').filter(|w| credential_word(w)).peekable();
    words.peek().is_some() && words.all(plural)
}

/// A URL anywhere in `value` with a credential: a user part (`http://token@host`,
/// `http://user:password@host`), or a query value such as `?token=x`.
fn url_credential(value: &str) -> bool {
    value.split("://").skip(1).any(|rest| {
        let url = rest.split(char::is_whitespace).next().unwrap_or_default();
        let authority = url.split(['/', '?', '#']).next().unwrap_or_default();
        let user = authority
            .rsplit_once('@')
            .is_some_and(|(user, _)| !user.is_empty());
        let query = url.split_once('?').map_or("", |(_, q)| q);
        let secret_query = query.split(['&', '#']).any(|pair| {
            pair.split_once('=')
                .is_some_and(|(name, v)| secret_key(name) && !harmless(v))
        });
        user || secret_query
    })
}

/// The value of a proxy variable or option, with or without a scheme: `user:password@host`. The
/// password can hold `/` or `#`, so nothing ends it but the last `@`.
fn proxy_password(name: &str, value: &str) -> bool {
    if !name.to_ascii_lowercase().ends_with("proxy") {
        return false;
    }
    let value = value.split_once("://").map_or(value, |(_, rest)| rest);
    value
        .rsplit_once('@')
        .and_then(|(user, _)| user.split_once(':'))
        .is_some_and(|(_, password)| !password.is_empty())
}

/// A header line that carries a credential: `Authorization: x`, `Bearer x`, `X-Api-Key: x`. A
/// list of header names (`--cors-headers`) holds none.
fn header_credential(name: &str, value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    if !name.to_ascii_lowercase().contains("header") {
        return false;
    }
    let bearer = value
        .split_once("bearer ")
        .is_some_and(|(_, t)| !t.trim().is_empty());
    let named = value.split_once(':').is_some_and(|(header, v)| {
        let header = header.trim();
        (secret_key(header) || header.ends_with("authorization") || header.ends_with("cookie"))
            && !v.trim().is_empty()
    });
    bearer || named
}

/// Endings of a word of an env variable or a preset key that names a credential.
const CREDENTIAL_WORDS: &[&str] = &[
    "key",
    "token",
    "secret",
    "password",
    "passwd",
    "bearer",
    "authorization",
];

/// Is `name` a credential's? A flag is judged by `secret_option`. An env variable or a preset
/// key is judged by its words, so that `TIKTOKEN_CACHE_DIR` or `SSLKEYLOGFILE` are none.
pub(super) fn credential_name(name: &str) -> bool {
    if name.starts_with('-') {
        return secret_option(name);
    }
    let lower = name.to_ascii_lowercase();
    lower.split(['-', '_']).any(credential_word)
}

/// `TS_AUTHKEY`, `OPENAIKEY`, `API_KEY2`: the digits and a plural `s` behind a word hide
/// nothing.
fn credential_word(word: &str) -> bool {
    let word = word.trim_end_matches(|c: char| c.is_ascii_digit());
    let word = word.strip_suffix('s').unwrap_or(word);
    word == "hft"
        || word.contains("secretkey")
        || CREDENTIAL_WORDS.iter().any(|w| word.ends_with(w))
}

/// Has `value` itself the form of a credential, whatever key holds it: a URL or a proxy form
/// with a credential, a header line, or a credential flag with its value?
pub(super) fn credential_form(value: &str) -> bool {
    let flag_with_value = || {
        let mut words = value.split_whitespace().peekable();
        while let Some(word) = words.next() {
            let (flag, inline) = word
                .split_once('=')
                .map_or((word, false), |(f, _)| (f, true));
            if flag.starts_with('-') && secret_option(flag) && (inline || words.peek().is_some()) {
                return true;
            }
        }
        false
    };
    url_credential(value)
        || proxy_password("proxy", value)
        || header_credential("header", value)
        || flag_with_value()
}

/// Does a value of `name`, a flag, a preset key or an env variable, carry a secret?
pub(crate) fn literal(name: &str, value: &str) -> bool {
    // white space around a preset key hides nothing
    let name = name.trim();
    if url_credential(value) || proxy_password(name, value) || header_credential(name, value) {
        return true;
    }
    let lower = name.to_ascii_lowercase().replace('_', "-");
    // a file or a directory is named, not its content
    let names_a_file = ["-file", "-path", "-dir"]
        .iter()
        .any(|end| lower.ends_with(end));
    let count = value.trim().parse::<f64>().is_ok() && only_plural(&lower);
    !names_a_file && !count && credential_name(name) && !harmless(value)
}

/// The place of the first literal secret of `extra_args`: what to call it, never its text.
fn in_extra_args(extra: &[String]) -> Option<String> {
    let mut next = 1;
    let mut after_credential = false;
    // quotes around or inside a flag hide nothing
    let unquoted: Vec<String> = extra.iter().map(|t| t.replace(['"', '\''], "")).collect();
    for a in split(&unquoted, None) {
        let at = next;
        next += a.tokens.len();
        let at = format!("entry {at}");
        if !is_flag(a.flag) {
            // a token that belongs to no flag, right after a credential flag: its value
            if after_credential && !harmless(a.flag) {
                return Some(format!("{at}, after a credential flag"));
            }
            after_credential = false;
            continue;
        }
        let plain = flag_name(a.flag);
        after_credential = a.value.is_none_or(str::is_empty) && secret_option(plain);
        // `--hf-token:VALUE`, `--api-key"VALUE`, `-hftVALUE`
        let attached = a.flag[plain.len()..].trim_matches(['"', '\'', ':', ' ']);
        let short = plain.len() > HF_SHORT.len() && plain.starts_with(HF_SHORT);
        // `--api-keyVALUE`: a credential option with its value stuck to it
        let stuck = ["--api-key", "--hf-token"]
            .iter()
            .any(|known| plain.starts_with(known) && plain != *known && !plain.ends_with("-file"));
        if (secret_option(plain) && literal(plain, attached)) || short || stuck {
            return Some(format!("a credential option at {at}"));
        }
        if a.value.is_some_and(|v| literal(plain, v)) {
            // only a flag that is known to be one is said: a typed one can hold a value
            let known = plain == a.flag && known_flag(plain);
            let what = if known && secret_option(plain) {
                format!("`{plain}`")
            } else if known {
                format!("`{plain}` at {at}")
            } else {
                at
            };
            return Some(what);
        }
    }
    None
}

fn refuse(file: &Path, table: String, what: &str) -> ConfigError {
    ConfigError::at(
        file,
        &table,
        EXPECTED,
        format!("a secret in {what} (value not shown)"),
    )
}

fn check_table(
    file: &Path,
    table: &str,
    entries: &BTreeMap<String, String>,
) -> Result<(), ConfigError> {
    match entries.iter().find(|(k, v)| literal(k, v)) {
        Some((name, _)) => Err(refuse(
            file,
            format!("{table}.{name}"),
            &format!("`{name}`"),
        )),
        None => Ok(()),
    }
}

/// A secret of the router INI that a migration reads, named where it stands.
pub(super) fn check_ini(ini: &Ini, file: &Path) -> Result<(), ConfigError> {
    let globals = ini.globals.iter().map(|k| ("*", k.key.clone(), k));
    let sections = ini.sections.iter().flat_map(|s| {
        let flag = |k: &str| format!("--{k}");
        s.keys
            .iter()
            .map(move |k| (s.name.as_str(), flag(&k.key), k))
    });
    match globals
        .chain(sections)
        .find(|(_, n, k)| literal(n, &k.value))
    {
        Some((section, _, k)) => Err(ini_error(
            file,
            k.line,
            &format!("[{section}] {}", k.key),
            EXPECTED,
            "a secret (value not shown)",
        )),
        None => Ok(()),
    }
}

/// Every table of the config whose values reach a runtime process.
pub(super) fn check(cfg: &ConfigV2, file: &Path) -> Result<(), ConfigError> {
    for (id, r) in &cfg.runtimes {
        check_table(file, &format!("runtimes.{id}.env"), &r.env)?;
        check_table(
            file,
            &format!("runtimes.{id}.preset_globals"),
            &r.preset_globals,
        )?;
    }
    for (id, p) in &cfg.profiles {
        check_table(file, &format!("profiles.{id}.process_env"), &p.process_env)?;
        if let Some(what) = in_extra_args(&p.extra_args) {
            return Err(refuse(file, format!("profiles.{id}.extra_args"), &what));
        }
    }
    for (id, h) in &cfg.helpers {
        check_table(file, &format!("helpers.{id}.process_env"), &h.process_env)?;
    }
    Ok(())
}
