//! Popup geometry.

use ratatui::layout::{Constraint, Direction, Layout, Rect};

/// Helper to construct a perfectly centered rectangle with absolute width and height
pub fn centered_rect_absolute(fixed_x: u16, fixed_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(r.height.saturating_sub(fixed_y) / 2),
            Constraint::Length(fixed_y),
            Constraint::Min(0),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(r.width.saturating_sub(fixed_x) / 2),
            Constraint::Length(fixed_x),
            Constraint::Min(0),
        ])
        .split(popup_layout[1])[1]
}
