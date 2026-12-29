//! Capability data model (REQ-RT-003/AC1): per capability whether it is present, which variant,
//! how that was decided and the evidence string (REQ-RT-003, REQ-RT-004). `from_help` reads a
//! help text, `probe` runs the binary, `probe_api` asks a running server.
use std::collections::{BTreeMap, BTreeSet};

/// How a capability value was decided (Appendix C, REQ-RT-003/AC1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    ProbeHelp,
    ProbeVersion,
    ProbeApi,
    ProbeBinary,
    Override,
}

impl Provenance {
    /// The recorded form, for example `probe:help`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProbeHelp => "probe:help",
            Self::ProbeVersion => "probe:version",
            Self::ProbeApi => "probe:api",
            Self::ProbeBinary => "probe:binary",
            Self::Override => "override",
        }
    }
}

impl serde::Serialize for Provenance {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Capability {
    pub present: bool,
    /// Build-specific form of the capability, for example a flag spelling or `default-on`.
    pub variant: Option<String>,
    pub provenance: Provenance,
    /// The string that decided the value, for example the matched help line.
    pub evidence: Option<String>,
}

/// How the router lists a preset key: the last long spelling of the option that takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetKey {
    pub listed: String,
    /// A switch: it has a `--no-` spelling.
    pub boolean: bool,
    /// This spelling turns the switch off.
    pub negated: bool,
}

/// The capabilities of one runtime build, by Appendix C name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapabilitySet {
    entries: BTreeMap<String, Capability>,
    /// Flag spellings that the help lists as live options.
    live: BTreeSet<String>,
    /// Flag spellings that the help lists only as removed arguments.
    removed: BTreeSet<String>,
    /// Every preset key the help accepts: spellings without dashes and env names.
    keys: BTreeMap<String, PresetKey>,
    /// The values the help gives for an option, by flag spelling.
    choices: BTreeMap<String, Vec<String>>,
    /// Flag spellings whose help says that the value is a comma-separated list.
    list_values: BTreeSet<String>,
    /// Every spelling, without dashes, of the options that carry a credential.
    secret_spellings: BTreeSet<String>,
    /// Flag spellings whose help says what the value `none` does.
    takes_none: BTreeSet<String>,
    /// The build line of `--version`, for example `9105 (8cef8201a)`.
    build: Option<String>,
    /// The whole `--version` text: the fingerprint reads the compiler and the like from it.
    version_text: Option<String>,
}

impl serde::Serialize for CapabilitySet {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = s.serialize_struct("CapabilitySet", 2)?;
        st.serialize_field("build", &self.build)?;
        st.serialize_field("capabilities", &self.entries)?;
        st.end()
    }
}

/// Every capability name (Appendix C, plus the helper roles `embedding` and `rerank`).
pub const KNOWN_CAPABILITIES: &[&str] = &[
    "native_router",
    "no_autoload",
    "model_load_api",
    "metrics",
    "cpu_moe",
    "override_tensor",
    "jinja",
    "draft_model",
    "alias",
    "api_key",
    "moe_cache",
    "moe_cache_profile",
    "moe_trace",
    "mtp",
    "async_cpu_split",
    "turboquant_kv",
    "host_register_env",
    "expert_prefetch_env",
    "embedding",
    "rerank",
];

/// `capability_overrides` names a capability that does not exist (REQ-RT-003/AC1).
#[derive(Debug, thiserror::Error)]
#[error("capability_overrides.{0} is not a capability name (known: {known})", known = KNOWN_CAPABILITIES.join(", "))]
pub struct UnknownCapability(pub String);

pub use super::capability_help::from_help;
pub use super::capability_probe::{ApiCaps, ProbeError, probe, probe_api};

impl CapabilitySet {
    pub fn from_entries(entries: impl IntoIterator<Item = (String, Capability)>) -> Self {
        Self {
            entries: entries.into_iter().collect(),
            ..Self::default()
        }
    }

    /// The `--version` build line, when the probe read one.
    pub fn build(&self) -> Option<&str> {
        self.build.as_deref()
    }

    /// The text that `--version` printed, when the probe read it.
    pub fn version_text(&self) -> Option<&str> {
        self.version_text.as_deref()
    }

    pub(super) fn set_secret_spellings(&mut self, names: BTreeSet<String>) {
        self.secret_spellings = names;
    }

