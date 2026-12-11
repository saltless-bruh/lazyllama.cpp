//! G4: runtimes are data. Capabilities come only from probing a build, an unsupported profile
//! is refused before anything starts, one CLI command switches builds, and promotion needs
//! evidence (REQ-RT-003, -004, -005, -006, -008, -010, -013).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::g4_site::{Opts, World, capability_map, runtime_entry, sha256_of};
use crate::harness::{POLL, is_alive, procs_with_cmdline};

/// Capabilities the two help fixtures decide (Appendix C names, plus the helper roles):
/// `(name, present on fake-a, present on fake-b)`. Names whose flag is in neither help text
/// are `false` on both; the record may leave those out, but must not say `true`.
const HELP_CAPS: [(&str, bool, bool); 16] = [
    ("native_router", true, true),
    ("no_autoload", true, true),
    ("cpu_moe", true, false),
    ("override_tensor", true, false),
    ("jinja", true, true),
    ("alias", true, true),
    ("embedding", true, true),
    ("rerank", true, true),
    ("metrics", false, false),
    ("draft_model", false, false),
    ("api_key", false, false),
    ("moe_cache", false, false),
    ("moe_cache_profile", false, false),
    ("mtp", false, false),
    ("async_cpu_split", false, false),
    ("turboquant_kv", false, false),
];

/// Names that differ between the two fixtures: the record must state them explicitly.
const DIFFERING: [&str; 2] = ["cpu_moe", "override_tensor"];

async fn runtime_list(w: &World) -> serde_json::Value {
    let out = w.site.cli(&["runtime", "list", "--json"]).await;
    assert_eq!(out.code(), Some(0), "`runtime list --json`: {}", out.text());
    let v = out.json();
    assert!(v["runtimes"].is_array(), "no `runtimes` array: {v}");
    v
}

/// Check one runtime's capability record against `expected` (`true` index 1 = fake-a, 2 = fake-b).
fn assert_capabilities(list: &serde_json::Value, id: &str, expect_a: bool) {
    let caps = capability_map(list, id);
    let rt = runtime_entry(list, id);
    let mut problems = Vec::new();
    for (name, on_a, on_b) in HELP_CAPS {
        let want = if expect_a { on_a } else { on_b };
        match caps.get(name) {
            Some(&got) if got == want => {}
            Some(&got) => problems.push(format!("{name}: present={got}, expected {want}")),
            None if want || DIFFERING.contains(&name) => {
                problems.push(format!("{name}: missing from the capability record"));
            }
            None => {}
        }
        if let Some(c) = rt["capabilities"].get(name) {
            if c["provenance"] != "probe:help" {
                problems.push(format!(
                    "{name}: provenance {} is not probe:help",
                    c["provenance"]
                ));
            }
            if c["evidence"].as_str().is_none_or(str::is_empty) {
                problems.push(format!("{name}: evidence is empty"));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "runtime {id}:\n  {}",
        problems.join("\n  ")
    );
}

/// Verifies: REQ-RT-003/AC1, REQ-RT-004/AC1, REQ-RT-005/AC2
///
/// `runtime list --json` shows, for runtimes `a` (help with `--n-cpu-moe` and
/// `--override-tensor`) and `b` (help without them), exactly the capabilities each help text
/// supports, with provenance `probe:help`, and the two sets differ in exactly those two names.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g4_capabilities_are_exactly_what_each_help_text_supports() {
    let w = World::new("g4caps", "a", "b", Opts::default());
    let _daemon = w.launch().await;
    let list = runtime_list(&w).await;
    assert_capabilities(&list, "a", true);
    assert_capabilities(&list, "b", false);
    let (a, b) = (capability_map(&list, "a"), capability_map(&list, "b"));
    let differ: Vec<&String> = a
        .iter()
        .filter(|(k, v)| b.get(*k) != Some(v))
        .map(|(k, _)| k)
        .collect();
    assert_eq!(
        differ,
        ["cpu_moe", "override_tensor"],
        "the capability sets must differ exactly as the help texts do"
    );
}

/// Verifies: REQ-RT-003/AC2
///
/// Nothing is inferred from the runtime id or path. The ids are swapped for names that suggest
/// the opposite (`codacus-stable` runs the help WITHOUT the MoE flags, `upstream` runs the help
/// with them) and the capability sets still follow the help text, equal to the sets recorded
/// for the same help text under the ids `b` and `a`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g4_capabilities_do_not_depend_on_the_runtime_id_or_path() {
    let base = World::new("g4idbase", "a", "b", Opts::default());
    let base_daemon = base.launch().await;
    let base_list = runtime_list(&base).await;
    drop(base_daemon);

    let w = World::new(
        "g4idswap",
        "codacus-stable",
        "upstream",
        Opts {
            swap_help: true,
            ..Opts::default()
        },
    );
    let _daemon = w.launch().await;
    let list = runtime_list(&w).await;
    assert_eq!(
        capability_map(&list, "codacus-stable"),
        capability_map(&base_list, "b"),
        "`codacus-stable` (help without the MoE flags) must report exactly what `b` reports"
    );
    assert_eq!(
        capability_map(&list, "upstream"),
        capability_map(&base_list, "a"),
        "`upstream` (help with the MoE flags) must report exactly what `a` reports"
    );
    assert!(!capability_map(&list, "codacus-stable")["cpu_moe"]);
    assert!(capability_map(&list, "upstream")["cpu_moe"]);
}

