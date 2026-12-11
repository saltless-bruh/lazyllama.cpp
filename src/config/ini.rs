//! The router preset INI (`[*]` globals and one section per model), parsed strictly: a line the
//! router would read differently from us is an error that names it (INV-10), never skipped.
use super::validation::ConfigError;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IniKey {
    pub key: String,
    pub value: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IniSection {
    pub name: String,
    pub line: usize,
    pub keys: Vec<IniKey>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Ini {
    /// The `[*]` section.
    pub globals: Vec<IniKey>,
    pub sections: Vec<IniSection>,
}

pub(crate) fn ini_error(
    file: &Path,
    line: usize,
    key: &str,
    expected: &str,
    found: impl Into<String>,
) -> ConfigError {
    ConfigError {
        file: file.to_path_buf(),
        line: Some(line),
        col: Some(1),
        key: key.into(),
        expected: expected.into(),
        found: found.into(),
        hint: None,
    }
}

/// A value ends at ` ;` or a tab and `;`: the trailing-comment form the operator's file uses.
fn strip_comment(v: &str) -> &str {
    let cut = [" ;", "\t;"].iter().filter_map(|m| v.find(m)).min();
    cut.map_or(v, |i| &v[..i]).trim()
}

/// A `[name]` line: opens `[*]` or a new section and says where the next keys go.
fn header(
    ini: &mut Ini,
    seen_globals: &mut Option<usize>,
    rest: &str,
    line: &str,
    line_no: usize,
    file: &Path,
) -> Result<Option<usize>, ConfigError> {
    let name = rest
        .strip_suffix(']')
        .map(str::trim)
        .filter(|n| !n.is_empty());
    let Some(name) = name else {
        return Err(ini_error(
            file,
            line_no,
            line,
            "a section header like [name]",
            format!("{line:?}"),
        ));
    };
    if name == "*" {
        if let Some(first) = *seen_globals {
            return Err(ini_error(
                file,
                line_no,
                "*",
                "one [*] section",
                format!("a second [*] (first at line {first})"),
            ));
        }
        *seen_globals = Some(line_no);
        return Ok(None);
    }
    if let Some(first) = ini.sections.iter().find(|s| s.name == name) {
        return Err(ini_error(
            file,
            line_no,
            name,
            "each section once",
            format!("[{name}] again (first at line {})", first.line),
        ));
    }
    ini.sections.push(IniSection {
        name: name.to_string(),
        line: line_no,
        keys: Vec::new(),
    });
    Ok(Some(ini.sections.len() - 1))
}

pub(crate) fn parse(text: &str, file: &Path) -> Result<Ini, ConfigError> {
    let mut ini = Ini::default();
    // `None`: before any header. `Some(None)`: in `[*]`. `Some(Some(i))`: in section `i`.
    let mut current: Option<Option<usize>> = None;
    let mut seen_globals: Option<usize> = None;
    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            current = Some(header(
                &mut ini,
                &mut seen_globals,
                rest,
                line,
                line_no,
                file,
            )?);
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(ini_error(
                file,
                line_no,
                line,
                "`key = value`",
                format!("{line:?}"),
            ));
        };
        let key = k.trim();
        if key.is_empty() || key.starts_with('-') || key.contains(char::is_whitespace) {
            return Err(ini_error(
                file,
                line_no,
                key,
                "a key without spaces and without a leading dash",
                format!("{key:?}"),
            ));
        }
        let entry = IniKey {
            key: key.to_string(),
            value: strip_comment(v).to_string(),
            line: line_no,
        };
        let keys = match current {
            None => {
                return Err(ini_error(
                    file,
                    line_no,
                    key,
                    "a [section] header before the first key",
                    format!("{line:?}"),
                ));
            }
            Some(None) => &mut ini.globals,
            Some(Some(i)) => &mut ini.sections[i].keys,
        };
        if let Some(first) = keys.iter().find(|e| e.key == entry.key) {
            return Err(ini_error(
                file,
                line_no,
                key,
                "each key once per section",
                format!("`{key}` again (first at line {})", first.line),
            ));
        }
        keys.push(entry);
    }
    Ok(ini)
}
