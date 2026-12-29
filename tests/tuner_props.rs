#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.15: the control table against the real resolver (REQ-TUI-004) and the tuner's TOML
//! writer against generated files (REQ-CFG-012/AC2).
use lazyllama::config::param_write::{Changes, splice};
use lazyllama::config::v2::Profile;
use lazyllama::model::controls::{CONTROLS, Control, PAGES, Page, Range, step_value};
use lazyllama::model::params::{self, Kind, baseline_gaps};
use lazyllama::runtime::capability::from_help;
use lazyllama::runtime::capability::{Capability, CapabilitySet, Provenance};
use lazyllama::runtime::resolved::resolve_args_with;
use lazyllama::runtime::validate::param_support;
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

const HELP: &str = "
----- common params -----

-c,    --ctx-size N                     size of the prompt context
-ngl,  --gpu-layers, --n-gpu-layers N   layers in VRAM
-ot,   --override-tensor <pattern>      override tensor buffer type
-t,    --threads N                      threads
-tb,   --threads-batch N                threads for batches
-b,    --batch-size N                   batch
-ub,   --ubatch-size N                  ubatch
       --mlock                          keep model in RAM
       --no-mmap                        do not map
-fa,   --flash-attn [on|off|auto]       Flash Attention
-ctk,  --cache-type-k TYPE              KV cache data type for K
                                        allowed values: f32, f16, q8_0
-ctv,  --cache-type-v TYPE              KV cache data type for V
                                        allowed values: f32, f16, q8_0
       --context-shift                  context shift
       --rope-freq-base N               base frequency
       --rope-freq-scale N              frequency scale
-md,   --model-draft FNAME              draft model
       --draft-max N                    draft tokens
       --draft-min N                    minimum draft tokens
       --spec-type {none,ngram-cache}   speculative type
-np,   --parallel N                     slots
-cb,   --cont-batching                  continuous batching
       --jinja                          jinja templates
";

/// A runtime that takes every control.
fn full_caps() -> CapabilitySet {
    let mut caps = from_help(HELP, "version: 1 (abc)");
    caps.apply_overrides(&BTreeMap::from([("mtp".to_string(), true)]))
        .unwrap();
    caps
}

const BASE: &str = "runtime = \"main\"\nmodel = \"/m/a.gguf\"\n";

/// One valid value for a control, from a random number.
fn value_of(c: &Control, caps: &CapabilitySet, n: u32) -> Option<toml::Value> {
    let spec = params::lookup(c.param).unwrap();
    let flag = param_support(spec, caps).unwrap();
    Some(match spec.kind {
        Kind::Int { min, .. } => toml::Value::Integer(min.max(0) + i64::from(n % 100_000)),
        Kind::Float => toml::Value::Float(f64::from(n % 100_000 + 1) / 8.0),
        Kind::Bool => toml::Value::Boolean(true),
        Kind::Enum => {
            let choices = caps.choices(flag.unwrap()).unwrap();
            toml::Value::String(choices[n as usize % choices.len()].clone())
        }
        Kind::Path => toml::Value::String(format!("/m/draft-{}.gguf", n % 5)),
        Kind::List => return None,
    })
}

/// The written settings of a profile: each preset key or flag with its value.
fn settings(text: &str, caps: &CapabilitySet) -> BTreeMap<String, String> {
    let p: Profile = toml::from_str(text).unwrap();
    let r = resolve_args_with(&p, caps).unwrap();
    r.preset.into_iter().collect()
}

