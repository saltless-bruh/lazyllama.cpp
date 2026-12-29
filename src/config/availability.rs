//! Environment state of a validated config: is each runtime binary and model file usable?
//! Never fails startup (REQ-CFG-006/AC2); the result feeds status, CLI, and TUI.

use super::schema_v2::ConfigV2;
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub const RUNTIME_NOT_FOUND: &str = "RUNTIME_NOT_FOUND";
pub const MODEL_NOT_FOUND: &str = "MODEL_NOT_FOUND";
const GGUF_MAGIC: &[u8; 4] = b"GGUF";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Unavailable {
    pub code: &'static str,
    pub reason: String,
}

pub type Check = Result<(), Unavailable>;

#[derive(Debug, Clone, PartialEq)]
pub struct Availability {
    pub runtimes: BTreeMap<String, Check>,
    pub profiles: BTreeMap<String, Check>,
    pub helpers: BTreeMap<String, Check>,
}

fn runtime_check(server: &Path) -> Check {
    let fail = |why: String| {
        Err(Unavailable {
            code: RUNTIME_NOT_FOUND,
            reason: why,
        })
    };
    match std::fs::metadata(server) {
        Err(e) => fail(format!("{}: {e}", server.display())),
        Ok(m) if !m.is_file() => fail(format!("{} is not a regular file", server.display())),
        Ok(m) if m.permissions().mode() & 0o111 == 0 => {
            fail(format!("{} is not executable", server.display()))
        }
        Ok(_) => Ok(()),
    }
}

/// The file exists, is readable, and starts with the `GGUF` magic (REQ-PROF-010/AC1).
fn model_check(model: &Path) -> Check {
    let fail = |why: String| {
        Err(Unavailable {
            code: MODEL_NOT_FOUND,
            reason: why,
        })
    };
    let mut magic = [0u8; 4];
    match std::fs::File::open(model).and_then(|mut f| f.read_exact(&mut magic)) {
        Err(e) => fail(format!("{}: {e}", model.display())),
        Ok(()) if &magic != GGUF_MAGIC => fail(format!(
            "{} does not start with the GGUF magic bytes",
            model.display()
        )),
        Ok(()) => Ok(()),
    }
}

/// Is a profile usable: its runtime binary (when known) and its model file? The one check for
/// the config path (`availability`) and the control API (`/v1/models`, `/v1/status`), so both
/// give the same answer. The runtime is checked first: without it the model does not matter.
pub fn profile_check(model: &Path, server: Option<&Path>) -> Check {
    if let Some(server) = server {
        runtime_check(server)?;
    }
    model_check(model)
}

pub fn availability(cfg: &ConfigV2) -> Availability {
    Availability {
        runtimes: cfg
            .runtimes
            .iter()
            .map(|(k, r)| (k.clone(), runtime_check(&r.server)))
            .collect(),
        profiles: cfg
            .profiles
            .iter()
            .map(|(k, p)| (k.clone(), model_check(&p.model)))
            .collect(),
        helpers: cfg
            .helpers
            .iter()
            .map(|(k, h)| (k.clone(), model_check(&h.model)))
            .collect(),
    }
}
