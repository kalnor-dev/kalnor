//! Canonical `.env` parser, formatter, updater, and fail-closed file reader.
//!
//! Symlinks and non-regular files are rejected by [`read_env_file`]. Values
//! containing whitespace or shell-significant characters (`"`, `'`, `\`, `#`, `$`)
//! are double-quoted and escaped for lossless round-tripping.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// Parses `.env` text (`KEY=VALUE`, optional `export ` prefix, blank lines,
/// `#` comments, single-quoted literal values, and double-quoted values with
/// `\\` and `\"` unescaping).
#[must_use]
pub fn parse_env(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let line = trimmed.strip_prefix("export ").unwrap_or(trimmed);
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (name, raw_val) = line.split_once('=')?;
            let val = raw_val.trim();
            let decoded = if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
                unescape_double_quoted(&val[1..val.len() - 1])
            } else if val.len() >= 2 && val.starts_with('\'') && val.ends_with('\'') {
                val[1..val.len() - 1].to_owned()
            } else {
                val.to_owned()
            };
            Some((name.trim().to_owned(), decoded))
        })
        .collect()
}

/// Reads a regular `.env` file as UTF-8 text, rejecting symlinks and non-regular
/// files fail-closed.
///
/// # Errors
///
/// Returns an `std::io::Error` with [`std::io::ErrorKind::InvalidInput`] if
/// `path` is a symlink or non-regular file, or any I/O error other than
/// [`std::io::ErrorKind::NotFound`] (which returns `Ok(None)`).
pub fn read_env_text(path: &Path) -> std::io::Result<Option<String>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "target is a symlink or not a regular file",
        ));
    }
    fs::read_to_string(path).map(Some)
}

/// Reads and parses a regular `.env` file.
///
/// Rejects symlinks and non-regular files fail-closed by returning an empty map.
#[must_use]
pub fn read_env_file(path: &Path) -> BTreeMap<String, String> {
    match read_env_text(path) {
        Ok(Some(text)) => parse_env(&text),
        Ok(None) | Err(_) => BTreeMap::new(),
    }
}

/// Formats a single `NAME=VALUE` line, quoting and escaping `value` when it
/// contains whitespace or any of `"`, `'`, `\`, `#`, or `$`.
#[must_use]
pub fn format_env_line(name: &str, value: &str) -> String {
    let needs_quotes = value
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | '#' | '$'));
    if !needs_quotes {
        return format!("{name}={value}");
    }
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("{name}=\"{escaped}\"")
}

/// Replaces the first occurrence of `name` (with or without `export `) in
/// `existing`, removes duplicate definitions of `name`, preserves comments and
/// unrelated lines, appends `name` if absent, and terminates with `\n`.
#[must_use]
pub fn upsert_env_text(existing: &str, name: &str, value: &str) -> String {
    let new_line = format_env_line(name, value);
    let mut lines = Vec::new();
    let mut replaced = false;
    for line in existing.lines() {
        let trimmed = line.trim();
        let without_export = trimmed
            .strip_prefix("export ")
            .map(str::trim_start)
            .unwrap_or(trimmed);
        let matches_key = !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && without_export
                .split_once('=')
                .is_some_and(|(k, _)| k.trim() == name);
        if matches_key {
            if !replaced {
                lines.push(new_line.clone());
                replaced = true;
            }
        } else {
            lines.push(line.to_owned());
        }
    }
    if !replaced {
        lines.push(new_line);
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Removes all definitions of `name` (with or without an `export ` prefix)
/// from `existing`, preserving comments, blank lines, and unrelated entries.
#[must_use]
pub fn remove_env_key(existing: &str, name: &str) -> String {
    let mut lines = Vec::new();
    for line in existing.lines() {
        let trimmed = line.trim();
        let without_export = trimmed
            .strip_prefix("export ")
            .map(str::trim_start)
            .unwrap_or(trimmed);
        let matches_key = !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && without_export
                .split_once('=')
                .is_some_and(|(k, _)| k.trim() == name);
        if !matches_key {
            lines.push(line.to_owned());
        }
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn unescape_double_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_special_and_unicode_values() {
        let cases = [
            ("SIMPLE", "abc123"),
            ("EMPTY", ""),
            ("SPACE", "hello world"),
            ("TAB", "a\tb"),
            ("QUOTE", r#"a"b"c"#),
            ("SINGLE", "it's ok"),
            ("SLASH", r"a\b\c"),
            ("HASH", "tok#123"),
            ("DOLLAR", "p$ssword"),
            ("UNICODE", "über-schlüssel-🔑"),
            ("COMBO", r#"a "b" \ $c #d"#),
        ];
        for (k, v) in cases {
            let line = format_env_line(k, v);
            let parsed = parse_env(&line);
            assert_eq!(parsed.get(k).map(String::as_str), Some(v), "line={line}");
        }
    }

    #[test]
    fn parse_export_comments_and_single_quotes() {
        let input = "\n# comment\nexport FOO='raw\\$val'\nBAR = \"a\\\"b\\\\c\"\n";
        let map = parse_env(input);
        assert_eq!(map.get("FOO").map(String::as_str), Some(r"raw\$val"));
        assert_eq!(map.get("BAR").map(String::as_str), Some(r#"a"b\c"#));
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn upsert_replaces_deduplicates_and_appends() {
        let initial = "# header\nexport A=1\nB=2\nA=old_dup\n";
        let updated = upsert_env_text(initial, "A", "new value");
        assert_eq!(updated, "# header\nA=\"new value\"\nB=2\n");

        let appended = upsert_env_text(&updated, "C", "3");
        assert_eq!(appended, "# header\nA=\"new value\"\nB=2\nC=3\n");
    }

    #[test]
    fn read_env_file_reads_regular_and_rejects_missing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.env");
        assert!(read_env_file(&missing).is_empty());

        let file = dir.path().join("keys.env");
        fs::write(&file, format_env_line("KEY", "val #1")).unwrap();
        let map = read_env_file(&file);
        assert_eq!(map.get("KEY").map(String::as_str), Some("val #1"));
    }

    #[cfg(unix)]
    #[test]
    fn read_env_file_rejects_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real.env");
        let link = dir.path().join("link.env");
        fs::write(&target, "SECRET=do-not-read\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_env_file(&link).is_empty());
        assert_eq!(
            read_env_text(&link).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn read_env_text_and_remove_env_key() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.env");
        assert!(read_env_text(&missing).unwrap().is_none());

        let file = dir.path().join("keys.env");
        let initial = "# comment\nexport A=1\nB=2\nA=dup\n";
        fs::write(&file, initial).unwrap();
        assert_eq!(read_env_text(&file).unwrap().as_deref(), Some(initial));

        assert_eq!(remove_env_key(initial, "A"), "# comment\nB=2\n");
        assert_eq!(remove_env_key(initial, "MISSING"), initial);
        assert_eq!(remove_env_key("A=1\n", "A"), "");
    }
}
