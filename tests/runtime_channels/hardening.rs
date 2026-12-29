//! Review round 1 of T4.14: the pinned identity of the running instance, record strictness,
//! and the failure paths of a validation.
use super::*;

fn is_guard(pid: u32) -> bool {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .is_ok_and(|c| String::from_utf8_lossy(&c).contains("runtime-guard"))
}

impl World {
    /// A second build of the main runtime, and the config moved to it by a reload.
    fn move_main_server(&self) -> PathBuf {
        let next = self.dir.0.join("main2/llama-server");
        std::fs::create_dir_all(next.parent().unwrap()).unwrap();
        std::fs::copy(self.main_bin(), &next).unwrap();
        append(&next, b"\nlazyllama-second-build\n");
        let old = format!("server = {}", q(&self.main_bin()));
        let text = self.config_text();
        assert!(text.contains(&old), "{text}");
        std::fs::write(
            self.d.config_path(),
            text.replace(&old, &format!("server = {}", q(&next))),
        )
        .unwrap();
        let o = self.cli(&["config", "reload", "--json"]);
        assert!(o.status.success(), "{}", self.d.log());
        next
    }

    async fn pending(&self) -> Vec<String> {
        serde_json::from_value(self.status().await["config"]["pending_restart"].clone()).unwrap()
    }

    fn listed(&self, id: &str) -> Value {
        let (code, v) = self.json(&["runtime", "list", "--json"]);
        assert_eq!(code, 0, "{v}");
        let rows = v["runtimes"].as_array().unwrap();
        rows.iter().find(|r| r["id"] == id).unwrap().clone()
    }

    /// The pid of the guard of `bin`'s tree.
    fn guard(&self, bin: &Path) -> u32 {
        live_with_marker(&format!("{} ", bin.display()))
            .iter()
            .find(|p| is_guard(p.pid))
            .unwrap()
            .pid
    }

    /// The runtime process of `bin`, not its guard.
    fn runtime_pid(&self, bin: &Path) -> u32 {
        self.tree(bin)
            .into_iter()
            .find(|&pid| !is_guard(pid))
            .unwrap()
    }
}

/// A signal to one process of this test's own daemon, by exact PID.
fn signal(pid: u32, sig: rustix::process::Signal) {
    let pid = rustix::process::Pid::from_raw(pid as i32).unwrap();
    rustix::process::kill_process(pid, sig).unwrap();
}

fn slow_chat(pieces: usize, delay_ms: u64) -> String {
    let items = vec!["\"x\""; pieces].join(", ");
    chat_fault(&format!(
        "kind = \"chunks\"\nitems = [{items}]\ndelay_ms = {delay_ms}"
    ))
}

/// Verifies: REQ-CFG-011/AC3, REQ-RT-006/AC2
///
/// The running instance keeps the build it was started with: a reload that moves `server`
/// leaves the process, is pending until a restart, and `runtime list` says that it differs.
#[tokio::test]
async fn a_moved_server_is_pending_and_listed_until_the_runtime_restarts() {
    let w = World::up(Opts::default()).await;
    let next = w.move_main_server();
    assert!(
        w.pending()
            .await
            .contains(&"runtimes.main.server".to_string())
    );
    let row = w.listed("main");
    assert_eq!(row["fingerprint"]["binary_sha256"], sha(&next), "{row}");
    assert_eq!(
        row["running_build"]["binary_sha256"],
        sha(&w.main_bin()),
        "{row}"
    );
    assert_eq!(
        row["running_build"]["differs_from_configured"], true,
        "{row}"
    );
    let text = String::from_utf8(w.cli(&["runtime", "list"]).stdout).unwrap();
    assert!(text.contains("RUNNING"), "{text}");

    let (code, v) = w.json(&["service", "restart", "--json"]);
    assert_eq!(code, 0, "{v}\n{}", w.d.log());
    w.healthy().await;
    assert!(!w.tree(&next).is_empty());
    assert!(w.pending().await.is_empty(), "{:?}", w.pending().await);
    assert_eq!(
        w.listed("main")["running_build"]["differs_from_configured"],
        false
    );
    assert!(
        w.d.log().contains("differs from the one that ran before"),
        "{}",
        w.d.log()
    );
}

