//! G4 compositional scenario (REQ-TST-014/AC1): migration, a daemon, streaming through two
//! runtimes, a CLI switch and a CPU-only helper, in one flow.

use crate::g4_migrate::v1_install;
use crate::g4_site::{EMBED_BODY, PIECES, RtDir, qp};
use crate::harness::{assert_complete_stream, is_alive};

/// Verifies: REQ-TST-014/AC1, REQ-CFG-010/AC1, REQ-RT-010/AC1, REQ-RT-023/AC4, REQ-PRX-021/AC1
///
/// 1. migrate a v1 config (`config migrate --router-ini`); the operator then adds a second
///    runtime `b`, a profile `B_RT` on it, and an embedding helper on the migrated runtime;
/// 2. start the daemon; stream `A_STD` through the migrated runtime: every piece, then `[DONE]`;
/// 3. `runtime use b`; stream `B_RT`: every piece, then `[DONE]`, recorded by runtime b;
/// 4. `POST /v1/embeddings` is answered byte for byte by the helper, whose PID is the one it
///    had before the switch, and is still alive.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g4_migrate_start_stream_switch_stream_and_the_helper_never_restarts() {
    // 1
    let v1 = v1_install("g4comp");
    let ini = v1.ini.display().to_string();
    let out = v1
        .site
        .cli(&["config", "migrate", "--router-ini", &ini])
        .await;
    assert_eq!(out.code(), Some(0), "config migrate: {}", out.text());
    let text = String::from_utf8(v1.site.config_bytes()).expect("migrated config is UTF-8");
    let mut doc: toml::Table = text
        .parse()
        .unwrap_or_else(|e| panic!("the migrated config is not TOML ({e}):\n{text}"));
    let first_id = doc
        .get("runtimes")
        .and_then(toml::Value::as_table)
        .and_then(|t| t.keys().next().cloned())
        .unwrap_or_else(|| panic!("the migrated file has no [runtimes.<id>]:\n{text}"));

    let rt_b = RtDir::new(v1.site.root(), "rt-b", "fake-b", true, &["B_RT"]).into_sidecar();
    let model_b = v1.site.model("b.gguf");
    let model_e = v1.site.model("embed.gguf");
    let extra = format!(
        "[runtimes.b]\ntype = \"llama.cpp\"\nserver = {}\n\n\
         [profiles.B_RT]\nruntime = \"b\"\nmodel = {}\nctx_size = 4096\nserve = true\n\n\
         [helpers.embed]\nrole = \"embedding\"\nruntime = {}\nmodel = {}\nport = {}\n",
        qp(&rt_b.server),
        qp(&model_b),
        crate::g4_site::q(&first_id),
        qp(&model_e),
        v1.site.helper_port
    );
    let extra: toml::Table = extra.parse().expect("operator additions are TOML");
    for (key, value) in extra {
        let toml::Value::Table(new) = value else {
            continue;
        };
        let slot = doc
            .entry(key)
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if let toml::Value::Table(existing) = slot {
            existing.extend(new);
        }
    }
    v1.site
        .write_config(&toml::to_string(&doc).expect("serialize the edited config"));

    // 2
    let daemon = v1.site.launch(&[]).await;
    v1.rt.wait_main_starts(1, "migrated runtime").await;
    let helper_pid = daemon.wait_helper("embed").await;
    let items: Vec<String> = PIECES.iter().map(|p| p.to_string()).collect();
    let (code, body) = daemon.chat("A_STD", true).await;
    assert_eq!(
        code,
        200,
        "stream via the migrated runtime\n{}",
        daemon.logs()
    );
    assert_complete_stream(&body, &items);

    // 3
    let out = v1.site.cli(&["runtime", "use", "b"]).await;
    assert_eq!(out.code(), Some(0), "runtime use b: {}", out.text());
    let (code, body) = daemon.chat("B_RT", true).await;
    assert_eq!(code, 200, "stream via runtime b\n{}", daemon.logs());
    assert_complete_stream(&body, &items);
    assert!(
        rt_b.requests("/v1/chat/completions")
            .iter()
            .any(|r| r["body"].as_str().unwrap_or("").contains("B_RT")),
        "runtime b did not record the chat request"
    );

    // 4
    let resp = daemon
        .client
        .post(daemon.url("/v1/embeddings"))
        .json(&serde_json::json!({"model": "embed", "input": "hello"}))
        .send()
        .await
        .expect("POST /v1/embeddings");
    assert_eq!(resp.status().as_u16(), 200, "{}", daemon.logs());
    assert_eq!(
        String::from_utf8_lossy(&resp.bytes().await.expect("embeddings body")),
        EMBED_BODY,
        "the embeddings body is not the fake's body byte for byte"
    );
    assert_eq!(
        daemon.wait_helper("embed").await,
        helper_pid,
        "the helper PID changed across the runtime switch"
    );
    assert!(is_alive(helper_pid), "the helper died");
    assert_eq!(
        v1.rt.helper_starts().len(),
        1,
        "the helper was started more than once"
    );
}