proptest! {
    /// Verifies: REQ-TUI-004/AC1
    #[test]
    fn every_control_is_one_registry_param_and_applies(n in any::<u32>(), others in any::<u32>()) {
        let caps = full_caps();
        for c in CONTROLS {
            prop_assert!(params::lookup(c.param).is_some(), "{}", c.param);
            let Some(value) = value_of(c, &caps, n) else {
                continue; // a list is read-only
            };
            // every other control already holds a value: none of them may move
            let mut base = BASE.to_string();
            for o in CONTROLS.iter().filter(|o| o.param != c.param) {
                if let Some(v) = value_of(o, &caps, others) {
                    base.push_str(&format!("{} = {v}\n", o.param));
                }
            }
            let changes = Changes::from([(c.param.to_string(), Some(value.clone()))]);
            let applied = splice(&base, &[], &changes).unwrap();
            let (before, after) = (settings(&base, &caps), settings(&applied, &caps));
            let changed: BTreeSet<&String> = before
                .keys()
                .chain(after.keys())
                .filter(|k| before.get(*k) != after.get(*k))
                .collect();
            prop_assert_eq!(changed.len(), 1, "{}: {:?}", c.param, changed);
            let args = resolve_args_with(&toml::from_str(&applied).unwrap(), &caps).unwrap();
            let key = *changed.first().unwrap();
            prop_assert!(args.args.contains(&format!("--{key}")), "{}: {:?}", c.param, args.args);
        }
    }

    /// Whatever Left and Right make from a value is a value the registry accepts.
    ///
    /// Verifies: REQ-TUI-004/AC1
    #[test]
    fn a_step_gives_a_registry_value_or_the_default(n in any::<u32>(), ups in proptest::collection::vec(any::<bool>(), 0..12)) {
        let caps = full_caps();
        for c in CONTROLS {
            let spec = params::lookup(c.param).unwrap();
            let choices: Vec<String> = ["x", "y"].map(String::from).to_vec();
            let range = Range { kind: spec.kind, step: c.step, choices: &choices };
            let mut value = value_of(c, &caps, n).map(|v| serde_json::to_value(v).unwrap());
            for up in &ups {
                value = step_value(range, value.as_ref(), *up);
                if let (Some(v), false) = (&value, matches!(spec.kind, Kind::Enum | Kind::Path | Kind::List)) {
                    let v: toml::Value = serde_json::from_value(v.clone()).unwrap();
                    prop_assert!(params::check(c.param, &v).is_ok(), "{}: {v}", c.param);
                }
            }
        }
    }
}

/// Verifies: REQ-TUI-004/AC2
#[test]
fn unsupported_control_hidden_or_disabled_with_reason() {
    let caps = from_help("-c,  --ctx-size N   context\n", "version: 1 (abc)");
    for c in CONTROLS {
        let spec = params::lookup(c.param).unwrap();
        match param_support(spec, &caps) {
            Ok(_) => assert_eq!(c.param, "ctx_size"),
            Err(why) => assert!(!why.is_empty(), "{}", c.param),
        }
    }
}

/// Verifies: REQ-TUI-004/AC4
#[test]
fn pages_compute_ctx_spec_server() {
    assert_eq!(
        PAGES.map(Page::title),
        ["Compute", "Context/KV", "Speculation", "Server"]
    );
    let on = |page| -> Vec<&str> {
        CONTROLS
            .iter()
            .filter(|c| c.page == page)
            .map(|c| c.param)
            .collect()
    };
    assert_eq!(
        on(Page::Compute),
        [
            "ngl",
            "override_tensor",
            "threads",
            "threads_batch",
            "batch",
            "ubatch",
            "mlock",
            "no_mmap"
        ]
    );
    assert_eq!(
        on(Page::ContextKv),
        [
            "ctx_size",
            "flash_attention",
            "cache_type_k",
            "cache_type_v",
            "ctx_shift",
            "rope_freq_base",
            "rope_freq_scale"
        ]
    );
    assert_eq!(
        on(Page::Speculation),
        ["draft_model", "draft_max", "draft_min", "spec_type"]
    );
    assert_eq!(on(Page::Server), ["parallel", "cont_batching", "jinja"]);
    let unique: BTreeSet<&str> = CONTROLS.iter().map(|c| c.param).collect();
    assert_eq!(unique.len(), CONTROLS.len());
}

const KEYS: [&str; 4] = ["ctx_size", "ngl", "batch", "ubatch"];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Style {
    Header,
    Dotted,
    Inline,
}