/// Verifies: REQ-RT-010/AC1
#[tokio::test]
async fn use_of_the_active_runtime_restarts_it_when_its_executable_changed() {
    let w = World::up(Opts::default()).await;
    let (_, v) = w.json(&["runtime", "use", "main", "--json"]);
    assert_eq!(v["change"], "none", "{v}");
    let next = w.move_main_server();
    let (code, v) = w.json(&["runtime", "use", "main", "--json"]);
    assert_eq!(
        (code, &v["change"]),
        (0, &Value::from("restart_process")),
        "{v}"
    );
    w.healthy().await;
    assert!(!w.tree(&next).is_empty());
    assert!(w.tree(&w.main_bin()).is_empty());
}

/// Verifies: REQ-PROF-005/AC1
///
/// A model reload works on the live process: its own capabilities decide, not those of the
/// build that the config names now.
#[tokio::test]
async fn profile_apply_reloads_the_model_with_the_running_capabilities() {
    let w = World::up(Opts::default()).await;
    w.apply_p1();
    let help = w.dir.0.join("help-main.txt");
    let full = std::fs::read_to_string(&help).unwrap();
    let less: String = full
        .lines()
        .filter(|l| !l.contains("--ctx-size"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert_ne!(full, less);
    std::fs::write(&help, less).unwrap();
    w.move_main_server();
    let text = w
        .config_text()
        .replace("ctx_size = 4096", "ctx_size = 2048");
    std::fs::write(w.d.config_path(), text).unwrap();
    assert!(w.cli(&["config", "reload"]).status.success());
    let (code, v) = w.json(&["profile", "apply", "P1", "--json"]);
    assert_eq!(
        (code, &v["change"]),
        (0, &Value::from("reload_model")),
        "{v}\n{}",
        w.d.log()
    );
    assert_eq!(w.count("main", "argv", ""), 1, "the process was replaced");
}

/// Verifies: REQ-RT-012/AC1
///
/// The restore starts the executable that ran, not the one the config names now.
#[tokio::test]
async fn restore_starts_the_executable_that_ran() {
    let w = World::up(Opts::default()).await;
    w.apply_p1();
    let next = w.move_main_server();
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(
        (code, &v["restored"]),
        (0, &Value::from("restored")),
        "{v}\n{}",
        w.d.log()
    );
    assert_eq!(v["restore_warning"], Value::Null, "{v}");
    w.restored().await;
    assert!(
        w.tree(&next).is_empty(),
        "the unvalidated build was started"
    );
    assert!(
        w.pending()
            .await
            .contains(&"runtimes.main.server".to_string())
    );
}

/// Verifies: REQ-RT-012/AC2
///
/// The pinned file has other bytes by then: the restore still happens and says so.
#[tokio::test]
async fn restore_reports_an_executable_that_changed() {
    let gate = Gate::new();
    let slow = gate.scenario() + &slow_chat(2, 700);
    let w = World::up(Opts {
        cand_faults: &slow,
        ..Opts::default()
    })
    .await;
    w.apply_p1();
    let child = w.spawn_cli(&["runtime", "validate", "cand", "--json"]);
    w.wait_count("cand", "/v1/chat/completions", 1).await;
    append(&w.main_bin(), b"changed");
    gate.release();
    let v = parse(&child.wait_with_output().unwrap(), &w.d);
    assert_eq!(v["restored"], "restored", "{v}");
    let warning = v["restore_warning"].as_str().unwrap_or_default();
    assert!(warning.contains("no longer"), "{v}");
}

/// Verifies: REQ-CLI-003/AC1
///
/// A failed check and a failed restore together: the restore wins the exit code, and the
/// output shows both.
#[tokio::test]
async fn a_failed_restore_wins_over_a_failed_check() {
    let gate = Gate::new();
    let slow = gate.scenario() + &slow_chat(0, 700).replace("items = []", "items = [\"\"]");
    let w = World::up(Opts {
        cand_faults: &slow,
        ..Opts::default()
    })
    .await;
    w.apply_p1();
    let child = w.spawn_cli(&["runtime", "validate", "cand", "--json"]);
    w.wait_count("cand", "/v1/chat/completions", 1).await;
    std::fs::set_permissions(w.main_bin(), std::fs::Permissions::from_mode(0o644)).unwrap();
    gate.release();
    let o = child.wait_with_output().unwrap();
    let v = parse(&o, &w.d);
    assert_eq!(o.status.code(), Some(1), "{v}");
    assert_eq!(v["pass"], false, "{v}");
    assert!(v["restore_error"].is_string(), "{v}");
}

/// Verifies: REQ-RT-013/AC1
///
/// A file with a few of the fields is no record of a validation.
#[tokio::test]
async fn an_incomplete_record_is_not_a_pass() {
    let w = World::up(Opts::default()).await;
    w.validate_ok();
    let path = std::fs::read_dir(w.records_dir())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let good: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(good["schema"], 1);
    for strip in [
        "schema",
        "hardware",
        "model",
        "resolved",
        "at",
        "evidence_ids",
    ] {
        let mut r = good.clone();
        r.as_object_mut().unwrap().remove(strip);
        std::fs::write(&path, serde_json::to_vec(&r).unwrap()).unwrap();
        w.promote_refused("incomplete");
    }
    let mut r = good.clone();
    r["evidence_ids"] = serde_json::json!(["smoke:health", "smoke:chat_stream"]);
    std::fs::write(&path, serde_json::to_vec(&r).unwrap()).unwrap();
    let msg = w.promote_refused("incomplete");
    assert!(msg.contains("build_unchanged"), "{msg}");
}

/// Verifies: REQ-RT-006/AC1
///
/// `libmtmd` is a llama.cpp library too, and a library that cannot be read stops everything.
#[tokio::test]
async fn every_library_beside_the_server_is_part_of_the_build() {
    let w = World::up(Opts::default()).await;
    w.validate_ok();
    let cand = w.dir.0.join("cand");
    std::fs::write(cand.join("libmtmd.so"), "multimodal").unwrap();
    w.promote_refused("no validation record");
    std::fs::remove_file(cand.join("libmtmd.so")).unwrap();
    std::os::unix::fs::symlink("/nonexistent/lib", cand.join("libggml-gone.so")).unwrap();
    w.promote_refused("libggml-gone.so");
}

/// Verifies: REQ-RT-012/AC1
///
/// A runtime whose model list cannot be read is not stopped: its model would be lost.
#[tokio::test]
async fn an_unreadable_model_list_refuses_before_anything_stops() {
    let w = World::up(Opts::default()).await;
    w.apply_p1();
    let pid = w.runtime_pid(&w.main_bin());
    signal(pid, rustix::process::Signal::STOP);
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    signal(pid, rustix::process::Signal::CONT);
    assert_eq!(code, 5, "{v}\n{}", w.d.log());
    assert!(v["message"].as_str().unwrap().contains("model"), "{v}");
    assert_eq!(
        w.runtime_pid(&w.main_bin()),
        pid,
        "the main runtime was replaced"
    );
    assert_eq!(w.count("cand", "argv", ""), 0);
}

/// Verifies: REQ-RT-020/AC1
///
/// A scratch tree that does not stop blocks every other start until it is gone.
#[tokio::test]
async fn a_scratch_tree_that_does_not_stop_blocks_other_starts() {
    let gate = Gate::new();
    let slow = gate.scenario() + &slow_chat(3, 500);
    let w = World::up(Opts {
        cand_faults: &slow,
        extra: "[daemon.process]\nterm_grace_ms = 200\n",
        ..Opts::default()
    })
    .await;
    let child = w.spawn_cli(&["runtime", "validate", "cand", "--json"]);
    w.wait_count("cand", "/v1/chat/completions", 1).await;
    let guard = w.guard(&w.cand_bin());
    signal(guard, rustix::process::Signal::STOP);
    gate.release();
    let v = parse(&child.wait_with_output().unwrap(), &w.d);
    let said = v.to_string();
    assert!(said.contains(&format!("{guard}")), "{said}");
    let (code, v) = w.json(&["service", "start", "--json"]);
    assert_ne!(code, 0, "{v}");
    assert!(v.to_string().contains(&format!("{guard}")), "{v}");
    assert!(
        w.tree(&w.main_bin()).is_empty(),
        "a second tree was started"
    );
    signal(guard, rustix::process::Signal::CONT);
    w.gone(&w.cand_bin()).await;
    let (code, v) = w.json(&["service", "start", "--json"]);
    assert_eq!(code, 0, "{v}\n{}", w.d.log());
    w.healthy().await;
}

/// Verifies: REQ-RT-012/AC1
///
/// A stream that stays alive for ever has one deadline: first byte time plus idle time.
#[tokio::test]
async fn the_smoke_chat_has_a_total_deadline() {
    let slow = slow_chat(20, 400);
    let w = World::up(Opts {
        cand_faults: &slow,
        extra: "[daemon.timeouts]\nfirst_byte_ms = 1500\nidle_ms = 1000\n",
        ..Opts::default()
    })
    .await;
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(code, 6, "{v}\n{}", w.d.log());
    assert!(v["failure"].as_str().unwrap().contains("2500 ms"), "{v}");
}

/// Verifies: REQ-SEC-004/AC1
///
/// A secret-named value from `extra_args` is in no log line, record or output. It names a file:
/// a literal credential makes the config invalid (REQ-SEC-003/AC3).
#[tokio::test]
async fn a_secret_extra_arg_is_redacted_from_logs_and_records() {
    let token = "hf-extra-t0ken-77qq";
    let fault = format!(
        "log_on_chat = [\"loading with token {token}\"]\n{}\n[[models]]\nid = \"P2\"\n",
        chat_fault("kind = \"status\"\ncode = 500\nbody = \"boom\"")
    );
    let keys_and_tables = fault.as_str();
    let p2 = format!(
        "[profiles.P2]\nruntime = \"cand\"\nmodel = \"MODEL\"\nest_vram_gb = 1.0\n\
         est_ram_gb = 1.0\nextra_args = [\"--hf-token-file\", \"{token}\"]\n"
    );
    let dir = ShortDir::new("cs");
    let gguf = dir.0.join("p2.gguf");
    std::fs::write(&gguf, [b"GGUF".as_slice(), &[0u8; 28]].concat()).unwrap();
    let p2 = p2.replace("MODEL", &gguf.display().to_string());
    let w = World::up(Opts {
        cand_faults: keys_and_tables,
        cand_help: "       --hf-token-file FNAME           a file with a token\n",
        extra: &p2,
        ..Opts::default()
    })
    .await;
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(
        (code, &v["profile"]),
        (6, &Value::from("P2")),
        "{v}\n{}",
        w.d.log()
    );
    assert!(
        v["failure"]
            .as_str()
            .unwrap()
            .contains("loading with token"),
        "{v}"
    );
    for text in [v.to_string(), w.records()[0].to_string(), w.d.log()] {
        assert!(!text.contains(token), "{text}");
    }
}

/// Verifies: REQ-RT-012/AC1
///
/// A server that takes any key cannot be told from a foreign one: it does not pass.
#[tokio::test]
async fn a_server_that_ignores_keys_does_not_pass() {
    let w = World::up(Opts {
        cand_faults: "ignore_api_key = true\n",
        ..Opts::default()
    })
    .await;
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(code, 6, "{v}\n{}", w.d.log());
    assert!(
        v["failure"].as_str().unwrap().starts_with("smoke:identity"),
        "{v}"
    );
}

/// Verifies: REQ-RT-012/AC1
#[tokio::test]
async fn a_scratch_runtime_that_does_not_start_fails_and_is_restored() {
    let w = World::up(Opts {
        cand_faults: "[oom]\narg = \"--port\"\ngt = 0\n",
        ..Opts::default()
    })
    .await;
    w.apply_p1();
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(code, 6, "{v}\n{}", w.d.log());
    assert!(
        v["failure"].as_str().unwrap().starts_with("smoke:health"),
        "{v}"
    );
    w.restored().await;
}

/// Verifies: REQ-RT-010/AC1
#[tokio::test]
async fn force_cancels_the_active_stream_and_validates() {
    // never released: only the cancel can end the stream, however late the CLI starts
    let gate = Gate::new();
    let slow = gate.scenario() + &slow_chat(20, 500);
    let w = World::up(Opts {
        main_faults: &slow,
        ..Opts::default()
    })
    .await;
    let body = serde_json::json!({"model": "P1", "stream": true,
        "messages": [{"role": "user", "content": "hi"}]});
    let mut stream = reqwest::Client::new()
        .post(w.d.url("/v1/chat/completions"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert!(stream.chunk().await.unwrap().is_some());
    let (code, v) = w.json(&["runtime", "validate", "cand", "--force", "--json"]);
    assert_eq!(code, 0, "{v}\n{}", w.d.log());
    let mut rest = Vec::new();
    let broken = loop {
        match stream.chunk().await {
            Ok(Some(c)) => rest.extend_from_slice(&c),
            Ok(None) => break false,
            Err(_) => break true,
        }
    };
    assert!(broken, "{}", String::from_utf8_lossy(&rest));
}

/// Verifies: REQ-RT-020/AC1
///
/// A request that arrives during a validation waits and is then served by the main runtime.
#[tokio::test]
async fn a_request_during_validation_is_held_and_then_served() {
    let gate = Gate::new();
    let slow = gate.scenario() + &slow_chat(3, 600);
    let w = World::up(Opts {
        cand_faults: &slow,
        ..Opts::default()
    })
    .await;
    w.apply_p1();
    let child = w.spawn_cli(&["runtime", "validate", "cand", "--json"]);
    w.wait_count("cand", "/v1/chat/completions", 1).await;
    let body = serde_json::json!({"model": "P1",
        "messages": [{"role": "user", "content": "hi"}]});
    let url = w.d.url("/v1/chat/completions");
    let request =
        tokio::spawn(async move { reqwest::Client::new().post(url).json(&body).send().await });
    // the validation cannot end before the request is waiting in the daemon
    let token = std::fs::read_to_string(w.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let counts: Value = reqwest::Client::new()
            .get(w.d.url("/admin/requests"))
            .bearer_auth(token.trim())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if counts["queued"] == 1 {
            break;
        }
        assert!(
            Instant::now() < end,
            "never queued: {counts}\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!request.is_finished(), "served during the validation");
    assert!(w.records().is_empty(), "the validation ended early");
    gate.release();
    let r = request.await.unwrap().unwrap();
    assert_eq!(r.status(), 200, "{}", w.d.log());
    assert_eq!(
        w.records().len(),
        1,
        "it was served before the validation ended"
    );
    assert_eq!(w.count("main", "request", "/v1/chat/completions"), 1);
    assert!(child.wait_with_output().unwrap().status.success());
}

/// Verifies: REQ-SVC-002/AC1
#[tokio::test]
async fn a_daemon_shutdown_during_validation_leaves_no_process() {
    // longer than the daemon's 30 s drain, so the shutdown has to end the run itself
    let slow = slow_chat(100, 500);
    let w = World::up(Opts {
        cand_faults: &slow,
        ..Opts::default()
    })
    .await;
    let mut child = w.spawn_cli(&["runtime", "validate", "cand", "--json"]);
    w.wait_count("cand", "/v1/chat/completions", 1).await;
    signal(w.d.pid(), rustix::process::Signal::TERM);
    tokio::time::sleep(Duration::from_secs(25)).await;
    w.gone(&w.cand_bin()).await;
    w.gone(&w.main_bin()).await;
    assert!(!child.wait().unwrap().success());
    assert!(w.records().is_empty());
}

/// Verifies: REQ-RT-013/AC1
///
/// After a promotion both runtimes use the same files. A later rebuild in place, validated and
/// promoted again, changes nothing in the config, and `previous` cannot give the old build back.
#[tokio::test]
async fn promotion_says_when_files_are_shared_and_when_previous_is_no_way_back() {
    let w = World::up(Opts::default()).await;
    w.validate_ok();
    let promote = ["runtime", "promote", "cand", "--to", "main", "--json"];
    let (code, v) = w.json(&promote);
    assert_eq!(code, 0, "{v}");
    assert!(
        v["shared_note"].as_str().unwrap().contains("same files"),
        "{v}"
    );
    assert_eq!(v["previous_note"], Value::Null, "{v}");
    std::fs::write(w.dir.0.join("cand").join(COMMON_LIB), "rebuilt").unwrap();
    w.validate_ok();
    let (code, v) = w.json(&promote);
    assert_eq!((code, &v["changed"]), (0, &Value::Bool(false)), "{v}");
    assert!(
        v["previous_note"]
            .as_str()
            .unwrap()
            .contains("cannot give back"),
        "{v}"
    );
}

/// Verifies: REQ-RT-012/AC1
///
/// A promotion into the active runtime during a validation changes its overrides. The restore
/// starts the old binary with what it was started with, not with the new settings.
#[tokio::test]
async fn restore_keeps_the_capabilities_that_the_binary_ran_with() {
    let gate = Gate::new();
    let slow = gate.scenario() + &slow_chat(4, 700);
    let w = World::up(Opts {
        cand_faults: &slow,
        extra: "[runtimes.cand.capability_overrides]\nno_autoload = false\n",
        ..Opts::default()
    })
    .await;
    let argv = |n: usize| -> Vec<String> {
        let all: Vec<Value> = w
            .events("main")
            .into_iter()
            .filter(|e| e["kind"] == "argv")
            .collect();
        serde_json::from_value(all[n]["argv"].clone()).unwrap()
    };
    assert!(
        argv(0).contains(&"--no-models-autoload".to_string()),
        "{:?}",
        argv(0)
    );
    gate.release();
    w.validate_ok();
    gate.hold();
    w.healthy().await;
    let child = w.spawn_cli(&["runtime", "validate", "cand", "--json"]);
    w.wait_count("cand", "/v1/chat/completions", 2).await;
    let (code, v) = w.json(&["runtime", "promote", "cand", "--to", "main", "--json"]);
    assert_eq!(code, 0, "{v}");
    gate.release();
    let v = parse(&child.wait_with_output().unwrap(), &w.d);
    assert_eq!(v["restored"], "restored", "{v}\n{}", w.d.log());
    let last = w.count("main", "argv", "") - 1;
    assert_eq!(argv(last), argv(0), "the restore changed the command line");
    assert_eq!(
        w.listed("main")["running_build"]["binary_sha256"],
        sha(&w.main_bin())
    );
}

/// A checkout with `HEAD` detached at `sha`: all that the fingerprint reads.
fn checkout(root: &Path, sha: &str) {
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(root.join(".git/HEAD"), format!("{sha}\n")).unwrap();
}

/// The fake's `--version` says `fa1b2c3`.
const BUILT: &str = "fa1b2c3000000000000000000000000000000000";
const LATER: &str = "1111111111111111111111111111111111111111";

impl World {
    /// Give `runtime` a `root` and reload.
    fn set_root(&self, runtime: &str, root: &Path) {
        let table = format!("[runtimes.{runtime}]\n");
        let text = self.config_text();
        assert!(text.contains(&table), "{text}");
        let with = format!("{table}root = {}\n", q(root));
        std::fs::write(self.d.config_path(), text.replace(&table, &with)).unwrap();
        assert!(
            self.cli(&["config", "reload"]).status.success(),
            "{}",
            self.d.log()
        );
    }
}

/// Verifies: REQ-RT-006/AC2
///
/// The daemon does not keep a commit that it read before `HEAD` moved.
#[tokio::test]
async fn a_head_that_moves_is_read_again() {
    let w = World::up(Opts::default()).await;
    let root = w.dir.0.join("tree");
    checkout(&root, BUILT);
    w.set_root("cand", &root);
    assert_eq!(w.listed("cand")["fingerprint"]["commit"], BUILT);
    checkout(&root, LATER);
    let f = w.listed("cand")["fingerprint"].clone();
    assert_eq!(f["commit"], "fa1b2c3", "{f}");
    assert!(f["commit_source"].as_str().unwrap().contains(LATER), "{f}");
}

/// Verifies: REQ-RT-006/AC2, REQ-RT-013/AC2
///
/// A promoted runtime whose checkout moved on still shows the commit of its binary.
#[tokio::test]
async fn a_promoted_runtime_keeps_its_commit_when_the_shared_checkout_moves() {
    let w = World::up(Opts::default()).await;
    let root = w.dir.0.join("shared");
    checkout(&root, BUILT);
    w.set_root("cand", &root);
    w.validate_ok();
    let (code, v) = w.json(&["runtime", "promote", "cand", "--to", "main", "--json"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(w.listed("main")["fingerprint"]["commit"], BUILT);
    checkout(&root, LATER);
    let f = w.listed("main")["fingerprint"].clone();
    assert_eq!(f["commit"], "fa1b2c3", "{f}");
    assert_eq!(f["branch"], Value::Null, "{f}");
}
