//! Terminal setup/teardown and the render-and-event loop.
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

        tokio::select! {
            Some(event) = rx.recv() => {
                match event {
                    Event::Key(key) => {
                        if let Some(a) = route_key(&mut app, &key) {
                            dispatch(a, &mut app, &ctx);
                        }
                    }
                    other => apply_event(&mut app, other),
                }
            }
        }

        if app.should_quit {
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
        eprintln!("saltnitor: {e}");
    }
    Ok(())
}
