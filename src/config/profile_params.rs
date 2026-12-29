//! The params of a profile: each is a key of the parameter registry, with a value of its kind.

use super::found;
use super::schema_v2_defs::Profile;
use super::validation::{ConfigError, closest};
use crate::model::params;
use std::path::Path;

/// The keys of a profile that are no registry param.
const PROFILE_KEYS: [&str; 9] = [
    "runtime",
    "model",
    "extra_args",
    "process_env",
    "serve",
    "description",
    "tags",
    "est_vram_gb",
    "est_ram_gb",
];

/// Every other key of a profile is a param of the registry, with a value of its kind.
pub(super) fn check_params(id: &str, p: &Profile, file: &Path) -> Result<(), ConfigError> {
    for (name, value) in &p.params {
        let Err(expected) = params::check(name, value) else {
            continue;
        };
        let key = format!("profiles.{id}.{name}");
        if params::lookup(name).is_some() {
            let found = found::value(&key, value);
            return Err(ConfigError::at(file, &key, &expected, found));
        }
        let known: Vec<String> = PROFILE_KEYS
            .iter()
            .copied()
            .chain(params::PARAMS.iter().map(|s| s.name))
            .map(str::to_string)
            .collect();
        let mut e = ConfigError::at(file, &key, &expected, found::hidden(value));
        e.hint = closest(name, &known).map(|k| format!("did you mean `{k}`?"));
        return Err(e);
    }
    Ok(())
}
