//! `[[Title]]` and `[[Title|label]]` page links, shown in the editor as
//! markdown links with a private scheme and turned back before saving.

const SCHEME: &str = "nanace-page:";

/// Splits off YAML front matter with the blank lines after it. The editor has
/// no front matter and would turn it into a rule and a heading.
pub fn split_front_matter(markdown: &str) -> (&str, &str) {
    let fence = |line: &str| line.trim_end() == "---" && line.starts_with("---");
    let mut lines = markdown.split_inclusive('\n');
    // The second line must be a `key:`, so that a page starting with a
    // horizontal rule is not mistaken for front matter.
    let key = |line: &str| {
        line.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '"' | '\''))
            && (line.contains(": ") || line.contains(":\t") || line.trim_end_matches(['\r', '\n']).ends_with(':'))
    };
    let (Some(first), Some(second)) = (lines.next(), lines.next()) else {
        return ("", markdown);
    };
    if !fence(first) || !key(second) {
        return ("", markdown);
    }
    let mut end = first.len() + second.len();
    let mut closed = false;
    for line in lines {
        if closed && !line.trim().is_empty() {
            break;
        }
        closed |= fence(line);
        end += line.len();
    }
    if closed { markdown.split_at(end) } else { ("", markdown) }
}

/// Rewrites page links outside code into markdown links the editor can open.
pub fn link_pages(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    let mut fence: Option<&str> = None;
    for line in markdown.split_inclusive('\n') {
        let start = line.trim_start();
        let marker = ["```", "~~~"].into_iter().find(|m| start.starts_with(m));
        match (fence, marker) {
            (None, Some(m)) => fence = Some(m),
            (Some(open), Some(m)) if open == m => fence = None,
            (None, None) => {
                // Odd pieces are inside backticks.
                for (ix, piece) in line.split('`').enumerate() {
                    if ix > 0 {
                        out.push('`');
                    }
                    if ix % 2 == 0 {
                        link_text(piece, &mut out);
                    } else {
                        out.push_str(piece);
                    }
                }
                continue;
            }
            _ => {}
        }
        out.push_str(line);
    }
    out
}

fn link_text(mut text: &str, out: &mut String) {
    while let Some((before, rest)) = text.split_once("[[") {
        let Some((inner, after)) = rest.split_once("]]") else {
            break;
        };
        let (title, label) = inner.split_once('|').unwrap_or((inner, inner));
        let (title, label) = (title.trim(), label.trim());
        out.push_str(before);
        if title.is_empty() || inner.contains(['[', ']']) {
            out.push_str("[[");
            text = rest;
            continue;
        }
        out.push_str(&format!("[{label}]({SCHEME}{})", encode(title)));
        text = after;
    }
    out.push_str(text);
}

