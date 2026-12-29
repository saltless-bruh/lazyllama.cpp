//! A literal secret in the tables that reach a runtime makes a v2 config invalid
//! (REQ-SEC-003/AC3, INV-16). The same judgement says what `config check` hides and what is
//! taken out of runtime output.
use super::schema_v2::ConfigV2;
use super::validation::ConfigError;
use super::{secret_key, secret_option};
use crate::runtime::extra_args::{flag_name, is_flag, split};
use std::collections::BTreeMap;
use std::path::Path;

/// What the diagnostic says instead: no key of the config can hold such a value.
const EXPECTED: &str = "no literal secret: LazyLlama gives the runtime its own API key, and a \
     key file can be named (`--api-key-file`, `--ssl-key-file`, `*_FILE`)";

/// The short spelling that a value can be written against (`-hftVALUE`).
const HF_SHORT: &str = "-hft";

/// Nothing, a number or a switch is no secret.
fn harmless(value: &str) -> bool {
    let v = value.trim();
    v.is_empty()
        || v.parse::<f64>().is_ok()
        || ["true", "false", "on", "off", "yes", "no", "auto"]
            .iter()
            .any(|w| v.eq_ignore_ascii_case(w))
}

/// `http://user:password@host` anywhere in `value`.
fn url_with_password(value: &str) -> bool {
    value.split("://").skip(1).any(|rest| {
        let end = |c: char| matches!(c, '/' | '?' | '#') || c.is_whitespace();
        let authority = rest.split(end).next().unwrap_or_default();
        authority
            .rsplit_once('@')
            .and_then(|(user, _)| user.split_once(':'))
            .is_some_and(|(_, password)| !password.is_empty())
    })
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

/// Does a value of `name`, a flag, a preset key or an env variable, carry a secret?
pub(crate) fn literal(name: &str, value: &str) -> bool {
    if url_with_password(value) || header_credential(name, value) {
        return true;
    }
    let lower = name.to_ascii_lowercase().replace('_', "-");
    // a file is named, not its content; a `...tokens` option or variable is a count
    let names_a_file = lower.ends_with("-file") || lower.ends_with("-path");
    let count = lower.ends_with("tokens") && (name.starts_with('-') || lower.starts_with("llama"));
    !names_a_file && !count && secret_option(name) && !harmless(value)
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
        if let Some(value) = a.value.filter(|v| literal(plain, v)) {
            let clean = plain == a.flag;
            let what = if clean && secret_option(plain) {
                format!("`{plain}`")
            } else if value.contains("://") || clean {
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
