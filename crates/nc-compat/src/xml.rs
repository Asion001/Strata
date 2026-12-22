//! Writing XML.

/// Append `s` as character data or an attribute value. Characters XML 1.0
/// can't hold at all (most control characters) become U+FFFD.
pub fn escape_into(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\r' => out.push_str("&#13;"),
            '\t' | '\n' => out.push(c),
            c if (c as u32) < 0x20 || matches!(c, '\u{FFFE}' | '\u{FFFF}') => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn escapes() {
        let mut s = String::new();
        super::escape_into(&mut s, "a&b<c>\"d'\r\n\t\u{1}\u{FFFF}é😀");
        assert_eq!(
            s,
            "a&amp;b&lt;c&gt;&quot;d&#39;&#13;\n\t\u{FFFD}\u{FFFD}é😀"
        );
    }
}
