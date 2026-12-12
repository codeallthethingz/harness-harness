//! The text Harness gives its agents lives in `prompts/` in this repository, one markdown file per prompt, compiled in
//! with `include_str!`; prompts/README.md lists which files make up each agent's prompt. No Tauri.

/// A prompt file's text as an agent gets it: without a header comment at the top (from `<!--` on the first line to
/// the first `-->` that ends a line, for notes to the reader), and without the one newline every file ends with.
pub const fn text(file: &'static str) -> &'static str {
    let mut b = without_header_comment(file.as_bytes());
    if let Some((b'\n', rest)) = b.split_last() {
        b = rest;
    }
    match std::str::from_utf8(b) {
        Ok(s) => s,
        Err(_) => panic!("A prompt is not UTF-8."),
    }
}

/// `b` after its header comment, or all of `b` when it does not start with `<!--`. Panics when the comment never ends.
const fn without_header_comment(b: &[u8]) -> &[u8] {
    if !has_marker_at(b, 0, b"<!--") {
        return b;
    }
    let mut i = 4;
    while i + 4 <= b.len() && !has_marker_at(b, i, b"-->\n") {
        i += 1;
    }
    assert!(i + 4 <= b.len(), "A prompt's header comment has no end.");
    b.split_at(i + 4).1
}

/// Whether `b` holds the four bytes of `marker` from index `at`.
const fn has_marker_at(b: &[u8], at: usize, marker: &[u8; 4]) -> bool {
    b.len() >= at + 4 && b[at] == marker[0] && b[at + 1] == marker[1] && b[at + 2] == marker[2] && b[at + 3] == marker[3]
}

/// `text` with each `{{name}}` replaced by the value `vars` gives `name`, in one pass, so a value is never read for
/// placeholders. A placeholder `vars` has no value for fails in debug builds and stays as it is in release ones.
pub fn fill(text: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("{{") {
        out.push_str(before);
        let Some((name, after)) = after.split_once("}}") else {
            debug_assert!(false, "A prompt has an unclosed {{{{.");
            break;
        };
        match vars.iter().find(|(k, _)| *k == name) {
            Some((_, value)) => out.push_str(value),
            None => {
                debug_assert!(false, "The prompt has no value for {{{{{name}}}}}.");
                out.push_str(&rest[before.len()..rest.len() - after.len()]);
            }
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The path of this app's executable, quoted for a shell, for the `{{harness}}` placeholder.
pub fn harness() -> String {
    std::env::current_exe().map(|e| crate::tmux::shell_quote(&e.to_string_lossy())).unwrap_or_else(|_| "harness".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_drops_the_header_and_one_final_newline() {
        assert_eq!(text("<!--\n- a note\n-->\nBody\n\n"), "Body\n");
        assert_eq!(text("Body"), "Body");
        assert_eq!(text("Body <!-- kept -->\n"), "Body <!-- kept -->");
    }

    #[test]
    fn text_keeps_a_header_that_is_not_one() {
        assert_eq!(text(""), "");
        assert_eq!(text("\n"), "");
        assert_eq!(text("<!-"), "<!-");
        for start in ["x!--", "<x--", "<!x-", "<!-x"] {
            assert_eq!(text(start), start);
        }
        assert_eq!(text(" <!--\n-->\nBody"), " <!--\n-->\nBody");
    }

    #[test]
    fn text_ends_the_header_at_the_first_end_marker_on_a_line_end() {
        assert_eq!(text("<!-- a --> b\n-->\nBody"), "Body");
        assert_eq!(text("<!-- a -->\n-->\nBody"), "-->\nBody");
        assert_eq!(text("<!---->\n"), "");
        assert_eq!(text("<!---->\nB"), "B");
        assert_eq!(text("<!--x-->\n\n"), "");
    }

    #[test]
    #[should_panic(expected = "A prompt's header comment has no end.")]
    fn text_fails_on_a_header_without_an_end() {
        text("<!-- a -->");
    }

    #[test]
    #[should_panic(expected = "A prompt's header comment has no end.")]
    fn text_fails_on_a_bare_header_start() {
        text("<!--");
    }

    #[test]
    fn fill_replaces_each_placeholder_once() {
        assert_eq!(fill("run {{a}} then {{b}}, {{a}}", &[("a", "x {{b}}"), ("b", "y")]), "run x {{b}} then y, x {{b}}");
    }

    #[test]
    #[should_panic(expected = "no value for {{b}}")]
    fn fill_fails_on_a_placeholder_left_unfilled() {
        fill("{{a}} {{b}}", &[("a", "x")]);
    }
}
