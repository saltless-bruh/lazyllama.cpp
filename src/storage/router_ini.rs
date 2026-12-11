//! Router preset INI persistence (REQ-ARCH-003/AC2): read and rewrite one `[section]` of the file.

/// Upsert `kv` into the `[section]` block of an INI string, preserving every other
/// line in that section (the `model = ` path, comments, `load-on-startup`,
/// `override-tensor`, ...) and all other sections untouched. Returns the new file
/// content, or None if the section header was not found.
fn upsert_ini_section(content: &str, section: &str, kv: &[(String, String)]) -> Option<String> {
    let header = format!("[{}]", section);
    let lines: Vec<String> = content.lines().map(|l| l.to_string()).collect();

    let start = lines.iter().position(|l| l.trim() == header)?;
    let mut end = lines.len();
    for (i, line) in lines.iter().enumerate().skip(start + 1) {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            end = i;
            break;
        }
    }

    let mut out: Vec<String> = lines[..=start].to_vec();
    let mut remaining: Vec<(String, String)> = kv.to_vec();
    for line in &lines[(start + 1)..end] {
        let trimmed = line.trim_start();
        let is_comment = trimmed.starts_with(';') || trimmed.starts_with('#');
        let key = trimmed.split('=').next().map(str::trim).unwrap_or("");
        if !is_comment
            && !key.is_empty()
            && let Some(pos) = remaining.iter().position(|(k, _)| k == key)
        {
            let (k, v) = remaining.remove(pos);
            out.push(format!("{} = {}", k, v));
            continue;
        }
        out.push(line.clone());
    }
    for (k, v) in remaining {
        out.push(format!("{} = {}", k, v));
    }
    out.extend_from_slice(&lines[end..]);
    Some(out.join("\n") + "\n")
}

/// Outcome of [`upsert_file`]; the caller turns each into its own log line.
pub enum Upsert {
    Written,
    ReadFailed,
    SectionMissing,
    WriteFailed,
}

/// Read `path`, upsert `kv` into `[section]`, and write the file back.
pub async fn upsert_file(path: &str, section: &str, kv: &[(String, String)]) -> Upsert {
    match tokio::fs::read_to_string(path).await {
        Ok(content) => match upsert_ini_section(&content, section, kv) {
            Some(updated) => {
                if tokio::fs::write(path, updated).await.is_ok() {
                    Upsert::Written
                } else {
                    Upsert::WriteFailed
                }
            }
            None => Upsert::SectionMissing,
        },
        Err(_) => Upsert::ReadFailed,
    }
}

#[cfg(test)]
mod tests {
    // tests may unwrap: a panic is the failure signal (REQ-CI-007 scopes the deny to non-test code)
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::upsert_ini_section;

    fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
    #[test]
    fn upsert_replaces_appends_and_keeps_comments_and_other_sections() {
        let ini = "[*]\nctx-size = 1\n\n[A]\nmodel = /m/a.gguf\nctx-size = 4096\n; ctx-size = 2\n# note\n\n[B]\nctx-size = 1\n";
        let got = upsert_ini_section(
            ini,
            "A",
            &kv(&[("ctx-size", "8192"), ("n-gpu-layers", "99")]),
        );
        assert_eq!(
            got.as_deref(),
            Some(
                "[*]\nctx-size = 1\n\n[A]\nmodel = /m/a.gguf\nctx-size = 8192\n; ctx-size = 2\n# note\n\nn-gpu-layers = 99\n[B]\nctx-size = 1\n"
            )
        );
    }

    /// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
    #[test]
    fn upsert_matches_keys_without_spaces_and_normalizes_the_line() {
        assert_eq!(
            upsert_ini_section("[A]\nctx-size=4096\n", "A", &kv(&[("ctx-size", "1")])).as_deref(),
            Some("[A]\nctx-size = 1\n")
        );
    }

    /// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
    #[test]
    fn upsert_in_the_last_section_appends_and_ends_with_newline() {
        assert_eq!(
            upsert_ini_section("[A]\nmodel = x", "A", &kv(&[("n-gpu-layers", "99")])).as_deref(),
            Some("[A]\nmodel = x\nn-gpu-layers = 99\n")
        );
    }

    /// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
    #[test]
    fn upsert_matches_a_header_with_surrounding_whitespace() {
        assert_eq!(
            upsert_ini_section("  [A]  \nk = 1\n", "A", &kv(&[("k", "2")])).as_deref(),
            Some("  [A]  \nk = 2\n")
        );
    }

    /// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
    #[test]
    fn upsert_missing_section_is_none() {
        assert_eq!(
            upsert_ini_section("[A]\nk = 1\n", "B", &kv(&[("k", "2")])),
            None
        );
    }

    /// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
    #[test]
    fn upsert_stops_at_the_next_section_when_several_follow() {
        let ini = "[A]\nk = 1\n[B]\nn = 2\n[C]\nn = 3\n";
        assert_eq!(
            upsert_ini_section(ini, "A", &kv(&[("n", "7")])).as_deref(),
            Some("[A]\nk = 1\nn = 7\n[B]\nn = 2\n[C]\nn = 3\n")
        );
        assert_eq!(
            upsert_ini_section(ini, "B", &kv(&[("n", "7")])).as_deref(),
            Some("[A]\nk = 1\n[B]\nn = 7\n[C]\nn = 3\n")
        );
    }
}
