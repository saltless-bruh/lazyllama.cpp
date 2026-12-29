#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! A value that the probed help does not list for its option is refused before anything starts
//! (INV-03, REQ-RT-008/AC1).
use lazyllama::config::{Profile, RuntimeDef};
use lazyllama::runtime::capability::{CapabilitySet, from_help};
use lazyllama::runtime::validate::{self, ServeMode};

const UPSTREAM: &str = "upstream/8cef8201a/help.txt";
const CODACUS: &str = "codacus/27c54b4bb/llama-server.help.txt";

fn help(rel: &str) -> String {
    let root = env!("CARGO_MANIFEST_DIR");
    std::fs::read_to_string(format!("{root}/tests/fixtures/runtimes/{rel}")).unwrap()
}

fn caps(rel: &str) -> CapabilitySet {
    from_help(&help(rel), "version: 1 (abc)\n")
}

fn profile(body: &str) -> Profile {
    toml::from_str(&format!("runtime = \"r\"\nmodel = \"/m\"\n{body}")).unwrap()
}

fn layer(body: &str) -> RuntimeDef {
    toml::from_str(&format!(
        "type = \"llama.cpp\"\nserver = \"/bin/true\"\n{body}"
    ))
    .unwrap()
}

/// `(params, text)` of the refusal of `body` on `rel`.
fn refused(rel: &str, body: &str) -> (Vec<String>, String) {
    let e = validate::profile(&profile(body), &caps(rel), ServeMode::Router).unwrap_err();
    assert_eq!(e.code, "RUNTIME_CAPABILITY_MISSING", "{e}");
    (e.params.clone(), e.to_string())
}

fn accepted(rel: &str, body: &str) {
    validate::profile(&profile(body), &caps(rel), ServeMode::Router)
        .unwrap_or_else(|e| panic!("{body}: {e}"));
}

/// Verifies: REQ-RT-008/AC1, REQ-RT-008/AC2
#[test]
fn a_value_that_the_help_does_not_list_is_refused_with_the_list() {
    for (rel, body, param, one_of) in [
        (UPSTREAM, "cache_type_k = \"zzz9\"", "cache_type_k", "q8_0"),
        (
            UPSTREAM,
            "flash_attention = \"sometimes\"",
            "flash_attention",
            "auto",
        ),
        (
            CODACUS,
            "spec_type = \"no-such-type\"",
            "spec_type",
            "draft-mtp",
        ),
        (
            UPSTREAM,
            "extra_args = [\"--cache-type-k-draft\", \"zzz9\"]",
            "--cache-type-k-draft",
            "q8_0",
        ),
        (
            UPSTREAM,
            "extra_args = [\"--pooling=zzz9\"]",
            "--pooling",
            "rank",
        ),
        // a comma-separated list is judged part by part
        (
            CODACUS,
            "extra_args = [\"--spec-type\", \"ngram-mod,zzz9\"]",
            "--spec-type",
            "ngram-mod",
        ),
    ] {
        let (params, said) = refused(rel, body);
        assert_eq!(params, [param], "{body}: {said}");
        assert!(said.contains("listed: ") && said.contains(one_of), "{said}");
        for value in ["zzz9", "sometimes", "no-such-type"] {
            assert!(!said.contains(value), "{said}");
        }
    }
}

/// Verifies: REQ-RT-008/AC1
#[test]
fn a_preset_global_that_the_help_does_not_list_is_refused() {
    let def = layer("preset_globals = { pooling = \"zzz9\", LLAMA_ARG_FLASH_ATTN = \"zzz9\" }\n");
    let e = validate::profile_on(&profile(""), Some(&def), &caps(UPSTREAM), ServeMode::Router)
        .unwrap_err();
    assert_eq!(
        e.params,
        [
            "preset_globals.LLAMA_ARG_FLASH_ATTN",
            "preset_globals.pooling"
        ],
        "{e}"
    );
    assert!(!e.to_string().contains("zzz9"), "{e}");
}