/// A config with one profile in the given layout. `lines` holds, per key, its value and
/// whether it has a trailing comment; `None` leaves the key out.
fn file(style: Style, lines: &[Option<(u16, bool)>], crlf: bool) -> String {
    let mut out = vec!["# top".to_string(), "schema_version = 2 # v".to_string()];
    let set = KEYS
        .iter()
        .zip(lines)
        .filter_map(|(k, l)| l.map(|l| (k, l)));
    match style {
        Style::Header => {
            out.push("[profiles.A] # header".into());
            out.push("runtime = \"main\"".into());
            for (k, (v, c)) in set {
                let c = if c {
                    format!("  # about {k}")
                } else {
                    String::new()
                };
                out.push(format!("{k}   =  {v}{c}"));
            }
            out.push("# after the profile".into());
        }
        Style::Dotted => {
            out.push("[profiles]".into());
            out.push("A.runtime = \"main\"".into());
            for (k, (v, c)) in set {
                let c = if c {
                    format!(" # about {k}")
                } else {
                    String::new()
                };
                out.push(format!("A.{k} = {v}{c}"));
            }
        }
        Style::Inline => {
            let inner: String = set.map(|(k, (v, _))| format!(", {k} = {v}")).collect();
            out.push("[profiles]".into());
            out.push(format!("A = {{ runtime = \"main\"{inner} }} # inline"));
        }
    }
    out.push("[other]".into());
    out.push("kept = [ 1, # one\n  2 ]".into());
    let nl = if crlf { "\r\n" } else { "\n" };
    out.join("\n").replace('\n', nl) + nl
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(600))]

    /// Every change either gives exactly the wanted values with every other byte in place, or
    /// is refused.
    ///
    /// Verifies: REQ-CFG-012/AC2
    #[test]
    fn toml_edit_round_trip_keeps_comments_and_order(
        style in prop_oneof![Just(Style::Header), Just(Style::Dotted), Just(Style::Inline)],
        crlf in any::<bool>(),
        have in proptest::collection::vec(proptest::option::of((1u16..999, any::<bool>())), 4),
        want in proptest::collection::vec(proptest::option::of(proptest::option::of(1000u16..1999)), 4),
    ) {
        let old = file(style, &have, crlf);
        let changes: Changes = KEYS
            .iter()
            .zip(&want)
            .filter_map(|(k, w)| {
                w.map(|v| (k.to_string(), v.map(|v| toml::Value::Integer(v.into()))))
            })
            .collect();
        let new = splice(&old, &["profiles", "A"], &changes);
        let new = new.map_err(|e| TestCaseError::fail(format!("refused: {e}\n{old}")))?;

        let mut wanted: toml::Table = toml::from_str(&old).unwrap();
        let profile = wanted["profiles"]["A"].as_table_mut().unwrap();
        for (k, v) in &changes {
            match v {
                Some(v) => profile.insert(k.clone(), v.clone()),
                None => profile.remove(k),
            };
        }
        prop_assert_eq!(toml::from_str::<toml::Table>(&new).unwrap(), wanted, "{}", new);
        prop_assert_eq!(new.contains("\r\n"), crlf);
        prop_assert!(!new.replace("\r\n", "").contains('\n') || !crlf, "{new:?}");

        // every comment is still there, in the same order
        let comments = |t: &str| -> Vec<String> {
            t.lines()
                .filter_map(|l| l.find('#').map(|i| l[i..].trim_end().to_string()))
                .collect()
        };
        prop_assert_eq!(comments(&new), comments(&old), "{}\n---\n{}", old, new);

        // lines that set no changed key are byte for byte the same, in the same order
        let key_of = |l: &str| {
            let name = l.split('=').next().unwrap_or_default().trim();
            name.rsplit('.').next().unwrap_or_default().to_string()
        };
        let untouched = |t: &str| -> Vec<String> {
            t.split_inclusive('\n')
                .filter(|l| !l.trim_start().starts_with('#'))
                .filter(|l| !changes.contains_key(&key_of(l)) && !l.starts_with("A = {"))
                .map(str::to_string)
                .collect()
        };
        prop_assert_eq!(untouched(&new), untouched(&old), "{}\n---\n{}", old, new);

        // in an inline table the entries that did not change keep their bytes
        for (k, l) in KEYS.iter().zip(&have) {
            if let (Some((v, _)), false, Style::Inline) = (l, changes.contains_key(*k), style) {
                prop_assert!(new.contains(&format!(", {k} = {v}")), "{k}: {new}");
            }
        }

        // a value that is only replaced keeps its line's spacing and comment
        for (k, v) in &changes {
            let had = KEYS.iter().position(|x| x == k).and_then(|i| have[i]);
            if let (Some((was, _)), Some(v), Style::Header) = (had, v, style) {
                prop_assert!(new.contains(&format!("{k}   =  {v}")), "{k} {was}: {new}");
            }
        }
    }
}

