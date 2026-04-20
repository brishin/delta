#[cfg(test)]
mod tests {
    use std::io::BufReader;
    use std::path::PathBuf;

    use crate::ansi::strip_ansi_codes;
    use crate::annotate;
    use crate::tests::integration_test_utils::make_config_from_args;

    fn write_tmp(name: &str, contents: &str) -> PathBuf {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("delta-annotate-{}-{}.json", name, std::process::id()));
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn run(input: &str, json_path: &PathBuf) -> String {
        let config = make_config_from_args(&["--paging", "never", "--width", "80"]);
        let mut out: Vec<u8> = Vec::new();
        annotate::run(BufReader::new(input.as_bytes()), &mut out, &config, json_path).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn position_of(haystack: &str, needle: &str) -> usize {
        strip_ansi_codes(haystack)
            .find(needle)
            .unwrap_or_else(|| panic!("expected to find {:?} in output", needle))
    }

    const TWO_FILE_DIFF: &str = "\
diff --git a/src/foo.rs b/src/foo.rs
index 1..2 100644
--- a/src/foo.rs
+++ b/src/foo.rs
@@ -1 +1 @@
-old
+new
diff --git a/src/bar.rs b/src/bar.rs
index 3..4 100644
--- a/src/bar.rs
+++ b/src/bar.rs
@@ -1 +1 @@
-old
+new
";

    #[test]
    fn happy_path_reorders_files_by_section_order() {
        // Sections list bar before foo — output should mirror section order, not raw diff order.
        let json = write_tmp(
            "happy",
            r#"{
                "sections": [
                    { "title": "Bar first", "description": "", "files": [{"path": "src/bar.rs"}] },
                    { "title": "Foo second", "description": "", "files": [{"path": "src/foo.rs"}] }
                ]
            }"#,
        );
        let out = run(TWO_FILE_DIFF, &json);
        let bar_pos = position_of(&out, "src/bar.rs");
        let foo_pos = position_of(&out, "src/foo.rs");
        assert!(bar_pos < foo_pos, "bar should appear before foo:\n{}", out);
        let bar_section = position_of(&out, "Bar first");
        let foo_section = position_of(&out, "Foo second");
        assert!(bar_section < bar_pos);
        assert!(bar_pos < foo_section);
        assert!(foo_section < foo_pos);
    }

