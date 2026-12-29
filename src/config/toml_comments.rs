//! The comments of a TOML text, and the rule that an edit of one runtime table loses none of
//! them (REQ-CFG-012/AC2): what the editor dropped goes back under the table's header.

/// Every comment with its line number. A `#` inside a string is not one.
pub(super) fn comments(text: &str) -> Vec<(usize, &str)> {
    let (b, mut out) = (text.as_bytes(), Vec::new());
    let (mut i, mut line) = (0, 1);
    while i < b.len() {
        match b[i] {
            b'\n' => line += 1,
            b'#' => {
                let end = text[i..].find('\n').map_or(b.len(), |n| i + n);
                out.push((line, text[i..end].trim_end()));
                i = end;
                continue;
            }
            quote @ (b'"' | b'\'') => {
                let long = b[i..].starts_with(&[quote; 3]);
                let width = if long { 3 } else { 1 };
                i += width;
                while i < b.len() && !b[i..].starts_with(&[quote; 3][..width]) {
                    if quote == b'"' && b[i] == b'\\' {
                        i += 1;
                    }
                    line += usize::from(b.get(i) == Some(&b'\n'));
                    i += 1;
                }
                // a long string may end in one or two quotes of its own
                while long && b.get(i + 3) == Some(&quote) {
                    i += 1;
                }
                i += width;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    out
}

fn is_header(line: &str, target: &str) -> bool {
    let code = line.split('#').next().unwrap_or_default();
    let bare: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '"' && *c != '\'')
        .collect();
    bare == format!("[runtimes.{target}]")
}

/// `new` with every comment of `old` in it. `Err` is the line of `old` whose comment has no
/// place to go: the target has no `[runtimes.<target>]` header.
pub(super) fn keep_all(old: &str, new: &str, target: &str) -> Result<String, usize> {
    let mut there: Vec<&str> = comments(new).into_iter().map(|(_, c)| c).collect();
    let lost: Vec<(usize, &str)> = comments(old)
        .into_iter()
        .filter(|(_, c)| match there.iter().position(|t| t == c) {
            Some(at) => {
                there.swap_remove(at);
                false
            }
            None => true,
        })
        .collect();
    let Some(&(first, _)) = lost.first() else {
        return Ok(new.to_string());
    };
    let mut out = String::with_capacity(new.len());
    let mut placed = false;
    for line in new.split_inclusive('\n') {
        out.push_str(line);
        if !placed && is_header(line, target) {
            if !line.ends_with('\n') {
                out.push('\n');
            }
            for (_, c) in &lost {
                out.push_str(c);
                out.push('\n');
            }
            placed = true;
        }
    }
    if placed { Ok(out) } else { Err(first) }
}

#[cfg(test)]
mod tests {
    use super::comments;

    /// Verifies: REQ-CFG-012/AC2
    #[test]
    fn a_hash_inside_a_string_is_no_comment() {
        let text = "a = \"#x \\\" #y\" # one\nb = '#z'\nc = \"\"\"\n# no\n\"\"\"\"\n# two\n";
        assert_eq!(comments(text), [(1, "# one"), (6, "# two")]);
    }
}
