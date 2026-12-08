//! Serializer matching xmlbuilder 13.0.2 as configured by twilio-node 6.4.0.
use super::node::{AttrValue, Node, TwimlError};

pub(crate) const DECLARATION: &str = r#"<?xml version="1.0" encoding="UTF-8"?>"#;

/// Writes `<?xml ...?>` followed by the root element, no whitespace anywhere.
pub(crate) fn write_document(root: &Node) -> Result<String, TwimlError> {
    let mut out = String::from(DECLARATION);
    write_element(root, &mut out)?;
    Ok(out)
}

fn write_element(node: &Node, out: &mut String) -> Result<(), TwimlError> {
    check_name(&node.name)?;
    out.push('<');
    out.push_str(&node.name);
    for (name, value) in &node.attrs {
        // xmlbuilder skips null/undefined values before it looks at the name.
        if matches!(value, AttrValue::Null) {
            continue;
        }
        check_name(name)?;
        out.push(' ');
        out.push_str(name);
        out.push_str("=\"");
        escape_attr(&value.render(), out);
        out.push('"');
    }
    let text = node.text.as_deref().filter(|t| !t.is_empty());
    if node.children.is_empty() && text.is_none() {
        out.push_str("/>");
        return Ok(());
    }
    out.push('>');
    if let Some(text) = text {
        check_text(text)?;
        escape_text(text, out);
    }
    for child in &node.children {
        write_element(child, out)?;
    }
    out.push_str("</");
    out.push_str(&node.name);
    out.push('>');
    Ok(())
}

/// xmlbuilder `attEscape`: only `& < "` and TAB, LF, CR. `>` and `'` stay literal.
fn escape_attr(value: &str, out: &mut String) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
}

/// xmlbuilder `textEscape`: only `& < >` and CR. Quotes, TAB and LF stay literal.
fn escape_text(value: &str, out: &mut String) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
}

/// XML 1.0 `Char` as xmlbuilder checks it (its regex also lets U+007F..U+009F through).
fn is_legal_char(c: char) -> bool {
    !matches!(c, '\0'..='\x08' | '\x0B' | '\x0C' | '\x0E'..='\x1F' | '\u{FFFE}' | '\u{FFFF}')
}

fn check_text(text: &str) -> Result<(), TwimlError> {
    match text.char_indices().find(|(_, c)| !is_legal_char(*c)) {
        Some((index, _)) => Err(TwimlError::InvalidText { index }),
        None => Ok(()),
    }
}

fn is_name_start(c: char) -> bool {
    matches!(c,
        ':' | 'A'..='Z' | '_' | 'a'..='z'
        | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}'
        | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}' | '\u{200C}' | '\u{200D}'
        | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

fn is_name_char(c: char) -> bool {
    is_name_start(c)
        || matches!(c, '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}' | '\u{2040}')
}

fn check_name(name: &str) -> Result<(), TwimlError> {
    let mut chars = name.chars();
    let ok = chars.next().is_some_and(is_name_start) && chars.all(is_name_char);
    if ok {
        Ok(())
    } else {
        Err(TwimlError::InvalidName(name.to_owned()))
    }
}
