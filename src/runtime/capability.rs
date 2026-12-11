//! Capability data model (REQ-RT-003/AC1): per capability whether it is present, which variant,
//! how that was decided and the evidence string. Types only: probing arrives with T4.7.
use std::collections::BTreeMap;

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
}

impl CapabilitySet {
    pub fn from_entries(entries: impl IntoIterator<Item = (String, Capability)>) -> Self {
        Self {
            entries: entries.into_iter().collect(),
        }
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
