//! `config.pending_restart` lists a profile exactly while the running process holds other
//! values for it than the running config (gate verification G4-fix-1, item 33).
use super::{Opts, World};
use serde_json::{Value, json};
use std::process::Command;

fn cli(w: &World, args: &[&str]) -> (bool, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_lazyllama"))
        .arg("--config")
        .arg(w.d.config_path())
        .args(args)
        .env("HOME", &w.d.home.0)
        .env("XDG_RUNTIME_DIR", w.d.runtime_dir())
        .env("XDG_STATE_HOME", w.dir.0.join("state"))
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    (o.status.success(), said)
}

fn ok(w: &World, args: &[&str]) -> String {
    let (ok, said) = cli(w, args);
    assert!(ok, "{args:?}: {said}\n{}", w.d.log());
    said
}

async fn pending(w: &World) -> Value {
    let v: Value = reqwest::get(w.d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    v["config"]["pending_restart"].clone()
}

fn edit(w: &World, from: &str, to: &str) {
    let text = w.config();
    assert!(text.contains(from), "{from:?} is not in {text}");
    std::fs::write(w.d.config_path(), text.replacen(from, to, 1)).unwrap();
}

/// Edit, `config reload`, and what status then lists.
async fn reload(w: &World, from: &str, to: &str) -> Value {
    edit(w, from, to);
    ok(w, &["config", "reload"]);
    pending(w).await
}

const A_OLD: &str = "ctx_size = 4096 # room";
const A_NEW: &str = "ctx_size = 8192 # room";
const B_OLD: &str = "ctx_size   =   2048   # b room";
const B_NEW: &str = "ctx_size   =   6144   # b room";

/// Verifies: REQ-CFG-011/AC3
#[tokio::test]
async fn an_applied_profile_key_leaves_the_list_and_an_old_value_is_listed_again() {
    let w = World::new(Opts::default()).await;
    ok(&w, &["profile", "apply", "A"]);
    assert_eq!(
        reload(&w, A_OLD, A_NEW).await,
        json!(["profiles.A.ctx_size"])
    );
    // set back before it was applied: the process holds exactly that
    assert_eq!(reload(&w, A_NEW, A_OLD).await, json!([]));
    assert_eq!(
        reload(&w, A_OLD, A_NEW).await,
        json!(["profiles.A.ctx_size"])
    );
    ok(&w, &["profile", "apply", "A"]);
    assert_eq!(pending(&w).await, json!([]), "{}", w.d.log());
    // the start value again: now it is the process that holds another one
    assert_eq!(
        reload(&w, A_NEW, A_OLD).await,
        json!(["profiles.A.ctx_size"])
    );
}

/// Verifies: REQ-CFG-011/AC3
#[tokio::test]
async fn a_tuner_apply_leaves_nothing_pending() {
    let w = World::new(Opts::default()).await;
    w.apply("A").await;
    let (code, v) = w.params("A", json!({ "ctx_size": 8192 })).await;
    assert_eq!(code, 200, "{v}\n{}", w.d.log());
    assert_eq!(pending(&w).await, json!([]), "{}", w.d.log());
}

/// Verifies: REQ-CFG-011/AC3
#[tokio::test]
async fn a_non_resident_profile_is_listed_until_the_router_reads_the_preset_again() {
    let w = World::new(Opts::default()).await;
    w.apply("A").await;
    assert_eq!(
        reload(&w, B_OLD, B_NEW).await,
        json!(["profiles.B.ctx_size"])
    );
    // the apply of another profile has the router read the whole preset
    assert_eq!(
        reload(&w, A_OLD, A_NEW).await,
        json!(["profiles.A.ctx_size", "profiles.B.ctx_size"])
    );
    w.apply("B").await;
    assert_eq!(pending(&w).await, json!([]), "{}", w.d.log());
}

/// Verifies: REQ-CFG-011/AC3
#[tokio::test]
async fn a_restart_and_a_stopped_runtime_leave_no_profile_pending() {
    let w = World::new(Opts::default()).await;
    w.apply("A").await;
    assert_eq!(
        reload(&w, B_OLD, B_NEW).await,
        json!(["profiles.B.ctx_size"])
    );
    ok(&w, &["service", "restart"]);
    w.wait_runtime().await;
    assert_eq!(pending(&w).await, json!([]), "{}", w.d.log());
    assert_eq!(
        reload(&w, A_OLD, A_NEW).await,
        json!(["profiles.A.ctx_size"])
    );
    ok(&w, &["service", "stop", "--yes"]);
    assert_eq!(pending(&w).await, json!([]), "{}", w.d.log());
}

/// Verifies: REQ-CFG-011/AC3
#[tokio::test]
async fn a_refused_reread_keeps_the_entry() {
    let w = World::new(Opts {
        scenario: "ignore_reload = true",
        ..Opts::default()
    })
    .await;
    w.apply("A").await;
    assert_eq!(
        reload(&w, A_OLD, A_NEW).await,
        json!(["profiles.A.ctx_size"])
    );
    let (applied, said) = cli(&w, &["profile", "apply", "A"]);
    assert!(!applied, "{said}");
    assert_eq!(
        pending(&w).await,
        json!(["profiles.A.ctx_size"]),
        "{}",
        w.d.log()
    );
}

/// Verifies: REQ-CFG-011/AC3
///
/// A profile of another env group is not served by the process. One that it holds and that
/// moves away stays listed: the router still answers for it with the old values.
#[tokio::test]
async fn env_groups_added_and_moved_profiles() {
    let w = World::new(Opts::default()).await;
    w.apply("A").await;
    let model = w.dir.0.join("m/f.gguf");
    let added = format!(
        "[profiles.F]\nruntime = \"main\"\nmodel = {:?}\n",
        model.display().to_string()
    );
    let other = format!("{added}process_env = {{ X = \"1\" }}\n");
    let text = w.config();
    assert_eq!(
        reload(&w, &text, &format!("{text}{other}")).await,
        json!([]),
        "another env group: its start uses the config"
    );
    assert_eq!(
        reload(&w, &other, &added).await,
        json!(["profiles.F"]),
        "the running group does not have it yet"
    );
    assert_eq!(
        reload(
            &w,
            B_OLD,
            &format!("{B_OLD}\nprocess_env = {{ X = \"1\" }}")
        )
        .await,
        json!(["profiles.B.process_env.X", "profiles.F"])
    );
}

/// Verifies: REQ-CFG-011/AC3
#[tokio::test]
async fn without_a_router_only_the_served_profile_is_listed() {
    let w = World::new(Opts {
        single: true,
        ..Opts::default()
    })
    .await;
    w.apply("A").await;
    w.wait_runtime().await;
    assert_eq!(reload(&w, B_OLD, B_NEW).await, json!([]));
    assert_eq!(
        reload(&w, A_OLD, A_NEW).await,
        json!(["profiles.A.ctx_size"])
    );
    ok(&w, &["profile", "apply", "A"]);
    w.wait_runtime().await;
    assert_eq!(pending(&w).await, json!([]), "{}", w.d.log());
}
