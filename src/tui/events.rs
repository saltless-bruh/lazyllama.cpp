//! Applies non-key `Event`s to the TUI state.
use super::state::App;
use crate::events::Event;
use crate::model::interrogate;

/// Fold one non-key event into `app`. `Event::Key` is routed by `tui::run`, not here.
pub fn apply_event(app: &mut App, event: Event) {
    match event {
        Event::Key(_) => {}
        // --- Live Streaming Event Handlers ---
        Event::ApiStreamStart { ttft_ms } => {
            app.last_ttft = ttft_ms;
            app.last_api_result.clear(); // Clear the "Sending payload..." message
        }
        Event::ApiStreamChunk(token) => {
            app.last_api_result.push_str(&token); // Paint it to the screen instantly
        }
        Event::ApiStreamEnd { metrics, status } => {
            let (ttft, pp, tg) = interrogate::render(&metrics);
            app.last_metrics = metrics;
            let final_msg = format!(
                "[{}] {}",
                status,
                app.last_api_result.chars().take(30).collect::<String>()
            );
            app.add_log(format!("API Strike: {ttft} | {pp} | {tg} | {final_msg}"));
        }
        Event::Requests { prompt, counts } => {
            if prompt == app.prompt && app.pending_disruption.is_some() {
                app.requests = Some(counts);
            }
        }
        Event::PromptMark {
            prompt,
            mark,
            stopped,
        } => {
            if prompt == app.prompt && app.pending_disruption.is_some() {
                app.prompt_mark = mark;
                app.prompt_stopped = stopped;
            }
        }
        Event::ModelsFetched(models) => apply_models(app, models),
        Event::PortAudit(status) => {
            app.port_status = status;
        }
        Event::HardwareUpdate {
            ram_used,
            cpu_load,
            gpu,
            cpu_cores,
            swap_used,
            swap_total,
            processes,
            users,
            sys_uptime,
        } => {
            app.ram_used = ram_used;
            app.cpu_cores = cpu_cores;
            app.swap_used = swap_used;
            app.swap_total = swap_total;
            app.sys_uptime = sys_uptime;
            app.apply_gpu_sample(gpu);

            app.set_processes(&processes, users);

            if app.cpu_history.len() >= 100 {
                app.cpu_history.remove(0);
            }
            app.cpu_history.push(cpu_load);
        }
        Event::LogLine(line) => {
            // the daemon's only notice of a reload is this line
            app.panels.stale |= line.starts_with("config reloaded:");
            app.add_log(line);
        }
        Event::View(reply) => app.apply_view(*reply),
        Event::ActiveModelSet(m) => {
            app.panels.stale = true;
            app.active_model = m.clone();
            app.add_log(format!(">>> EXTERNAL: resident model is now {}", m));
        }
        // the target of the panels stays: it is what the operator chose, not what is resident
        Event::ActiveModelCleared => {
            app.panels.stale = true;
            app.add_log(">>> EXTERNAL: no model is resident now".to_string());
        }
        // Daemon-side bookkeeping: the TUI sees its effects through log lines and status.
        Event::TaskFailed { .. } | Event::LoadStarted { .. } | Event::LoadFinished { .. } => {}
        Event::Offline(tried) => app.offline = Some(tried),
        Event::Online(session) => {
            app.panels.stale = true;
            app.apply_session(&session);
        }
        Event::Error { source, message } => {
            if source == "interrogator" {
                // Show why the strike failed in the deck instead of leaving "Sending payload...".
                if app.last_api_result == "Sending payload..." {
                    app.last_api_result.clear();
                }
                app.last_api_result.push_str(&format!("ERROR: {message}"));
            }
            app.last_error = Some(format!("{source}: {message}"));
            app.add_log(format!(">>> ERROR [{source}]: {message}"));
        }
        Event::Tick | Event::StartupResidency(_) => {}
    }
}

fn apply_models(app: &mut App, models: Vec<String>) {
    app.available_models = models;

    // --- Auto-select the first model if we don't have one ---
    if app.active_model == "None" && !app.available_models.is_empty() {
        let first_model = app.available_models[0].clone();
        app.active_model = first_model.clone();

        // Dynamically rewrite the console input with the first discovered model
        app.console_input = format!(
            r#"{{"model": "{}", "messages": [{{"role": "user", "content": "ping"}}]}}"#,
            first_model
        );
        app.console_cursor = app.console_input.chars().count();
    }

    // --- FIXED: Prevent out-of-bounds using the new Hot-Swap ListState ---
    if let Some(selected) = app.hot_swap_state.selected() {
        if selected >= app.available_models.len() && !app.available_models.is_empty() {
            // If the list shrank, snap the cursor to the bottom
            app.hot_swap_state
                .select(Some(app.available_models.len() - 1));
        } else if app.available_models.is_empty() {
            // If all models were deleted, clear the cursor
            app.hot_swap_state.select(None);
        }
    } else if !app.available_models.is_empty() {
        // If we just booted and have models, initialize the cursor at index 0
        app.hot_swap_state.select(Some(0));
    }
}