/// Verifies: REQ-RT-008/AC1
///
/// llama.cpp takes other words for on and off (`common_arg_utils::is_truthy`, `is_falsey`).
#[test]
fn the_other_words_for_on_and_off_are_taken() {
    for word in [
        "on", "off", "auto", "true", "false", "1", "0", "enabled", "disabled",
    ] {
        accepted(UPSTREAM, &format!("flash_attention = \"{word}\""));
    }
    accepted(
        CODACUS,
        "extra_args = [\"--spec-type\", \"ngram-mod,draft-mtp\"]",
    );
    // no list in the help: no judgement
    accepted(
        CODACUS,
        "extra_args = [\"--load-mode\", \"zzz9\", \"--numa\", \"zzz9\"]",
    );
}

/// Verifies: REQ-RT-008/AC1
#[test]
fn every_value_that_a_captured_help_lists_passes() {
    for rel in [UPSTREAM, CODACUS, "fake-a/help.txt", "fake-b/help.txt"] {
        let caps = caps(rel);
        let text = help(rel);
        let mut judged = 0;
        for flag in text
            .split_whitespace()
            .map(|t| t.trim_end_matches(','))
            .filter(|t| t.starts_with("--") && caps.is_live(t))
        {
            for value in caps.choices(flag).into_iter().flatten() {
                judged += 1;
                let p = profile(&format!("extra_args = [\"{flag}\", \"{value}\"]"));
                validate::profile(&p, &caps, ServeMode::Single)
                    .unwrap_or_else(|e| panic!("{rel}: {flag} {value}: {e}"));
            }
        }
        assert!(judged > 0, "{rel}");
    }
}

/// Verifies: REQ-RT-008/AC1
#[test]
fn the_example_profiles_pass_on_the_captured_fork_build() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/profiles");
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let p: Profile = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        validate::profile(&p, &caps(CODACUS), ServeMode::Router)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    }
}

/// Verifies: REQ-RT-008/AC1
///
/// llama.cpp reads `-1` as `auto` where an option takes `on`, `off` and `auto` (`is_autoy`),
/// and nowhere else.
#[test]
fn minus_one_is_auto_only_where_the_option_takes_auto() {
    for (rel, body) in [
        (UPSTREAM, "flash_attention = \"-1\""),
        (UPSTREAM, "extra_args = [\"--flash-attn\", \"-1\"]"),
        (CODACUS, "extra_args = [\"--reasoning=-1\"]"),
    ] {
        accepted(rel, body);
    }
    let (params, _) = refused(UPSTREAM, "cache_type_k = \"-1\"");
    assert_eq!(params, ["cache_type_k"]);
}

/// Verifies: REQ-RT-008/AC1, REQ-RT-003/AC1
///
/// An operator's override allows what it names. It does not switch off the judgement of the
/// other values by the help's list.
#[test]
fn an_override_does_not_switch_off_the_value_list() {
    let mut set = caps(UPSTREAM);
    set.apply_overrides(&[("mtp".to_string(), true)].into_iter().collect())
        .unwrap();
    let judge = |body: &str| validate::profile(&profile(body), &set, ServeMode::Router);
    // what the override stands for
    judge("spec_type = \"draft-mtp\"").unwrap();
    for body in [
        "spec_type = \"mtp\"",
        "spec_type = \"zzz9\"",
        "extra_args = [\"--spec-type\", \"zzz9\"]",
    ] {
        let e = judge(body).expect_err(body);
        assert!(e.to_string().contains("listed: "), "{e}");
    }
}

/// Verifies: REQ-RT-003/AC1
///
/// An override of a capability whose option the help does not list: there is no list, so
/// there is no judgement.
#[test]
fn an_override_of_an_unlisted_option_judges_no_value() {
    let mut set = from_help("--model FNAME    model path\n", "version: 1 (abc)\n");
    set.apply_overrides(&[("mtp".to_string(), true)].into_iter().collect())
        .unwrap();
    validate::profile(
        &profile("spec_type = \"anything\""),
        &set,
        ServeMode::Router,
    )
    .unwrap();
}
