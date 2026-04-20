//! Annotation-driven diff view.
//!
//! When `--annotation-file=<path>` is supplied, delta groups and reorders the input diff
//! according to a JSON annotation file. Each section has prose ("description",
//! rendered as markdown) and a list of files; files appearing in the diff but not listed
//! in any section fall through to a final "Other changes" group. The annotation format
//! is producer-agnostic — LLMs, code-review bots, CI summaries, and hand-curated
//! walkthroughs can all emit the same schema.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, Cursor, Write};
use std::path::Path;

use ansi_term::Colour;
use bytelines::ByteLinesReader;
use serde::Deserialize;
use termimad::MadSkin;

use crate::config::Config;
use crate::delta::delta;
use crate::handlers::diff_header::get_repeated_file_path_from_diff_line;

#[derive(Debug, Deserialize)]
pub struct Annotations {
    pub sections: Vec<Section>,
}

#[derive(Debug, Deserialize)]
pub struct Section {
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub files: Vec<SectionFile>,
}

#[derive(Debug, Deserialize)]
pub struct SectionFile {
    pub path: String,
    #[serde(default)]
    pub note: Option<String>,
}

struct FileChunk {
    key: String,
    bytes: Vec<u8>,
}

pub fn run<R: BufRead>(
    mut input: R,
    writer: &mut dyn Write,
    config: &Config,
    annotation_path: &Path,
) -> std::io::Result<()> {
    let annotations = load_annotations(annotation_path)?;

    let mut buf = Vec::new();
    input.read_to_end(&mut buf)?;
    let (prelude, chunks) = split_input(&buf);

    if !prelude.is_empty() {
        let cursor = Cursor::new(prelude);
        delta(cursor.byte_lines(), writer, config)?;
    }

    let mut by_path: HashMap<String, FileChunk> = HashMap::new();
    let mut original_order: Vec<String> = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        original_order.push(chunk.key.clone());
        by_path.insert(chunk.key.clone(), chunk);
    }

    let skin = build_skin(config);
    let mut consumed: std::collections::HashSet<String> = std::collections::HashSet::new();

    for (idx, section) in annotations.sections.iter().enumerate() {
        render_section_header(
            writer,
            config,
            &skin,
            Some(idx + 1),
            &section.title,
            &section.description,
        )?;
        for file in &section.files {
            let key = normalize_path(&file.path);
            match by_path.get(&key) {
                Some(chunk) => {
                    if let Some(note) = &file.note {
                        render_file_note(writer, note)?;
                    }
                    let cursor = Cursor::new(&chunk.bytes);
                    delta(cursor.byte_lines(), writer, config)?;
                    consumed.insert(key);
                }
                None => warn_missing(writer, &file.path)?,
            }
        }
    }

    let leftovers: Vec<&String> = original_order
        .iter()
        .filter(|k| !consumed.contains(*k))
        .collect();
    if !leftovers.is_empty() {
        render_section_header(
            writer,
            config,
            &skin,
            None,
            "Other changes",
            "Files in the diff that were not referenced by any annotation section.",
        )?;
        for key in leftovers {
            if let Some(chunk) = by_path.get(key) {
                let cursor = Cursor::new(&chunk.bytes);
                delta(cursor.byte_lines(), writer, config)?;
            }
        }
    }

    Ok(())
}

fn load_annotations(path: &Path) -> std::io::Result<Annotations> {
    let raw = fs::read_to_string(path).map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!("failed to read annotation file {}: {e}", path.display()),
        )
    })?;
    serde_json::from_str(&raw).map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "failed to parse annotation file {} as JSON: {e}",
                path.display()
            ),
        )
    })
}

/// Split raw diff bytes into a prelude (commit metadata before the first `diff --git`) and a
/// vector of per-file chunks. Each chunk's `key` is the normalized post-rename (b/) path.
fn split_input(buf: &[u8]) -> (Vec<u8>, Vec<FileChunk>) {
    const MARKER: &[u8] = b"diff --git ";

    let mut line_starts: Vec<usize> = vec![0];
    for (i, b) in buf.iter().enumerate() {
        if *b == b'\n' && i + 1 < buf.len() {
            line_starts.push(i + 1);
        }
    }

    let mut chunk_starts: Vec<usize> = Vec::new();
    for &start in &line_starts {
        if buf[start..].starts_with(MARKER) {
            chunk_starts.push(start);
        }
    }

    if chunk_starts.is_empty() {
        return (buf.to_vec(), Vec::new());
    }

    let prelude = buf[..chunk_starts[0]].to_vec();

    let mut chunks = Vec::with_capacity(chunk_starts.len());
    for (i, &start) in chunk_starts.iter().enumerate() {
        let end = chunk_starts.get(i + 1).copied().unwrap_or(buf.len());
        let bytes = buf[start..end].to_vec();
        let header_line = first_line_str(&bytes);
        let key = extract_key(header_line);
        chunks.push(FileChunk { key, bytes });
    }
    (prelude, chunks)
}

fn first_line_str(bytes: &[u8]) -> &str {
    let end = bytes
        .iter()
        .position(|b| *b == b'\n')
        .unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).unwrap_or("")
}

/// Extract the post-rename (b/) path from a `diff --git ...` header line.
///
/// Falls back to the only-path case (file unchanged on rename detection) and finally to the
/// raw text if neither parse succeeds.
fn extract_key(diff_git_line: &str) -> String {
    if let Some(p) = get_repeated_file_path_from_diff_line(diff_git_line) {
        return p;
    }
    if let Some(rest) = diff_git_line.strip_prefix("diff --git ") {
        if let Some(b_path) = take_b_path(rest) {
            return normalize_path(&b_path);
        }
    }
    diff_git_line.to_string()
}

