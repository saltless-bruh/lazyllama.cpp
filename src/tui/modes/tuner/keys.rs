//! Tuner keys: page/field edits and the apply request.
use crate::tui::action::Action;
use crate::tui::state::App;
use crossterm::event::{KeyCode, KeyEvent};

pub fn on_key(app: &mut App, key: &KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Esc | KeyCode::Char('t') => app.show_tuner = false,
        KeyCode::Tab => {
            app.tuner_page = (app.tuner_page + 1) % 3;
            app.tuner_selected = 0;
        }
        KeyCode::Up if app.tuner_selected > 0 => {
            app.tuner_selected -= 1;
        }
        KeyCode::Down => {
            let max_idx = match app.tuner_page {
                0 => 9,
                1 => 5,
                2 => 5,
                _ => 0,
            };
            if app.tuner_selected < max_idx {
                app.tuner_selected += 1;
            }
        }
        KeyCode::Left | KeyCode::Right => {
            let is_right = key.code == KeyCode::Right;
            match app.tuner_page {
                0 => match app.tuner_selected {
                    0 => {
                        if is_right && app.current_ngl < 99 {
                            app.current_ngl += 1;
                        } else if !is_right && app.current_ngl > 0 {
                            app.current_ngl -= 1;
                        }
                    }
                    1 => {
                        if is_right && app.current_ctx < 131072 {
                            app.current_ctx += 1024;
                        } else if !is_right && app.current_ctx > 1024 {
                            app.current_ctx -= 1024;
                        }
                    }
                    2 => {
                        if is_right && app.current_threads < app.cpu_core_count {
                            app.current_threads += 1;
                        } else if !is_right && app.current_threads > 1 {
                            app.current_threads -= 1;
                        }
                    }
                    3 => {
                        if is_right && app.current_batch < 8192 {
                            app.current_batch *= 2;
                        } else if !is_right && app.current_batch > 128 {
                            app.current_batch /= 2;
                        }
                    }
                    4 => {
                        if is_right && app.current_parallel < 16 {
                            app.current_parallel += 1;
                        } else if !is_right && app.current_parallel > 1 {
                            app.current_parallel -= 1;
                        }
                    }
                    5 => {
                        app.flash_attn = !app.flash_attn;
                    }
                    6 => {
                        app.mlock = !app.mlock;
                    }
                    7 => {
                        app.no_mmap = !app.no_mmap;
                    }
                    8 => {
                        if is_right && app.cache_k_idx < 8 {
                            app.cache_k_idx += 1;
                        } else if !is_right && app.cache_k_idx > 0 {
                            app.cache_k_idx -= 1;
                        }
                    }
                    9 => {
                        if is_right && app.cache_v_idx < 8 {
                            app.cache_v_idx += 1;
                        } else if !is_right && app.cache_v_idx > 0 {
                            app.cache_v_idx -= 1;
                        }
                    }
                    _ => {}
                },
                1 => match app.tuner_selected {
                    0 => {
                        if is_right {
                            app.rope_base += 10000;
                        } else if !is_right && app.rope_base > 10000 {
                            app.rope_base -= 10000;
                        }
                    }
                    1 => {
                        if is_right {
                            app.rope_scale += 0.5;
                        } else if !is_right && app.rope_scale > 1.0 {
                            app.rope_scale -= 0.5;
                        }
                    }
                    2 => {
                        if is_right && app.defrag_thold < 1.0 {
                            app.defrag_thold += 0.1;
                        } else if !is_right && app.defrag_thold > -1.0 {
                            app.defrag_thold -= 0.1;
                        }
                    }
                    3 => {
                        if is_right {
                            app.draft_max += 1;
                        } else if !is_right && app.draft_max > 1 {
                            app.draft_max -= 1;
                        }
                    }
                    4 => {
                        if is_right {
                            app.draft_min += 1;
                        } else if !is_right && app.draft_min > 1 {
                            app.draft_min -= 1;
                        }
                    }
                    5 => {
                        if is_right && app.draft_model_idx < app.available_models.len() {
                            app.draft_model_idx += 1;
                        } else if !is_right && app.draft_model_idx > 0 {
                            app.draft_model_idx -= 1;
                        }
                    }
                    _ => {}
                },
                2 => match app.tuner_selected {
                    0 => {
                        if is_right && app.threads_batch < app.cpu_core_count {
                            app.threads_batch += 1;
                        } else if !is_right && app.threads_batch > 1 {
                            app.threads_batch -= 1;
                        }
                    }
                    1 => {
                        if is_right && app.ubatch_size < app.current_batch {
                            app.ubatch_size *= 2;
                        } else if !is_right && app.ubatch_size > 32 {
                            app.ubatch_size /= 2;
                        }
                    }
                    2 => {
                        app.cont_batching = !app.cont_batching;
                    }
                    3 => {
                        app.ctx_shift = !app.ctx_shift;
                    }
                    4 => {
                        app.metrics = !app.metrics;
                    }
                    5 => {
                        app.api_key = !app.api_key;
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        KeyCode::Enter => return apply(app),
        _ => {}
    }
    None
}

/// Enter: build today's key/value set for the active model's router section (v0.2.0 `main.rs`
/// key arm). The write and the restart are `dispatch`'s job.
fn apply(app: &mut App) -> Option<Action> {
    // Deep Tuner -> router.ini SECTION EDITOR. Writes the tuned flags into
    // the active model's [section] in router.ini (preserving its model path
    // and the other sections), then restarts the router to apply them.
    let section = app.active_model.clone();
    if section.is_empty() || section == "None" {
        app.add_log(
            ">>> TUNER: no active model - select one in the Hot-Swap deck (Tab) before applying."
                .to_string(),
        );
        return None;
    }
    if app.router_ini.is_none() {
        app.add_log(
            ">>> TUNER: refusing to apply — set `router_ini` in config.toml (REQ-SEC-013, DEC-04)"
                .to_string(),
        );
        return None;
    }
    let cache_types = [
        "f16", "f32", "bf16", "q8_0", "q4_0", "q4_1", "iq4_nl", "q5_0", "q5_1",
    ];
    let mut kv: Vec<(String, String)> = vec![
        ("ngl".to_string(), app.current_ngl.to_string()),
        ("ctx-size".to_string(), app.current_ctx.to_string()),
        ("batch-size".to_string(), app.current_batch.to_string()),
        ("ubatch-size".to_string(), app.ubatch_size.to_string()),
        ("threads".to_string(), app.current_threads.to_string()),
        ("threads-batch".to_string(), app.threads_batch.to_string()),
        ("parallel".to_string(), app.current_parallel.to_string()),
        (
            "flash-attn".to_string(),
            if app.flash_attn {
                "on".to_string()
            } else {
                "off".to_string()
            },
        ),
        (
            "cache-type-k".to_string(),
            cache_types[app.cache_k_idx].to_string(),
        ),
        (
            "cache-type-v".to_string(),
            cache_types[app.cache_v_idx].to_string(),
        ),
        ("cont-batching".to_string(), app.cont_batching.to_string()),
        ("rope-freq-base".to_string(), app.rope_base.to_string()),
        ("rope-freq-scale".to_string(), format!("{}", app.rope_scale)),
        ("defrag-thold".to_string(), format!("{}", app.defrag_thold)),
    ];
    if app.mlock {
        kv.push(("mlock".to_string(), "true".to_string()));
    }
    if app.no_mmap {
        kv.push(("no-mmap".to_string(), "true".to_string()));
    }
    app.show_tuner = false;
    Some(Action::ApplyTuner { section, kv })
}