/// Verifies: REQ-RT-008/AC2
///
/// Profile `B_MOE` sets `n_cpu_moe`, which runtime `b` cannot run. `profile apply B_MOE`
/// exits 5 with `RUNTIME_CAPABILITY_MISSING` naming `n_cpu_moe`; runtime `b` never starts
/// (its record gains no `argv` line and no process runs its binary); the main runtime on `a`
/// keeps its PID.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g4_unsupported_param_is_refused_and_nothing_is_started() {
    let w = World::new(
        "g4nospawn",
        "a",
        "b",
        Opts {
            moe_profile: true,
            ..Opts::default()
        },
    );
    let daemon = w.launch().await;
    let main_before = w.a.main_starts();
    let b_starts_before = w.b.starts().len();
    assert_eq!(
        b_starts_before, 0,
        "runtime b started before it was asked to"
    );
    let a_pid = main_before.last().expect("runtime a started").0;

    let out = w.site.cli(&["profile", "apply", "B_MOE", "--json"]).await;
    assert_eq!(out.code(), Some(5), "profile apply B_MOE: {}", out.text());
    let err = out.json();
    assert_eq!(
        err["error"], "RUNTIME_CAPABILITY_MISSING",
        "wrong error code: {err}"
    );
    assert!(
        err["message"].as_str().unwrap_or("").contains("n_cpu_moe"),
        "the message must name the unsupported param n_cpu_moe: {err}"
    );

    // Give a wrongly started runtime time to show up before asserting that nothing did.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        w.b.starts().len(),
        b_starts_before,
        "runtime b's record gained an argv line: the runtime was started"
    );
    let b_marker = w.b.server.display().to_string();
    assert!(
        procs_with_cmdline(&b_marker).is_empty(),
        "a process runs runtime b's binary"
    );
    assert_eq!(
        w.a.main_starts().len(),
        main_before.len(),
        "the main runtime was restarted"
    );
    assert!(is_alive(a_pid), "the main runtime PID {a_pid} is gone");
    assert!(
        daemon.status().await.is_object(),
        "the daemon stopped answering"
    );
}

/// `git status --porcelain` plus HEAD of the repository the tests run from.
fn repo_state() -> String {
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("run git");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    format!(
        "{}\n{}",
        run(&["rev-parse", "HEAD"]),
        run(&["status", "--porcelain"])
    )
}

async fn wait_request(rt: &crate::g4_site::RtDir, model: &str, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let seen = rt
            .requests("/v1/chat/completions")
            .iter()
            .any(|r| r["body"].as_str().unwrap_or("").contains(model));
        if seen {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: no chat request for {model} in its record"
        );
        tokio::time::sleep(POLL).await;
    }
}