/// A layout that cannot be edited in place is refused, never rewritten.
///
/// Verifies: REQ-CFG-012/AC2
#[test]
fn a_value_that_cannot_be_spliced_is_refused() {
    let change = |k: &str| Changes::from([(k.to_string(), None)]);
    for text in [
        "[profiles.A]\nx = [\n  1, # why\n]\n",
        "[profiles.A.x]\ny = 1\n",
    ] {
        let e = splice(text, &["profiles", "A"], &change("x")).unwrap_err();
        assert!(!e.is_empty(), "{text}");
    }
}

/// The edge layouts that the removed INI writer was pinned on, for the profile writer: an
/// indented header, no final newline, a later table, and a profile that is not there.
///
/// Verifies: REQ-CFG-012/AC2
#[test]
fn the_writer_keeps_the_edge_layouts() {
    let set = |k: &str, v: i64| Changes::from([(k.to_string(), Some(toml::Value::Integer(v)))]);
    let edit = |text: &str, id: &str, c: &Changes| splice(text, &["profiles", id], c);
    for (old, key, new) in [
        ("  [profiles.A]  \nk=1\n", "k", "  [profiles.A]  \nk=2\n"),
        ("[profiles.A]\nm = 1", "k", "[profiles.A]\nm = 1\nk = 2\n"),
        (
            "[profiles.A]\nm = 1\n\n[profiles.B]\nk = 1\n",
            "k",
            "[profiles.A]\nm = 1\nk = 2\n\n[profiles.B]\nk = 1\n",
        ),
    ] {
        assert_eq!(edit(old, "A", &set(key, 2)).unwrap(), new, "{old:?}");
    }
    assert!(edit("[profiles.A]\nk = 1\n", "Z", &set("k", 2)).is_err());
}

/// Every way a derived baseline can leave an optimization on is listed with why.
///
/// Verifies: REQ-PROF-006/AC1, REQ-PROF-006/AC2
#[test]
fn baseline_gaps_names_each_optimization_that_stays_on() {
    let none = BTreeMap::new();
    let profile = |extra: &str| -> Profile { toml::from_str(&format!("{BASE}{extra}")).unwrap() };
    let async_cpu = |variant: Option<&str>| {
        CapabilitySet::from_entries([(
            "async_cpu_split".to_string(),
            Capability {
                present: true,
                variant: variant.map(String::from),
                provenance: Provenance::Override,
                evidence: None,
            },
        )])
    };
    let names = |gaps: &[(&'static str, String)]| -> Vec<&'static str> {
        gaps.iter().map(|g| g.0).collect()
    };
    let caps = from_help("-c, --ctx-size N   context\n", "version: 1 (abc)");
    let env = BTreeMap::from([("GGML_CUDA_REGISTER_HOST".to_string(), "1".to_string())]);
    let gaps = baseline_gaps(&profile(""), &caps, &env);
    assert_eq!(names(&gaps), ["host_register"], "{gaps:?}");
    assert!(gaps[0].1.contains("GGML_CUDA_REGISTER_HOST"), "{gaps:?}");

    let gaps = baseline_gaps(&profile("cache_type_k = \"f16\"\n"), &caps, &none);
    assert_eq!(names(&gaps), ["cache_type_k"], "{gaps:?}");
    assert!(
        gaps[0].1.contains("does not list --cache-type-k"),
        "{gaps:?}"
    );

    let gaps = baseline_gaps(&profile(""), &async_cpu(None), &none);
    assert_eq!(names(&gaps), ["async_cpu"], "{gaps:?}");
    assert!(gaps[0].1.contains("not known"), "{gaps:?}");

    let gaps = baseline_gaps(&profile(""), &async_cpu(Some("default-on")), &none);
    assert_eq!(names(&gaps), ["async_cpu"], "{gaps:?}");
    assert!(gaps[0].1.contains("does not list it"), "{gaps:?}");

    assert!(baseline_gaps(&profile(""), &async_cpu(Some("default-off")), &none).is_empty());
    assert!(baseline_gaps(&profile(""), &full_caps(), &none).is_empty());
}

/// A number that is not set stays at the default on Left: a limit is not a value to write.
///
/// Verifies: REQ-TUI-004/AC1, INV-18
#[test]
fn left_on_an_unset_number_keeps_the_default() {
    for c in CONTROLS {
        let spec = params::lookup(c.param).unwrap();
        if matches!(spec.kind, Kind::Int { .. } | Kind::Float) {
            let range = Range {
                kind: spec.kind,
                step: c.step,
                choices: &[],
            };
            assert_eq!(step_value(range, None, false), None, "{}", c.param);
        }
    }
}
