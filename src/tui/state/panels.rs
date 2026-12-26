//! The data and cursors of the F2, F3 and F4 screens. Everything shown comes from the daemon;
//! the TUI only keeps the operator's unsaved tuner edits beside it.
use super::{App, Screen};
use crate::events::ViewReply;
use crate::model::controls::PAGES;
use crate::model::views::{ControlView, ModelRow, TunerView};
use crate::tui::action::{Action, Fetch};
use serde_json::Value;
use std::collections::BTreeMap;

/// Params by name as they are sent; `None` removes one.
pub type Params = BTreeMap<String, Option<Value>>;

#[derive(Debug, Default)]
pub struct Panels {
    /// `GET /admin/runtimes`; `None` until the daemon answered.
    pub runtimes: Option<Result<Value, String>>,
    pub models: Option<Result<Vec<ModelRow>, String>>,
    /// The first line F2 shows, and the profile F3 has selected.
    pub runtime_scroll: u16,
    pub model_row: usize,
    pub tuner: TunerState,
    /// Something changed since the open screen was fetched.
    pub stale: bool,
}

#[derive(Debug, Default)]
pub struct TunerState {
    /// The profile that was asked for.
    pub wanted: Option<String>,
    pub view: Option<Result<TunerView, String>>,
    pub page: usize,
    pub selected: usize,
    /// Unsaved values by param; `None` removes the param.
    pub edits: Params,
    /// The ID being typed for a derived baseline.
    pub naming: Option<String>,
    /// The profile whose apply waits for the daemon's answer.
    pub waiting: Option<String>,
    /// The profile the unsaved edits belong to.
    pub edits_of: Option<String>,
    /// What an apply that failed had sent, and for which profile.
    pub unapplied: Option<(String, Params)>,
    /// The first line of the messages that the screen shows.
    pub message_scroll: usize,
    /// What the last action said.
    pub messages: Vec<String>,
}

impl TunerState {
    pub fn view(&self) -> Option<&TunerView> {
        self.view.as_ref().and_then(|v| v.as_ref().ok())
    }

    /// The controls of the open page, in the registry's order.
    pub fn page_controls(&self) -> Vec<&ControlView> {
        let page = PAGES[self.page % PAGES.len()];
        self.view()
            .map(|v| v.controls.iter().filter(|c| c.page == page).collect())
            .unwrap_or_default()
    }

    pub fn selected_control(&self) -> Option<&ControlView> {
        self.page_controls().get(self.selected).copied()
    }

    /// The value shown: the unsaved edit, else the profile's.
    pub fn value<'a>(&'a self, c: &'a ControlView) -> Option<&'a Value> {
        match self.edits.get(&c.param) {
            Some(edit) => edit.as_ref(),
            None => c.value.as_ref(),
        }
    }

    /// Set one param; an edit that equals the profile's value is no edit.
    pub fn set(&mut self, param: &str, value: Option<Value>) {
        let current = self
            .view()
            .and_then(|v| v.controls.iter().find(|c| c.param == param))
            .and_then(|c| c.value.clone());
        if current == value {
            self.edits.remove(param);
        } else {
            self.edits.insert(param.to_string(), value);
        }
    }

    /// What Enter sends: the edits, and the params of a failed apply that the file holds now
    /// but the runtime may not.
    pub fn to_send(&self) -> Params {
        let Some(view) = self.view() else {
            return Params::new();
        };
        let held = |name: &str, value: &Option<Value>| {
            view.controls
                .iter()
                .any(|c| c.param == name && &c.value == value)
        };
        let mut out: Params = self
            .unapplied
            .iter()
            .filter(|(profile, _)| view.profile.as_ref() == Some(profile))
            .flat_map(|(_, sent)| sent.iter())
            .filter(|(name, value)| held(name, value))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        out.extend(self.edits.clone());
        out
    }

    /// Say something new; the screen starts at its first line.
    pub fn say(&mut self, lines: Vec<String>) {
        self.messages = lines;
        self.message_scroll = 0;
    }

    fn take_view(&mut self, result: Result<Value, String>) {
        let view =
            result.and_then(|v| serde_json::from_value::<TunerView>(v).map_err(|e| e.to_string()));
        if let Ok(v) = &view {
            self.wanted.clone_from(&v.profile);
            // edits never move to another profile
            if self.edits_of != v.profile {
                if let (Some(old), false) = (&self.edits_of, self.edits.is_empty()) {
                    self.say(vec![format!("unsaved edits of {old} were dropped")]);
                }
                self.edits.clear();
                self.edits_of.clone_from(&v.profile);
            }
            // an edit that the file now holds is saved
            self.edits.retain(|param, edit| {
                v.controls
                    .iter()
                    .any(|c| &c.param == param && c.value != *edit)
            });
        }
        self.view = Some(view);
        self.selected = self
            .selected
            .min(self.page_controls().len().saturating_sub(1));
    }

