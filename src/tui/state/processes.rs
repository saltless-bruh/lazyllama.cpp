//! Process-row methods of `App`: cursor movement and PID-stable selection.
use super::{App, ProcPane};
use crate::process::{self, ProcessInfo};
use ratatui::widgets::ListState;
use std::collections::HashMap;

impl App {
    /// Replace the process rows from one poll and keep the list cursors inside them.
    pub fn set_processes(&mut self, processes: &[ProcessInfo], users: HashMap<u32, String>) {
        if !users.is_empty() {
            self.users = users;
        }
        self.gpu_processes = process::gpu_rows(processes);
        self.sys_processes = process::ram_rows(processes);
        refind(
            &mut self.gpu_proc_state,
            &mut self.gpu_selected_pid,
            &self.gpu_processes,
        );
        refind(
            &mut self.sys_proc_state,
            &mut self.sys_selected_pid,
            &self.sys_processes,
        );
    }

    /// Move a process-list cursor (wrapping) and remember which PID it now rests on.
    pub fn move_proc_cursor(&mut self, pane: ProcPane, forward: bool) {
        let (state, pid, rows) = match pane {
            ProcPane::Gpu => (
                &mut self.gpu_proc_state,
                &mut self.gpu_selected_pid,
                &self.gpu_processes,
            ),
            ProcPane::Sys => (
                &mut self.sys_proc_state,
                &mut self.sys_selected_pid,
                &self.sys_processes,
            ),
        };
        let last = rows.len().saturating_sub(1);
        let next = match state.selected() {
            Some(i) if forward => {
                if i >= last {
                    0
                } else {
                    i + 1
                }
            }
            Some(0) => last,
            Some(i) => i - 1,
            None => 0,
        };
        *pid = rows.get(next).map(|r| r.pid);
        state.select(pid.map(|_| next));
    }

    /// The current row of the PID the operator selected; `None` when nothing is selected or the
    /// PID has left the list.
    pub fn selected_proc(&self, pane: ProcPane) -> Option<&ProcessInfo> {
        let (pid, rows) = match pane {
            ProcPane::Gpu => (self.gpu_selected_pid?, &self.gpu_processes),
            ProcPane::Sys => (self.sys_selected_pid?, &self.sys_processes),
        };
        rows.iter().find(|r| r.pid == pid)
    }
}

/// After a poll, move the cursor to where the selected PID now sits. A PID that vanished clears
/// the selection instead of landing on whichever row took its index.
fn refind(state: &mut ListState, selected: &mut Option<u32>, rows: &[ProcessInfo]) {
    let Some(pid) = *selected else {
        state.select(None);
        return;
    };
    match rows.iter().position(|r| r.pid == pid) {
        Some(i) => state.select(Some(i)),
        None => {
            *selected = None;
            state.select(None);
        }
    }
}