fn active_ids(list: &serde_json::Value) -> Vec<String> {
    list["runtimes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|r| r["active"] == true)
                .map(|r| r["id"].as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Verifies: REQ-RT-010/AC1
///
/// `runtime use b` then a chat request: runtime b's record holds the request and `b` is the
/// active runtime. `runtime use a` then a chat request: runtime a's record holds it. The
/// config file and the repository are byte-identical before and after (no source or config
/// edit).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g4_switch_a_to_b_to_a_by_cli_without_editing_anything() {
    let w = World::new("g4switch", "a", "b", Opts::default());
    let daemon = w.launch().await;
    let config_before = w.site.config_bytes();
    let repo_before = repo_state();
    assert_eq!(
        active_ids(&runtime_list(&w).await),
        ["a"],
        "a is the default runtime"
    );

    let out = w.site.cli(&["runtime", "use", "b"]).await;
    assert_eq!(out.code(), Some(0), "runtime use b: {}", out.text());
    assert_eq!(
        active_ids(&runtime_list(&w).await),
        ["b"],
        "b is active after `use b`"
    );
    let (code, body) = daemon.chat("B_STD", false).await;
    assert_eq!(
        code,
        200,
        "chat via b: {}\n{}",
        String::from_utf8_lossy(&body),
        daemon.logs()
    );
    wait_request(&w.b, "B_STD", "runtime b").await;
    assert!(
        !w.b.main_starts().is_empty(),
        "runtime b has no start record"
    );

    let a_chats_before = w.a.requests("/v1/chat/completions").len();
    let out = w.site.cli(&["runtime", "use", "a"]).await;
    assert_eq!(out.code(), Some(0), "runtime use a: {}", out.text());
    assert_eq!(
        active_ids(&runtime_list(&w).await),
        ["a"],
        "a is active after `use a`"
    );
    let (code, body) = daemon.chat("A_STD", false).await;
    assert_eq!(
        code,
        200,
        "chat via a: {}\n{}",
        String::from_utf8_lossy(&body),
        daemon.logs()
    );
    wait_request(&w.a, "A_STD", "runtime a").await;
    assert!(
        w.a.requests("/v1/chat/completions").len() > a_chats_before,
        "runtime a recorded no new chat request"
    );

    assert_eq!(
        w.site.config_bytes(),
        config_before,
        "the config file changed"
    );
    assert_eq!(repo_state(), repo_before, "the repository changed");
}

/// Verifies: REQ-RT-006/AC1
///
/// `runtime list --json` shows each runtime's `binary_sha256`, equal to the SHA-256 of its
/// `server` file (an optional `sha256:` prefix is accepted). The two copies differ.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g4_runtime_list_shows_the_sha256_of_each_server_binary() {
    let w = World::new("g4sha", "a", "b", Opts::default());
    let _daemon = w.launch().await;
    let list = runtime_list(&w).await;
    let (want_a, want_b) = (sha256_of(&w.a.server), sha256_of(&w.b.server));
    assert_ne!(
        want_a, want_b,
        "the harness failed to make two different binaries"
    );
    for (id, want) in [("a", want_a), ("b", want_b)] {
        let shown = runtime_entry(&list, id)["fingerprint"]["binary_sha256"]
            .as_str()
            .unwrap_or_else(|| panic!("runtime {id} shows no fingerprint.binary_sha256: {list}"));
        let shown = shown.strip_prefix("sha256:").unwrap_or(shown);
        assert_eq!(
            shown, want,
            "runtime {id}: binary_sha256 is not the SHA-256 of its file"
        );
    }
}

/// Verifies: REQ-RT-013/AC1
///
/// With no validation record, `runtime promote b --to a` exits 5 with `VALIDATION_REQUIRED`
/// and leaves the config file unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g4_promotion_is_refused_without_a_validation_record() {
    let w = World::new("g4promote", "a", "b", Opts::default());
    let _daemon = w.launch().await;
    let config_before = w.site.config_bytes();
    let list_before = runtime_list(&w).await;

    let out = w
        .site
        .cli(&["runtime", "promote", "b", "--to", "a", "--json"])
        .await;
    assert_eq!(out.code(), Some(5), "runtime promote: {}", out.text());
    let err = out.json();
    assert_eq!(
        err["error"], "VALIDATION_REQUIRED",
        "wrong error code: {err}"
    );
    assert_eq!(
        w.site.config_bytes(),
        config_before,
        "the config file changed"
    );
    let after = runtime_list(&w).await;
    let sha = |l: &serde_json::Value| -> BTreeMap<String, String> {
        ["a", "b"]
            .iter()
            .map(|id| {
                let s = runtime_entry(l, id)["fingerprint"]["binary_sha256"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                (id.to_string(), s)
            })
            .collect()
    };
    assert_eq!(sha(&after), sha(&list_before), "a runtime's binary changed");
}