    /// The answer to the apply of `profile` that sent `sent`; it may come long after, so only
    /// that profile's edits of those values are done with.
    fn applied(
        &mut self,
        profile: String,
        sent: Params,
        result: Result<Value, String>,
    ) -> Option<String> {
        if self.waiting.as_ref() == Some(&profile) {
            self.waiting = None;
        }
        match result {
            Ok(v) => {
                let text = |k: &str| v[k].as_str().map(str::to_string);
                let mut said: Vec<String> = text("statement")
                    .map(|s| format!("{profile}: {s}"))
                    .into_iter()
                    .collect();
                if let (Some(file), Some(backup)) = (text("file"), text("backup")) {
                    said.push(format!("written: {file} (backup {backup})"));
                }
                self.say(said);
                if self.edits_of.as_ref() == Some(&profile) {
                    self.edits.retain(|k, v| sent.get(k) != Some(v));
                }
                self.unapplied = None;
                None
            }
            Err(message) => {
                let message = format!("{profile}: {message}");
                self.say(vec![message.clone()]);
                self.unapplied = Some((profile, sent));
                Some(message)
            }
        }
    }

    fn derived(&mut self, result: Result<Value, String>) -> Option<String> {
        let v = match result {
            Ok(v) => v,
            Err(message) => {
                self.say(vec![message.clone()]);
                return Some(message);
            }
        };
        let text = |v: &Value| v.as_str().unwrap_or("n/a").to_string();
        let gaps = v["not_expressed"].as_array().cloned().unwrap_or_default();
        self.message_scroll = 0;
        self.messages = vec![format!(
            "baseline {} derived from {}{}",
            text(&v["derived"]),
            text(&v["profile"]),
            if gaps.is_empty() {
                ": every optimization is off"
            } else {
                "; NOT switched off:"
            }
        )];
        self.messages.extend(
            gaps.iter()
                .map(|g| format!("  {}: {}", text(&g["param"]), text(&g["reason"]))),
        );
        if let Some(e) = v["reload_error"].as_str() {
            self.messages.push(format!("config reload failed: {e}"));
        }
        None
    }
}

impl App {
    /// Show F2, F3 or F4 and ask the daemon for its data.
    pub fn open_screen(&mut self, screen: Screen) -> Action {
        self.screen = screen;
        self.show_gpu_inspector = false;
        self.show_sys_inspector = false;
        self.show_help = false;
        if screen == Screen::Tuner && self.panels.tuner.wanted.is_none() {
            self.panels.tuner.wanted = Some(self.active_model.clone());
        }
        self.panels.stale = false;
        Action::Fetch(self.screen_data().unwrap_or(Fetch::Runtimes))
    }

    /// What the open screen shows, if it is one that fetches.
    pub fn screen_data(&self) -> Option<Fetch> {
        match self.screen {
            Screen::Runtime => Some(Fetch::Runtimes),
            Screen::Models => Some(Fetch::Models),
            Screen::Tuner => Some(Fetch::Tuner(self.panels.tuner.wanted.clone())),
            Screen::Overview | Screen::Processes | Screen::Logs => None,
        }
    }

    /// The request that brings the open screen up to date, once something changed.
    pub fn take_refetch(&mut self) -> Option<Fetch> {
        let what = self.screen_data().filter(|_| self.panels.stale)?;
        self.panels.stale = false;
        Some(what)
    }

    /// Fold one daemon answer into the screens.
    pub fn apply_view(&mut self, reply: ViewReply) {
        let failed = match reply {
            ViewReply::Runtimes(r) => {
                self.panels.runtimes = Some(r);
                None
            }
            ViewReply::Models(r) => {
                self.panels.models = Some(r.and_then(|v| {
                    serde_json::from_value::<Vec<ModelRow>>(v).map_err(|e| e.to_string())
                }));
                let rows = self.panels.models.as_ref().and_then(|m| m.as_ref().ok());
                let last = rows.map_or(0, |r| r.len().saturating_sub(1));
                self.panels.model_row = self.panels.model_row.min(last);
                None
            }
            ViewReply::Tuner { asked, result } => {
                if asked == self.panels.tuner.wanted {
                    self.panels.tuner.take_view(result);
                }
                None
            }
            ViewReply::Applied {
                profile,
                sent,
                result,
            } => {
                self.panels.stale = true;
                self.panels.tuner.applied(profile, sent, result)
            }
            ViewReply::Derived(r) => {
                self.panels.stale = true;
                self.panels.tuner.derived(r)
            }
        };
        if let Some(message) = failed {
            self.add_log(format!(">>> TUNER ERROR: {message}"));
        }
    }
}
