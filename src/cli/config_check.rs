//! `lazyllama config check` (REQ-CFG-013): validate, print the effective config with secrets
//! redacted, start nothing.
use super::output::{Exit, outln};
use crate::config::{self, ConfigV1};
use serde_json::{Map, Value, json};
use std::path::Path;

const REDACTED: &str = "***";

/// Validate the config at `flag` (or the default path) and print it; exit 0 valid, 2 invalid.
pub fn run(flag: Option<&Path>, json_out: bool) -> Exit {
    let env = |k: &str| std::env::var(k).ok();
    let loaded = match config::load(flag, &env) {
        Ok(l) => l,
        Err(e) => return invalid(&e.to_string(), json_out),
    };
    let mut notes = Vec::new();
    if let Err(e) = config::resolve_control_token(&loaded.config, &loaded.path, &env, &mut notes) {
        return invalid(&e.to_string(), json_out);
    }
    let effective = redacted(&loaded.config);
    if json_out {
        let out = json!({
            "valid": true,
            "path": loaded.path.display().to_string(),
            "source": loaded.source.label(),
            "config": effective,
        });
        outln(out);
        return Exit::Ok;
    }
    outln(format!(
        "# valid: {} ({})",
        loaded.path.display(),
        loaded.source.label()
    ));
    match toml::to_string_pretty(&effective) {
        Ok(text) => super::output::out(&text),
        Err(e) => {
            eprintln!("lazyllama: cannot render the effective config: {e}");
            return Exit::Error;
        }
    }
    Exit::Ok
}

fn invalid(diagnostic: &str, json_out: bool) -> Exit {
    if json_out {
        outln(json!({ "valid": false, "error": diagnostic }));
    } else {
        eprintln!("lazyllama: invalid config (CONFIG_INVALID)\n{diagnostic}");
    }
    Exit::Usage
}

/// The effective config as JSON: unset keys dropped, every secret value replaced by `***`.
fn redacted(cfg: &ConfigV1) -> Value {
    let mut clean = cfg.clone();
    for secret in [&mut clean.control_token, &mut clean.infer_bearer] {
        if secret.is_some() {
            *secret = Some(REDACTED.to_string());
        }
    }
    drop_nulls(serde_json::to_value(&clean).unwrap_or(Value::Null))
}

fn drop_nulls(v: Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.into_iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k, drop_nulls(v)))
                .collect::<Map<_, _>>(),
        ),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    /// Verifies: REQ-CFG-013/AC1
    #[test]
    fn secrets_are_redacted_and_unset_keys_dropped() {
        let cfg = ConfigV1 {
            control_token: Some("tok".into()),
            infer_bearer: Some("key".into()),
            port: Some(8081),
            ..ConfigV1::default()
        };
        let v = redacted(&cfg);
        assert_eq!(v["control_token"], REDACTED);
        assert_eq!(v["infer_bearer"], REDACTED);
        assert_eq!(v["port"], 8081);
        assert!(v.get("host").is_none());
    }
}
