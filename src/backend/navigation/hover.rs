use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use std::collections::HashSet;

/// Extract fenced code blocks from hover markdown using pulldown-cmark.
/// Indented code blocks are ignored (the previous scanner only tracked ``` fences).
pub(crate) fn markdown_fenced_blocks(markdown: &str) -> Vec<Vec<String>> {
    let mut blocks: Vec<Vec<String>> = Vec::new();
    let mut cur: Option<String> = None;
    for event in Parser::new(markdown) {
        if let Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))) = event {
            cur = Some(String::new());
        } else if let Event::Text(text) = event {
            if let Some(buf) = cur.as_mut() {
                buf.push_str(&text);
            }
        } else if let Event::End(TagEnd::CodeBlock) = event {
            if let Some(text) = cur.take() {
                let lines: Vec<String> = text.lines().map(str::to_string).collect();
                blocks.push(lines);
            }
        }
    }
    blocks
}

fn is_bare_label_line(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return true;
    }
    if t.contains(char::is_whitespace) || t.contains('(') || t.contains('<') || t.contains(';') {
        return false;
    }
    t.chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '#'))
}

pub fn extract_hover_signature(hover: &str) -> Vec<String> {
    let blocks = markdown_fenced_blocks(hover);
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for b in blocks {
        for line in b {
            if is_bare_label_line(&line) {
                continue;
            }
            if seen.insert(line.clone()) {
                out.push(line);
            }
        }
    }
    if !out.is_empty() {
        return out;
    }
    for line in hover.lines() {
        if line.trim() == "---" {
            break;
        }
        let l = line.trim().trim_matches('`');
        if !l.is_empty() {
            out.push(l.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::extract_hover_signature;

    #[test]
    fn hover_signature_extraction() {
        let hover = "\n```rust\nexample_crate::widget::Widget\n```\n\n```rust\npub fn render(&mut self, id: EventId) -> Result<i128, WidgetError>\n```\n\n---\n\ndocs here\n";
        let sig = extract_hover_signature(hover);
        assert_eq!(
            sig,
            vec!["pub fn render(&mut self, id: EventId) -> Result<i128, WidgetError>"]
        );
    }

    #[test]
    fn hover_signature_filters_qualified_header_and_falls_back_without_fences() {
        let hover =
            "\n```rust\ncrate::module::Type\n```\n\n```rust\npub fn demo(x: i32) -> i32\n```\n";
        assert_eq!(
            extract_hover_signature(hover),
            vec!["pub fn demo(x: i32) -> i32"]
        );
        let no_fence = "first line\n`code`\nwithout fences\n";
        assert_eq!(
            extract_hover_signature(no_fence),
            vec!["first line", "code", "without fences"]
        );
    }

    #[test]
    fn hover_signature_drops_module_labels_and_duplicates() {
        let hover = "\n```rust\nfinancial_reference\nfn charge_ppb(base: Minor, ppb: i64) -> Minor\n```\n\n```rust\ngreencurve_cli\n```\n\n```rust\npub struct Open\npub struct Open\n```\n\n```rust\nexample_crate::widget::Widget\n```\n";
        let sig = extract_hover_signature(hover);
        assert_eq!(
            sig,
            vec![
                "fn charge_ppb(base: Minor, ppb: i64) -> Minor",
                "pub struct Open"
            ]
        );
    }
}