    /// Does the help give `name` as a spelling of a credential option?
    pub(crate) fn is_secret_spelling(&self, name: &str) -> bool {
        self.secret_spellings.contains(name.trim_start_matches('-'))
    }

    /// Every flag that the help lists as an option that works.
    pub(crate) fn live_flags(&self) -> impl Iterator<Item = &String> {
        self.live.iter()
    }

    /// Does the help list `flag` as an option that works?
    pub fn is_live(&self, flag: &str) -> bool {
        self.live.contains(flag)
    }

    /// Does the help list `flag` only as a removed argument? A removed argument is never
    /// supported, whatever the registry calls its primary spelling.
    pub fn is_removed(&self, flag: &str) -> bool {
        !self.live.contains(flag) && self.removed.contains(flag)
    }

    /// The listing form of a preset key, when the help has a line for it.
    pub fn preset_key(&self, key: &str) -> Option<&PresetKey> {
        self.keys.get(key)
    }

    /// The values the help lists for `flag`; `None` when it gives no list.
    pub fn choices(&self, flag: &str) -> Option<&[String]> {
        self.choices.get(flag).map(Vec::as_slice)
    }

    /// Does the help say that `flag` takes a comma-separated list?
    pub fn takes_list(&self, flag: &str) -> bool {
        self.list_values.contains(flag)
    }

    pub(super) fn set_list_values(&mut self, flags: BTreeSet<String>) {
        self.list_values = flags;
    }

    /// Does the help offer the value `none` for `flag`?
    pub fn takes_none(&self, flag: &str) -> bool {
        self.takes_none.contains(flag)
    }

    pub(super) fn set_takes_none(&mut self, flags: BTreeSet<String>) {
        self.takes_none = flags;
    }

    pub(super) fn set_choices(&mut self, choices: BTreeMap<String, Vec<String>>) {
        self.choices = choices;
    }

    pub(super) fn set_keys(&mut self, keys: BTreeMap<String, PresetKey>) {
        self.keys = keys;
    }

    pub(super) fn insert(&mut self, name: &str, c: Capability) {
        self.entries.insert(name.to_string(), c);
    }

    pub(super) fn set_flags(&mut self, live: BTreeSet<String>, removed: BTreeSet<String>) {
        self.live = live;
        self.removed = removed;
    }

    pub(super) fn set_build(&mut self, build: Option<String>) {
        self.build = build;
    }

    pub(super) fn set_version_text(&mut self, text: &str) {
        let t = text.trim();
        self.version_text = (!t.is_empty()).then(|| t.to_string());
    }

    /// Add what the post-start API showed. Positive evidence fills a gap or replaces an
    /// absence; a capability that the help already shows as present keeps its record.
    pub fn merge_api(&mut self, api: &ApiCaps) {
        for (name, c) in api.iter() {
            let fills = c.present || !self.entries.contains_key(name);
            let set_by_hand = self
                .get(name)
                .is_some_and(|have| have.provenance == Provenance::Override);
            if fills && !set_by_hand && !self.has(name) {
                self.insert(name, c.clone());
            }
        }
    }

    /// Apply `capability_overrides`: every named capability takes the given value with
    /// provenance `override`. A name that is not a capability is an error and nothing changes.
    pub fn apply_overrides(&mut self, o: &BTreeMap<String, bool>) -> Result<(), UnknownCapability> {
        if let Some(bad) = o.keys().find(|k| !KNOWN_CAPABILITIES.contains(&k.as_str())) {
            return Err(UnknownCapability(bad.clone()));
        }
        for (name, &present) in o {
            let variant = self.entries.get(name).and_then(|c| c.variant.clone());
            self.insert(
                name,
                Capability {
                    present,
                    variant,
                    provenance: Provenance::Override,
                    evidence: Some(format!("capability_overrides.{name} = {present}")),
                },
            );
        }
        Ok(())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Capability)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn get(&self, name: &str) -> Option<&Capability> {
        self.entries.get(name)
    }

    /// True only when the capability is recorded and present.
    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some_and(|c| c.present)
    }

    /// The variant of a present capability.
    pub fn variant(&self, name: &str) -> Option<&str> {
        self.get(name)
            .filter(|c| c.present)
            .and_then(|c| c.variant.as_deref())
    }
}
