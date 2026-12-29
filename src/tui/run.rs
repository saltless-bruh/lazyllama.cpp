//! Terminal setup/teardown and the render-and-event loop.
use super::action::Action;
use super::dispatch::{DispatchCtx, dispatch};
use super::events::apply_event;
use super::keys::route_key;
use super::state::App;
use crate::events::Event;
use crossterm::{
    ExecutableCommand,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use std::io;
use tokio::sync::mpsc;

/// Wait for one event, then take every event already queued before the next draw, so a key
/// behind a burst of telemetry is handled within one frame (REQ-NFR-003). `false` when every
/// producer is gone.
pub async fn pump(app: &mut App, rx: &mut mpsc::Receiver<Event>, ctx: &DispatchCtx) -> bool {
    let Some(first) = rx.recv().await else {
        return false;
    };
    handle(app, first, ctx);
    while !app.should_quit {
        match rx.try_recv() {
            Ok(ev) => handle(app, ev, ctx),
            Err(_) => break,
        }
    }
    true
}

fn handle(app: &mut App, ev: Event, ctx: &DispatchCtx) {
    match ev {
        Event::Key(key) => {
            if let Some(a) = route_key(app, &key) {
                dispatch(a, app, ctx);
            }
        }
        other => {
            apply_event(app, other);
            // an event can make the open screen's data old
            if let Some(f) = app.take_refetch() {
                dispatch(Action::Fetch(f), app, ctx);
            }
        }
    }
}

/// `lazyllama tui`: a daemon client (REQ-TUI-001). Invalid config exits 2; otherwise it shows
/// OFFLINE until a daemon answers, and never starts anything long-lived but the key poller.
pub async fn run_client(cli: crate::cli::Cli) -> crate::cli::Exit {
    use crate::cli::Exit;
    let loaded = match crate::config::load(cli.config.as_deref(), &|k| std::env::var(k).ok()) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("lazyllama: invalid config (CONFIG_INVALID)\n{e}");
            return Exit::Usage;
        }
    };
    let conf = loaded.config;
    let control_port = conf.daemon.port;
    let paths = crate::daemon::paths::RuntimePaths::from_env(&|k| std::env::var(k).ok()).ok();
    let mut app = App::new(
        String::new(),
        0,
        0.0,
        String::new(),
        0.0,
        false,
        "127.0.0.1".into(),
        8080,
        String::new(),
        0,
        0,
    );
    app.control_port = control_port;
    let mut notes = Vec::new();
    app.client_bearer = crate::config::client_bearer(
        conf.security.client_key_env.as_deref(),
        &|k| std::env::var(k).ok(),
        &mut notes,
    );
    for n in loaded
        .notes
        .iter()
        .filter(|n| n.contains("REQ-MIG-008"))
        .chain(&notes)
    {
        eprintln!("lazyllama: {n}"); // before the terminal is taken over
    }
    app.redactor = crate::proxy::auth::Redactor::new(app.client_bearer.iter().cloned().collect());
    app.offline = Some(vec!["connecting...".into()]);
    let (tx, rx) = mpsc::channel::<Event>(UI_QUEUE);
    let ctx = DispatchCtx {
        tx: tx.clone(),
        client: super::bridge::ClientSlot::default(),
    };
    super::input::spawn_key_poller(tx.clone());
    tokio::spawn(super::bridge::run(
        paths,
        control_port,
        tx,
        ctx.client.clone(),
    ));
    match run(app, rx, ctx).await {
        Ok(()) => Exit::Ok,
        Err(e) => {
            eprintln!("lazyllama: terminal: {e}");
            Exit::Error
        }
    }
}

/// Events queued for the UI. Deep enough for a burst of daemon log lines between two frames;
/// beyond it the bridge drops events, as a lagged stream does.
const UI_QUEUE: usize = 1_024;

/// Take over the terminal, run the render & control loop until quit, then restore the terminal.
pub async fn run(mut app: App, mut rx: mpsc::Receiver<Event>, ctx: DispatchCtx) -> io::Result<()> {
    // 3. Terminal Initialization
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    stdout.execute(EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // 5. The Render & Control Loop
    loop {
        terminal.draw(|f| super::draw(f, &mut app))?;
        if !pump(&mut app, &mut rx, &ctx).await || app.should_quit {
            break;
        }
    }

    // Save the history buffer; a failure is printed after the alternate screen is left (below).
    let history_error = if app.console_history.is_empty() {
        None
    } else {
        let path = crate::storage::history::history_path(&|k| std::env::var(k).ok());
        let content = app.console_history.join("\n");
        tokio::task::spawn_blocking(move || {
            crate::storage::history::save_history(&path, &content).err()
        })
        .await
        .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
    };

    // 6. Clean Teardown
    disable_raw_mode()?;
    io::stdout().execute(LeaveAlternateScreen)?;
    if let Some(e) = history_error {
        eprintln!("lazyllama: {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::backend::TestBackend;

    /// Verifies: REQ-NFR-003/AC1
    #[tokio::test]
    async fn key_render_latency_under_budget_while_streaming() {
        let mut app = crate::ui::tests::fixture();
        let (tx, mut rx) = mpsc::channel(2_048);
        let ctx = DispatchCtx {
            tx: tx.clone(),
            client: Default::default(),
        };
        for i in 0..1_000 {
            tx.send(Event::LogLine(format!(">>> burst {i}")))
                .await
                .unwrap();
        }
        tx.send(Event::Key(KeyEvent::new(
            KeyCode::Char('h'),
            KeyModifiers::NONE,
        )))
        .await
        .unwrap();
        let mut t = Terminal::new(TestBackend::new(120, 40)).unwrap();
        let start = std::time::Instant::now();
        assert!(pump(&mut app, &mut rx, &ctx).await);
        t.draw(|f| crate::tui::draw(f, &mut app)).unwrap();
        let took = start.elapsed();
        assert!(
            app.show_help,
            "the key behind the burst was handled in this frame"
        );
        assert!(
            took.as_millis() <= u128::from(crate::config::TUI_INPUT_LATENCY_MS),
            "key-to-render took {took:?}"
        );
    }
}
