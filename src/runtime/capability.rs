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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capability {
    pub present: bool,
    /// Build-specific form of the capability, for example a flag spelling or `default-on`.
    pub variant: Option<String>,
    pub provenance: Provenance,
    /// The string that decided the value, for example the matched help line.
    pub evidence: Option<String>,
}

/// The capabilities of one runtime build, by Appendix C name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapabilitySet {
    entries: BTreeMap<String, Capability>,
    /// Flag spellings that the help lists as live options.
    live: BTreeSet<String>,
    /// Flag spellings that the help lists only as removed arguments.
    removed: BTreeSet<String>,
    /// The build line of `--version`, for example `9105 (8cef8201a)`.
    build: Option<String>,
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

    /// Does the help list `flag` as an option that works?
    pub fn is_live(&self, flag: &str) -> bool {
        self.live.contains(flag)
    }

    /// Does the help list `flag` only as a removed argument? A removed argument is never
    /// supported, whatever the registry calls its primary spelling.
    pub fn is_removed(&self, flag: &str) -> bool {
        !self.live.contains(flag) && self.removed.contains(flag)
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

    /// Add what the post-start API showed. Positive evidence fills a gap or replaces an
    /// absence; a capability that the help already shows as present keeps its record.
    pub fn merge_api(&mut self, api: &ApiCaps) {
        for (name, c) in api.iter() {
            let fills = c.present || !self.entries.contains_key(name);
            if fills && !self.has(name) {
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
