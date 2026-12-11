//! What a backend needs to start one runtime process.
use super::env::EffectiveEnv;
use std::ffi::OsString;
use std::sync::Arc;

/// Called for each output line of the runtime: the log tag and the line.
pub type LineSink = Arc<dyn Fn(&str, &str) + Send + Sync>;

pub struct LaunchSpec {
    /// The runtime's arguments, without the executable.
    pub argv: Vec<OsString>,
    /// The runtime's whole environment (REQ-RT-021).
    pub env: EffectiveEnv,
    pub port: u16,
    pub log_tag: String,
    pub on_line: LineSink,
}

/// The managed command line: the operator's `launch_router.sh`, plus a per-start API key.
/// The key is passed as a file (`--api-key-file`, 0600): a command line is readable by every
/// local user through `/proc`, which would hand out the way around LazyLlama (REQ-SEC-009).
///
/// `--models-max 1` keeps one model resident. `no_autoload` adds `--no-models-autoload`, so a
/// request never loads a model: every load goes through the daemon (REQ-RT-022/AC1). The caller
/// sets it only for a runtime whose `--help` lists the flag.
pub fn router_args(
    router_ini: Option<&str>,
    port: u16,
    key_file: &str,
    no_autoload: bool,
) -> Vec<String> {
    let mut a = Vec::new();
    if let Some(ini) = router_ini {
        a.extend(["--models-preset".to_string(), ini.to_string()]);
    }
    a.extend(["--models-max".to_string(), "1".to_string()]);
    if no_autoload {
        a.push("--no-models-autoload".to_string());
    }
    a.extend(
        [
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--api-key-file",
            key_file,
        ]
        .map(String::from),
    );
    a
}

/// A runtime without a router serves one model: `--model <file> --alias <profile id>` (so the
/// model id in a request is the profile id, REQ-RT-009/AC2), the profile's own arguments, then
/// the loopback listener and the key file.
pub fn single_model_args(
    model: &str,
    profile_id: &str,
    profile_args: &[String],
    port: u16,
    key_file: &str,
) -> Vec<String> {
    let mut a: Vec<String> = ["--model", model, "--alias", profile_id]
        .map(String::from)
        .into();
    a.extend(profile_args.iter().cloned());
    a.extend(
        [
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--api-key-file",
            key_file,
        ]
        .map(String::from),
    );
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies: REQ-SEC-009/AC1
    #[test]
    fn managed_args_mirror_the_router_launcher_on_loopback() {
        let a = router_args(Some("/p/router.ini"), 8080, "/run/k", false);
        assert_eq!(
            a,
            [
                "--models-preset",
                "/p/router.ini",
                "--models-max",
                "1",
                "--host",
                "127.0.0.1",
                "--port",
                "8080",
                "--api-key-file",
                "/run/k"
            ]
        );
    }
}
