//! `fake-llama-server` binary: behaves like llama-server for process-level tests.
use std::io::Write;
use std::path::Path;

use fake_llama_server::{CrashMode, Recorder, Scenario, record, serve_on};
use serde_json::{Map, Value, json};

const DEFAULT_HELP: &str = include_str!("../fixtures/help-default.txt");
const DEFAULT_VERSION: &str = include_str!("../fixtures/version-default.txt");
/// Only these environment variables are recorded, so secrets never reach the JSONL.
const ENV_PREFIXES: &[&str] = &[
    "LLAMA_", "GGML_", "CUDA_", "HIP_", "ROCR_", "GPU_", "ONEAPI_", "ZE_", "FAKE_",
];
/// Set on the forked worker copy so it does not fork again (`Scenario::fork_worker`).
const WORKER_MARKER: &str = "FAKE_WORKER_CHILD";

/// How long an orphaned fake lives before it exits by itself (see `orphan_watchdog`).
const ORPHAN_EXIT_MS_DEFAULT: u64 = 30_000;

/// An interrupted test run (the test process killed, so no `Drop` ran) can leave the fake
/// orphaned. When its parent changes, it exits after `FAKE_ORPHAN_EXIT_MS` (default 30 s). The
/// delay is far longer than any test's "no orphan within 2 s" budget, so it never hides a real
/// orphan defect in LazyLlama; it only keeps aborted runs from leaving fakes behind for hours.
fn orphan_watchdog() {
    let parent = std::os::unix::process::parent_id();
    let after = std::env::var("FAKE_ORPHAN_EXIT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(ORPHAN_EXIT_MS_DEFAULT);
    std::thread::spawn(move || {
        while std::os::unix::process::parent_id() == parent {
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        std::thread::sleep(std::time::Duration::from_millis(after));
        std::process::exit(0);
    });
}

#[tokio::main]
async fn main() {
    orphan_watchdog();
    let args: Vec<String> = std::env::args().collect();
    if std::env::var_os(WORKER_MARKER).is_some() {
        // The forked worker: hold no port, do nothing, stay alive until a signal ends it.
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
    }
    if args.get(1).map(String::as_str) == Some("record") {
        std::process::exit(record::cli(&args[2..]).await);
    }
    if args.iter().skip(1).any(|a| a == "--help" || a == "-h") {
        return print_fixture("FAKE_HELP_FIXTURE", "help.txt", DEFAULT_HELP);
    }
    if args.iter().skip(1).any(|a| a == "--version") {
        return print_fixture("FAKE_VERSION_FIXTURE", "version.txt", DEFAULT_VERSION);
    }
    let mut scenario = match env_or_sidecar("FAKE_SCENARIO", "scenario.toml") {
        Some(p) => Scenario::from_file(Path::new(&p))
            .unwrap_or_else(|e| fail(2, &format!("bad scenario: {e}"))),
        None => Scenario::default(),
    };
    if args.iter().skip(1).any(|a| a == "--no-models-autoload") {
        scenario.no_autoload = true;
    }
    scenario.help = Some(
        match env_or_sidecar("FAKE_HELP_FIXTURE", "help.txt").map(std::fs::read_to_string) {
            Some(Ok(text)) => text,
            Some(Err(e)) => fail(2, &format!("FAKE_HELP_FIXTURE: {e}")),
            None => DEFAULT_HELP.to_string(),
        },
    );
    if let Some(file) = arg_value(&args, "--models-preset") {
        scenario.models_preset = Some(file.into());
    }
    if let Some(key) = arg_value(&args, "--api-key") {
        scenario.api_key = Some(key);
    }
    if let Some(file) = arg_value(&args, "--api-key-file") {
        match std::fs::read_to_string(&file) {
            Ok(k) => scenario.api_key = Some(k.trim().to_string()),
            Err(e) => fail(2, &format!("cannot read --api-key-file {file}: {e}")),
        }
    }
    if scenario.ignore_sigterm {
        ignore_sigterm();
    }
    let recorder = match env_or_sidecar("FAKE_RECORD", "record.jsonl") {
        Some(p) => Recorder::to_file(Path::new(&p))
            .unwrap_or_else(|e| fail(2, &format!("cannot open record file: {e}"))),
        None => Recorder::default(),
    };
    recorder.record("argv", json!({ "argv": args, "pid": std::process::id() }));
    let env: Map<String, Value> = std::env::vars()
        .filter(|(k, _)| ENV_PREFIXES.iter().any(|p| k.starts_with(p)))
        .map(|(k, v)| (k, json!(v)))
        .collect();
    recorder.record("env", json!({ "env": env, "pid": std::process::id() }));

    if let Some(rule) = &scenario.oom
        && let Some(v) = arg_value(&args, &rule.arg).and_then(|v| v.parse::<u64>().ok())
        && v > rule.gt
    {
        recorder.record("oom", json!({ "arg": rule.arg, "value": v }));
        eprintln!(
            "ggml_backend_cuda_buffer_type_alloc_buffer: allocating {v} MiB on device 0: cudaMalloc failed: out of memory"
        );
        eprintln!(
            "llama_init_from_model: failed to initialize the context: failed to allocate buffer"
        );
        std::process::exit(1);
    }

    if scenario.no_listen {
        std::future::pending::<()>().await;
    }

    // A real router takes a while to bind; tests that race its start set this.
    if let Some(ms) = start_delay_ms() {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
    let host = arg_value(&args, "--host").unwrap_or_else(|| "127.0.0.1".into());
    let port = arg_value(&args, "--port").unwrap_or_else(|| "8080".into());
    let listener = tokio::net::TcpListener::bind(format!("{host}:{port}"))
        .await
        .unwrap_or_else(|e| fail(1, &format!("bind {host}:{port}: {e}")));
    println!(
        "FAKE_LISTENING {}",
        listener.local_addr().expect("local addr")
    );
    let _ = std::io::stdout().flush();
    if scenario.fork_worker {
        // Same argv, so the worker's command line identifies the same runtime instance.
        let me = std::env::current_exe()
            .unwrap_or_else(|e| fail(1, &format!("cannot find own executable: {e}")));
        let worker = std::process::Command::new(me)
            .args(&args[1..])
            .env(WORKER_MARKER, "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap_or_else(|e| fail(1, &format!("cannot fork worker: {e}")));
        println!("FAKE_WORKER {}", worker.id());
        let _ = std::io::stdout().flush();
    }
    if let Err(e) = serve_on(listener, scenario, recorder, CrashMode::ExitProcess).await {
        fail(1, &e.to_string());
    }
}

/// Catch SIGTERM and do nothing with it: a runtime that does not end when asked.
fn ignore_sigterm() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())
        .unwrap_or_else(|e| fail(1, &format!("cannot catch SIGTERM: {e}")));
    tokio::spawn(async move {
        while term.recv().await.is_some() {
            // a test waits for this line: the stop is then under way
            println!("FAKE_SIGTERM_IGNORED");
            let _ = std::io::stdout().flush();
        }
    });
}

/// Value of `--name V` or `--name=V`.
fn arg_value(args: &[String], name: &str) -> Option<String> {
    let eq = format!("{name}=");
    args.iter().enumerate().find_map(|(i, a)| {
        if a == name {
            args.get(i + 1).cloned()
        } else {
            a.strip_prefix(&eq).map(str::to_string)
        }
    })
}

/// The value of `var`, or else the sidecar file `<this executable>.<suffix>` when it exists.
/// A runtime that starts with a hermetic environment (REQ-RT-021) loses `FAKE_*`; a test that
/// cannot put them in the runtime's `env` table drops the files next to the copied binary.
/// Without the variable and without the file, nothing changes.
/// A variable, else the sidecar file (see `sidecar`).
fn env_or_sidecar(var: &str, suffix: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(var).or_else(|| sidecar(suffix))
}

/// `<exe>.<suffix>` next to the binary, else `<suffix>` in the working directory. A runtime
/// with a hermetic environment loses `FAKE_*`; a test then leaves the file beside the binary or
/// in the directory it starts the daemon from.
fn sidecar(suffix: &str) -> Option<std::ffi::OsString> {
    let exe = std::env::current_exe().ok()?;
    let mut name = exe.file_name()?.to_os_string();
    name.push(".");
    name.push(suffix);
    let side = exe.with_file_name(name);
    if side.exists() {
        return Some(side.into_os_string());
    }
    let cwd = std::env::current_dir().ok()?.join(suffix);
    cwd.exists().then(|| cwd.into_os_string())
}

/// `FAKE_START_DELAY_MS`, or the milliseconds in the `start_delay_ms` sidecar file.
fn start_delay_ms() -> Option<u64> {
    match std::env::var("FAKE_START_DELAY_MS") {
        Ok(v) => v.parse().ok(),
        Err(_) => std::fs::read_to_string(sidecar("start_delay_ms")?)
            .ok()?
            .trim()
            .parse()
            .ok(),
    }
}

fn print_fixture(var: &str, suffix: &str, default: &str) {
    match env_or_sidecar(var, suffix).map(std::fs::read_to_string) {
        Some(Ok(text)) => print!("{text}"),
        Some(Err(e)) => fail(2, &format!("{var}: {e}")),
        None => print!("{default}"),
    }
}

fn fail(code: i32, msg: &str) -> ! {
    eprintln!("fake-llama-server: {msg}");
    std::process::exit(code)
}

#[cfg(test)]
mod tests {
    use super::arg_value;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// Verifies: REQ-TST-011/AC1
    #[test]
    fn arg_value_reads_space_and_equals_forms_only_for_the_exact_flag() {
        assert_eq!(
            arg_value(&a(&["x", "--port", "9"]), "--port").as_deref(),
            Some("9")
        );
        assert_eq!(
            arg_value(&a(&["x", "--port=9"]), "--port").as_deref(),
            Some("9")
        );
        assert_eq!(arg_value(&a(&["x", "--port"]), "--port"), None);
        assert_eq!(arg_value(&a(&["x", "--portal", "9"]), "--port"), None);
    }
}