/// Undoes [`link_pages`] on the markdown the editor returns.
pub fn unlink_pages(markdown: &str) -> String {
    let target = format!("]({SCHEME}");
    let mut out = String::with_capacity(markdown.len());
    let mut rest = markdown;
    while let Some(at) = rest.find(&target) {
        let (before, link) = (&rest[..at], &rest[at + target.len()..]);
        let parsed = link.split_once(')').and_then(|(hex, after)| {
            let open = label_start(before)?;
            Some((open, decode(hex)?, after))
        });
        let Some((open, title, after)) = parsed else {
            out.push_str(&rest[..at + target.len()]);
            rest = link;
            continue;
        };
        let label = unescape(&before[open + 1..]);
        out.push_str(&before[..open]);
        if label == title {
            out.push_str(&format!("[[{title}]]"));
        } else {
            out.push_str(&format!("[[{title}|{label}]]"));
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The unescaped `[` that opens a label ending at the end of `text`.
fn label_start(text: &str) -> Option<usize> {
    text.rmatch_indices('[')
        .map(|(i, _)| i)
        .find(|&i| text[..i].bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 0)
}

fn unescape(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.next_if(|next| c == '\\' && next.is_ascii_punctuation()) {
            Some(escaped) => out.push(escaped),
            None => out.push(c),
        }
    }
    out
}

/// The page title behind a link made by [`link_pages`].
pub fn page_title(url: &str) -> Option<String> {
    decode(url.strip_prefix(SCHEME)?)
}

fn decode(hex: &str) -> Option<String> {
    let bytes: Option<Vec<u8>> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect();
    String::from_utf8(bytes?).ok()
}

/// Hex, so no title can break out of the link target.
fn encode(title: &str) -> String {
    title.bytes().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_links_round_trip() {
        let out = link_pages("see [[Page (1)|label]] and [[Привет]]");
        assert!(out.starts_with("see [label](nanace-page:"), "{out}");
        let urls: Vec<_> = out
            .split("](")
            .skip(1)
            .filter_map(|s| page_title(s.split(')').next()?))
            .collect();
        assert_eq!(urls, ["Page (1)", "Привет"]);
    }

    /// What the editor makes of a page that is opened, edited and saved.
    fn through_editor(markdown: &str) -> String {
        let model = markdown_editor::BlockEditorModel::from_markdown(&link_pages(markdown), Default::default())
            .expect("parses");
        unlink_pages(&model.source())
    }

    #[test]
    fn page_links_survive_the_editor() {
        for text in [
            "see [[Page 1]] and [[Page 2|the *second* one]]",
            "- [[a_b_c]]\n- [[Привет]]",
            "| a |\n| --- |\n| [[Page 3]] |",
            "`[[code]]` stays",
        ] {
            assert_eq!(through_editor(text).trim_end(), text);
        }
    }

    #[test]
    fn markdown_survives_the_editor() {
        let mut changed = Vec::new();
        for text in [
            "# Title\n\ntext **bold** *italic* `code` ~~gone~~ [link](https://example.com)",
            "- one\n  - nested\n- two",
            "1. one\n2. two",
            "- [ ] open\n- [x] done",
            "```rust\nfn main() {}\n```",
            "| a | b |\n| --- | --- |\n| 1 | 2 |",
            "> quote",
            "![alt](https://example.com/a.png)",
            "<details>\n<summary>s</summary>\n\nbody\n\n</details>",
            "text[^1]\n\n[^1]: note",
        ] {
            let out = through_editor(text);
            if out.trim_end() != text {
                changed.push(format!("{text:?} -> {out:?}"));
            }
        }
        assert!(changed.is_empty(), "{changed:#?}");
    }

    /// Known losses of the editor, applied once a page with them is edited.
    /// Front matter never reaches it: see [`split_front_matter`].
    #[test]
    fn some_markdown_is_changed_by_the_editor() {
        for (text, saved) in [
            ("a\\\nb", "a<br>b"),
            ("---\ntitle: x\n---\n\nbody", "---\n\n## title: x\n\nbody"),
            ("$$\nx^2\n$$", "```\nx^2\n```"),
        ] {
            assert_eq!(through_editor(text).trim_end(), saved);
        }
    }

    #[test]
    fn front_matter_is_split_off_and_a_rule_is_not() {
        let page = "---\ntitle: x\ntags:\n  - a\n---\n\nbody\n\n---\n";
        assert_eq!(
            split_front_matter(page),
            ("---\ntitle: x\ntags:\n  - a\n---\n\n", "body\n\n---\n")
        );
        assert_eq!(split_front_matter("---\na: b\n---"), ("---\na: b\n---", ""));
        for text in ["---\n\ntext\n\n---\n", "---\nnot closed: x\n", "text", ""] {
            assert_eq!(split_front_matter(text), ("", text));
        }
    }

    #[test]
    fn code_and_broken_links_stay_as_they_are() {
        for text in ["`[[x]]`", "```\n[[x]]\n```\n", "[[ ]]", "[[open", "no links"] {
            assert_eq!(link_pages(text), text);
        }
    }

    #[test]
    fn other_urls_are_not_page_links() {
        assert_eq!(page_title("https://example.com"), None);
        assert_eq!(page_title("nanace-page:zz"), None);
    }
}