    #[test]
    fn file_in_diff_not_in_any_section_falls_to_other_changes() {
        let json = write_tmp(
            "leftover",
            r#"{
                "sections": [
                    { "title": "Just foo", "description": "", "files": [{"path": "src/foo.rs"}] }
                ]
            }"#,
        );
        let out = run(TWO_FILE_DIFF, &json);
        let other = position_of(&out, "Other changes");
        let bar = position_of(&out, "src/bar.rs");
        assert!(other < bar, "bar should appear under Other changes:\n{}", out);
    }

    #[test]
    fn file_in_section_not_in_diff_prints_warning() {
        let json = write_tmp(
            "missing",
            r#"{
                "sections": [
                    {
                        "title": "Has missing",
                        "description": "",
                        "files": [
                            {"path": "src/foo.rs"},
                            {"path": "src/missing.rs"}
                        ]
                    }
                ]
            }"#,
        );
        let out = run(TWO_FILE_DIFF, &json);
        let stripped = strip_ansi_codes(&out);
        assert!(
            stripped.contains("src/missing.rs"),
            "warning should mention missing file:\n{}",
            stripped
        );
        assert!(
            stripped.contains("not found in diff"),
            "warning should explain reason:\n{}",
            stripped
        );
    }

    #[test]
    fn rename_header_keys_off_post_rename_path() {
        let diff = "\
diff --git a/src/old.rs b/src/new.rs
similarity index 100%
rename from src/old.rs
rename to src/new.rs
";
        let json = write_tmp(
            "rename",
            r#"{
                "sections": [
                    { "title": "Renamed", "description": "", "files": [{"path": "src/new.rs"}] }
                ]
            }"#,
        );
        let out = run(diff, &json);
        let stripped = strip_ansi_codes(&out);
        assert!(
            !stripped.contains("Other changes"),
            "renamed file should match the b/ path, not fall to Other changes:\n{}",
            stripped
        );
    }

    #[test]
    fn note_field_is_rendered_above_file_diff() {
        let json = write_tmp(
            "note",
            r#"{
                "sections": [
                    {
                        "title": "Annotated",
                        "description": "",
                        "files": [{"path": "src/foo.rs", "note": "swap printed string"}]
                    }
                ]
            }"#,
        );
        let out = run(TWO_FILE_DIFF, &json);
        let stripped = strip_ansi_codes(&out);
        let note_pos = stripped
            .find("swap printed string")
            .expect("note text should appear");
        let file_pos = stripped
            .find("src/foo.rs")
            .expect("file path should appear");
        assert!(note_pos < file_pos);
    }

    #[test]
    fn markdown_description_renders_bold_and_code_spans() {
        let json = write_tmp(
            "markdown",
            r#"{
                "sections": [
                    {
                        "title": "Markdown test",
                        "description": "This is **important** and uses `code`.",
                        "files": [{"path": "src/foo.rs"}]
                    }
                ]
            }"#,
        );
        let out = run(TWO_FILE_DIFF, &json);
        let stripped = strip_ansi_codes(&out);
        assert!(
            !stripped.contains("**important**"),
            "raw markdown bold delimiters should not leak to output:\n{}",
            stripped
        );
        assert!(
            stripped.contains("important"),
            "bold word body should still appear:\n{}",
            stripped
        );
        assert!(
            stripped.contains("code"),
            "code span body should still appear:\n{}",
            stripped
        );
    }

    #[test]
    fn sections_are_numbered_and_other_changes_is_not() {
        let json = write_tmp(
            "numbering",
            r#"{
                "sections": [
                    { "title": "First", "description": "", "files": [{"path": "src/foo.rs"}] },
                    { "title": "Second", "description": "", "files": [{"path": "src/bar.rs"}] }
                ]
            }"#,
        );
        let diff = "\
diff --git a/src/foo.rs b/src/foo.rs
index 1..2 100644
--- a/src/foo.rs
+++ b/src/foo.rs
@@ -1 +1 @@
-old
+new
diff --git a/src/bar.rs b/src/bar.rs
index 3..4 100644
--- a/src/bar.rs
+++ b/src/bar.rs
@@ -1 +1 @@
-old
+new
diff --git a/src/baz.rs b/src/baz.rs
index 5..6 100644
--- a/src/baz.rs
+++ b/src/baz.rs
@@ -1 +1 @@
-old
+new
";
        let out = run(diff, &json);
        let stripped = strip_ansi_codes(&out);
        assert!(stripped.contains("§ 1  First"), "want numbered first section:\n{}", stripped);
        assert!(stripped.contains("§ 2  Second"), "want numbered second section:\n{}", stripped);
        assert!(
            !stripped.contains("§ 3"),
            "Other changes should not get a section number:\n{}",
            stripped
        );
        assert!(stripped.contains("Other changes"));
    }

    #[test]
    fn annotation_file_auto_enables_navigate_with_section_regex() {
        let path = write_tmp("nav", r#"{ "sections": [] }"#);
        let path_str = path.to_str().unwrap();
        let config = make_config_from_args(&["--annotation-file", path_str]);
        assert!(
            config.navigate,
            "annotation-file should auto-enable navigate"
        );
        assert_eq!(
            config.navigate_regex.as_deref(),
            Some("^§"),
            "navigate regex should jump between section headers only"
        );
    }

    #[test]
    fn section_title_lines_match_navigate_regex_and_file_lines_do_not() {
        let json = write_tmp(
            "regex-match",
            r#"{
                "sections": [
                    { "title": "First", "description": "", "files": [{"path": "src/foo.rs"}] },
                    { "title": "Second", "description": "", "files": [{"path": "src/bar.rs"}] }
                ]
            }"#,
        );
        let out = run(TWO_FILE_DIFF, &json);
        let stripped = strip_ansi_codes(&out);
        let re = regex::Regex::new("^§").unwrap();
        let mut section_hits = 0;
        for line in stripped.lines() {
            if re.is_match(line) {
                section_hits += 1;
                assert!(
                    line.starts_with("§ "),
                    "regex matched a non-section line: {:?}",
                    line
                );
            }
        }
        assert_eq!(
            section_hits, 2,
            "expected 2 section header matches (First, Second), got {}:\n{}",
            section_hits, stripped
        );
        for line in stripped.lines() {
            if line.contains("src/foo.rs") || line.contains("src/bar.rs") {
                assert!(
                    !re.is_match(line),
                    "file header line should not match section navigate regex: {:?}",
                    line
                );
            }
        }
    }

    #[test]
    fn malformed_json_is_a_clear_error() {
        let path = write_tmp("malformed", "{ not valid json");
        let config = make_config_from_args(&["--paging", "never", "--width", "80"]);
        let mut out: Vec<u8> = Vec::new();
        let err = annotate::run(
            BufReader::new(TWO_FILE_DIFF.as_bytes()),
            &mut out,
            &config,
            &path,
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("annotation file") && msg.contains("JSON"),
            "error should call out the annotation file and JSON parsing: {}",
            msg
        );
    }
}
