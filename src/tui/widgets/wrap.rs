//! Text broken into lines by the screen that shows it, so that a screen knows how many rows it
//! has and can scroll to a bound (the widget's own wrapping does not tell).

/// `text` in lines of at most `width` characters, broken at a space where one is in reach.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rest: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    while rest.len() > width {
        let space = rest[..=width].iter().rposition(|c| *c == ' ');
        let at = space.filter(|i| *i > width / 4).unwrap_or(width);
        out.push(rest[..at].iter().collect());
        let skip = usize::from(rest.get(at) == Some(&' '));
        rest.drain(..at + skip);
    }
    out.push(rest.into_iter().collect());
    out
}

/// `text` in at most `width` characters; a cut is marked.
pub fn fit(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let kept: String = text.chars().take(width.saturating_sub(3)).collect();
    format!("{kept}...")
}