/// Given the portion after `diff --git ` (e.g. `a/foo b/bar` or `"a/x y" "b/x y"`), return the
/// b/ path with quotes stripped.
fn take_b_path(rest: &str) -> Option<String> {
    let trimmed = rest.trim_end_matches(['\r', '\n']);
    if let Some(rest) = trimmed.strip_prefix('"') {
        // Quoted paths: "a/..." "b/..."
        let close = rest.find("\" \"")?;
        let b_with_close = &rest[close + 3..];
        let end = b_with_close.rfind('"')?;
        return Some(b_with_close[..end].to_string());
    }
    // Unquoted: split into halves on whitespace, take the second
    let mid = trimmed.len() / 2;
    let bytes = trimmed.as_bytes();
    if mid > 0 && mid < bytes.len() && bytes[mid] == b' ' {
        return Some(trimmed[mid + 1..].to_string());
    }
    // Fallback: split on " b/"
    if let Some(idx) = trimmed.find(" b/") {
        return Some(trimmed[idx + 1..].to_string());
    }
    None
}

/// Strip leading `a/` or `b/` and unwrap surrounding quotes. The result is what we use as the
/// lookup key against the JSON's `path` field.
pub fn normalize_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let unquoted = if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    if let Some(rest) = unquoted.strip_prefix("a/") {
        return rest.to_string();
    }
    if let Some(rest) = unquoted.strip_prefix("b/") {
        return rest.to_string();
    }
    unquoted.to_string()
}

fn build_skin(_config: &Config) -> MadSkin {
    // Default termimad skin works on both light and dark terminals; we leave palette-tuning to
    // a future iteration so we don't fight with delta's existing color theme.
    MadSkin::default()
}

fn render_section_header(
    writer: &mut dyn Write,
    config: &Config,
    skin: &MadSkin,
    number: Option<usize>,
    title: &str,
    description: &str,
) -> std::io::Result<()> {
    let width = section_width(config);
    let rule: String = "━".repeat(width);
    let label = match number {
        Some(n) => format!("§ {n}  {title}"),
        None => format!("§ {title}"),
    };

    let rule_style = config.hunk_header_style.ansi_term_style;
    let title_style = config.file_style.ansi_term_style.bold();

    writeln!(writer)?;
    writeln!(writer, "{}", rule_style.paint(&rule))?;
    writeln!(writer, "{}", title_style.paint(&label))?;
    writeln!(writer, "{}", rule_style.paint(&rule))?;
    if !description.is_empty() {
        writeln!(writer)?;
        let body = termimad::FmtText::from(skin, description, Some(width));
        write!(writer, "{body}")?;
    }
    writeln!(writer)?;
    Ok(())
}

fn render_file_note(writer: &mut dyn Write, note: &str) -> std::io::Result<()> {
    let dim = ansi_term::Style::new().dimmed();
    writeln!(writer, "{}", dim.paint(format!("    ▸ {note}")))?;
    Ok(())
}

fn warn_missing(writer: &mut dyn Write, path: &str) -> std::io::Result<()> {
    let style = Colour::Yellow.dimmed();
    writeln!(
        writer,
        "{}",
        style.paint(format!(
            "    ⚠ {path} — listed in annotation but not found in diff"
        ))
    )?;
    Ok(())
}

fn section_width(config: &Config) -> usize {
    let w = config.available_terminal_width;
    if w == 0 {
        80
    } else {
        w
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_a_and_b_prefixes() {
        assert_eq!(normalize_path("a/src/foo.rs"), "src/foo.rs");
        assert_eq!(normalize_path("b/src/foo.rs"), "src/foo.rs");
        assert_eq!(normalize_path("src/foo.rs"), "src/foo.rs");
    }

    #[test]
    fn normalizes_quoted_paths() {
        assert_eq!(normalize_path("\"a/x y.rs\""), "x y.rs");
    }

    #[test]
    fn extracts_key_from_simple_header() {
        assert_eq!(
            extract_key("diff --git a/src/foo.rs b/src/foo.rs"),
            "src/foo.rs"
        );
    }

    #[test]
    fn extracts_key_from_rename_header() {
        assert_eq!(
            extract_key("diff --git a/old/path.rs b/new/path.rs"),
            "new/path.rs"
        );
    }

    #[test]
    fn extracts_key_from_quoted_header() {
        assert_eq!(
            extract_key("diff --git \"a/x y.rs\" \"b/x y.rs\""),
            "x y.rs"
        );
    }

    #[test]
    fn split_input_separates_prelude_and_chunks() {
        let input = b"commit abc\nAuthor: x\n\ndiff --git a/foo b/foo\nindex 1..2\n--- a/foo\n+++ b/foo\n@@ -1 +1 @@\n-a\n+b\ndiff --git a/bar b/bar\nindex 3..4\n--- a/bar\n+++ b/bar\n@@ -1 +1 @@\n-c\n+d\n";
        let (prelude, chunks) = split_input(input);
        assert_eq!(
            std::str::from_utf8(&prelude).unwrap(),
            "commit abc\nAuthor: x\n\n"
        );
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].key, "foo");
        assert_eq!(chunks[1].key, "bar");
    }

    #[test]
    fn split_input_with_no_prelude() {
        let input = b"diff --git a/foo b/foo\n--- a/foo\n+++ b/foo\n@@ -1 +1 @@\n-a\n+b\n";
        let (prelude, chunks) = split_input(input);
        assert!(prelude.is_empty());
        assert_eq!(chunks.len(), 1);
    }
}
