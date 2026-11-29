//! Markup inside f-strings, for the Fang dialect (Fang's docs/spec, "Markup f-strings").
//!
//! An f-string that the checker expects as markup is parsed here from its pieces: literal text,
//! and holes (`{expr}`), which are referred to by their index among the f-string's parts. The
//! grammar is strict HTML: every element is closed, either by its end tag or with `/>`; attribute
//! values are quoted text or a whole hole (`name={value}`); and there are no comments.
//!
//! Whitespace follows JSX: text that spans lines has each line trimmed, blank lines dropped and
//! the rest joined with single spaces, so indenting markup in a triple-quoted f-string adds no
//! text. Text on one line is kept as written.

use crate::ast::FStringPart;

/// A node of markup.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Text(String),
    /// A hole in text position: the index of its part.
    Hole(usize),
    Element(Element),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    /// A lowercase name is an HTML element; a name starting with a capital (possibly dotted,
    /// `ui.Card`) is a component.
    pub tag: String,
    pub attrs: Vec<Attr>,
    pub children: Vec<Node>,
}

impl Element {
    pub fn is_component(&self) -> bool {
        self.tag.starts_with(|c: char| c.is_ascii_uppercase())
            || self.tag.contains('.')
                && self.tag.rsplit('.').next().is_some_and(|l| l.starts_with(|c: char| c.is_ascii_uppercase()))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attr {
    /// The name as written, with any namespace: `class`, `on:click`, `data-id`.
    pub name: String,
    pub value: AttrValue,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AttrValue {
    /// No `=`: a boolean attribute that is present.
    Present,
    Text(String),
    /// `name={expr}`: the index of the hole's part.
    Hole(usize),
}

/// What went wrong, for a diagnostic: whether it is about an attribute (F0101) or the markup
/// structure (F0100), and the message.
#[derive(Debug, Clone, PartialEq)]
pub struct MarkupError {
    pub attribute: bool,
    pub message: String,
}

/// HTML's void elements, which have no content and are written `<br />`.
pub const VOID_ELEMENTS: &[&str] =
    &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Item {
    Char(char),
    Hole(usize),
}

struct Parser {
    items: Vec<Item>,
    at: usize,
}

fn syntax(message: impl Into<String>) -> MarkupError {
    MarkupError { attribute: false, message: message.into() }
}

fn attribute(message: impl Into<String>) -> MarkupError {
    MarkupError { attribute: true, message: message.into() }
}

/// Parse the markup in an f-string's parts.
pub fn parse(parts: &[FStringPart]) -> Result<Vec<Node>, MarkupError> {
    let mut items = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        match part {
            FStringPart::Literal(text) => items.extend(text.chars().map(Item::Char)),
            FStringPart::Expr { .. } => items.push(Item::Hole(index)),
        }
    }
    let mut parser = Parser { items, at: 0 };
    let nodes = parser.nodes(None)?;
    Ok(nodes)
}

impl Parser {
    fn peek(&self) -> Option<Item> {
        self.items.get(self.at).copied()
    }

    fn peek_char(&self) -> Option<char> {
        match self.peek() {
            Some(Item::Char(c)) => Some(c),
            _ => None,
        }
    }

    fn char_at(&self, offset: usize) -> Option<char> {
        match self.items.get(self.at + offset) {
            Some(Item::Char(c)) => Some(*c),
            _ => None,
        }
    }

    fn skip_ws(&mut self) {
        while self.peek_char().is_some_and(char::is_whitespace) {
            self.at += 1;
        }
    }

    fn name(&mut self, extra: &[char]) -> String {
        let mut name = String::new();
        while let Some(c) = self.peek_char() {
            if c.is_ascii_alphanumeric() || extra.contains(&c) {
                name.push(c);
                self.at += 1;
            } else {
                break;
            }
        }
        name
    }

    /// Nodes up to the end of the input, or up to the end tag of `open`.
    fn nodes(&mut self, open: Option<&str>) -> Result<Vec<Node>, MarkupError> {
        let mut nodes = Vec::new();
        let mut text = String::new();
        loop {
            match self.peek() {
                None => {
                    flush_text(&mut text, &mut nodes);
                    if let Some(tag) = open {
                        return Err(syntax(format!("`<{tag}>` is not closed; close it with `</{tag}>`")));
                    }
                    return Ok(nodes);
                }
                Some(Item::Hole(index)) => {
                    flush_text(&mut text, &mut nodes);
                    nodes.push(Node::Hole(index));
                    self.at += 1;
                }
                Some(Item::Char('<')) => {
                    flush_text(&mut text, &mut nodes);
                    match self.char_at(1) {
                        Some('/') => {
                            self.at += 2;
                            let tag = self.name(&['-', '_', '.', ':']);
                            self.skip_ws();
                            if self.peek_char() != Some('>') {
                                return Err(syntax(format!("expected `>` to end `</{tag}`")));
                            }
                            self.at += 1;
                            return match open {
                                Some(expected) if expected == tag => Ok(nodes),
                                Some(expected) => {
                                    Err(syntax(format!("`</{tag}>` closes `<{expected}>`; close `<{expected}>` first")))
                                }
                                None => Err(syntax(format!("`</{tag}>` has no matching `<{tag}>`"))),
                            };
                        }
                        Some('!') => return Err(syntax("comments and `<!...>` are not allowed in markup")),
                        Some(c) if c.is_ascii_alphabetic() => {
                            self.at += 1;
                            nodes.push(Node::Element(self.element()?));
                        }
                        _ => return Err(syntax("a `<` in text must be written `&lt;`")),
                    }
                }
                Some(Item::Char('&')) => {
                    text.push(self.entity()?);
                }
                Some(Item::Char(c)) => {
                    text.push(c);
                    self.at += 1;
                }
            }
        }
    }

    /// `&amp;`, `&#39;` and the other entities, as the character they name.
    fn entity(&mut self) -> Result<char, MarkupError> {
        let start = self.at;
        self.at += 1;
        let mut name = String::new();
        while let Some(c) = self.peek_char() {
            if c == ';' {
                break;
            }
            if !(c.is_ascii_alphanumeric() || c == '#') || name.len() > 10 {
                self.at = start + 1;
                return Ok('&');
            }
            name.push(c);
            self.at += 1;
        }
        if self.peek_char() != Some(';') {
            self.at = start + 1;
            return Ok('&');
        }
        self.at += 1;
        let ch = match name.as_str() {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ => name
                .strip_prefix("#x")
                .or_else(|| name.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| name.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                .and_then(char::from_u32),
        };
        ch.ok_or_else(|| syntax(format!("unknown entity `&{name};`")))
    }

    fn element(&mut self) -> Result<Element, MarkupError> {
        let tag = self.name(&['-', '_', '.']);
        let mut attrs: Vec<Attr> = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                None => return Err(syntax(format!("`<{tag}` is not finished; end it with `>` or `/>`"))),
                Some(Item::Hole(_)) => {
                    return Err(attribute(format!(
                        "a value in `<{tag} ...>` needs an attribute name: write `name={{value}}`"
                    )));
                }
                Some(Item::Char('>')) => {
                    self.at += 1;
                    if VOID_ELEMENTS.contains(&tag.as_str()) {
                        return Err(syntax(format!("`<{tag}>` has no content; write it `<{tag} />`")));
                    }
                    let children = self.nodes(Some(&tag))?;
                    return Ok(Element { tag, attrs, children });
                }
                Some(Item::Char('/')) => {
                    if self.char_at(1) != Some('>') {
                        return Err(syntax(format!("expected `/>` to end `<{tag}`")));
                    }
                    self.at += 2;
                    return Ok(Element { tag, attrs, children: Vec::new() });
                }
                Some(Item::Char(_)) => {
                    let name = self.name(&['-', '_', ':', '.', '@']);
                    if name.is_empty() {
                        let c = self.peek_char().unwrap_or(' ');
                        return Err(attribute(format!("unexpected `{c}` in `<{tag} ...>`")));
                    }
                    if attrs.iter().any(|a| a.name == name) {
                        return Err(attribute(format!("`{name}` is given twice in `<{tag}>`")));
                    }
                    self.skip_ws();
                    let value = if self.peek_char() == Some('=') {
                        self.at += 1;
                        self.skip_ws();
                        self.attr_value(&tag, &name)?
                    } else {
                        AttrValue::Present
                    };
                    attrs.push(Attr { name, value });
                }
            }
        }
    }

    fn attr_value(&mut self, tag: &str, name: &str) -> Result<AttrValue, MarkupError> {
        match self.peek() {
            Some(Item::Hole(index)) => {
                self.at += 1;
                Ok(AttrValue::Hole(index))
            }
            Some(Item::Char(quote @ ('"' | '\''))) => {
                self.at += 1;
                let mut text = String::new();
                loop {
                    match self.peek() {
                        None => return Err(attribute(format!("the value of `{name}` in `<{tag}>` is not closed"))),
                        Some(Item::Hole(_)) => {
                            return Err(attribute(format!(
                                "a value inside quotes in `{name}=\"...\"`: put the whole value in braces, `{name}={{...}}`, using an f-string for mixed text"
                            )));
                        }
                        Some(Item::Char(c)) if c == quote => {
                            self.at += 1;
                            return Ok(AttrValue::Text(text));
                        }
                        Some(Item::Char('&')) => text.push(self.entity()?),
                        Some(Item::Char(c)) => {
                            text.push(c);
                            self.at += 1;
                        }
                    }
                }
            }
            _ => Err(attribute(format!("the value of `{name}` must be quoted text or `{{value}}`"))),
        }
    }
}

/// Add text as a node, with JSX's whitespace rule for text that spans lines.
fn flush_text(text: &mut String, nodes: &mut Vec<Node>) {
    if text.is_empty() {
        return;
    }
    let raw = std::mem::take(text);
    let cleaned = if raw.contains('\n') {
        let lines: Vec<&str> = raw.split('\n').collect();
        let last = lines.len() - 1;
        let kept: Vec<&str> = lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                let line = if i > 0 { line.trim_start() } else { line };
                if i < last { line.trim_end() } else { line }
            })
            .filter(|line| !line.trim().is_empty())
            .collect();
        kept.join(" ")
    } else {
        raw
    };
    if !cleaned.is_empty() {
        nodes.push(Node::Text(cleaned));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{Expr, ExprKind};
    use lang_diag::{FileId, Span};

    fn hole() -> FStringPart {
        let span = Span::new(FileId(0), 0, 0);
        FStringPart::Expr { expr: Expr { kind: ExprKind::Name("x".into()), span }, spec: None, conversion: None }
    }

    fn lit(text: &str) -> FStringPart {
        FStringPart::Literal(text.to_string())
    }

    #[test]
    fn elements_attributes_and_holes() {
        let parts = [lit("<p class=\"a\" hidden title="), hole(), lit(">Hi, "), hole(), lit("!</p>")];
        let nodes = parse(&parts).unwrap();
        let Node::Element(p) = &nodes[0] else { panic!() };
        assert_eq!(p.tag, "p");
        assert_eq!(p.attrs[0], Attr { name: "class".into(), value: AttrValue::Text("a".into()) });
        assert_eq!(p.attrs[1].value, AttrValue::Present);
        assert_eq!(p.attrs[2].value, AttrValue::Hole(1));
        assert_eq!(p.children, vec![Node::Text("Hi, ".into()), Node::Hole(3), Node::Text("!".into())]);
    }

    #[test]
    fn components_self_closing_and_whitespace() {
        let parts =
            [lit("\n    <Card title=\"x\">\n        <br />\n        <ui.Badge n="), hole(), lit(" />\n    </Card>\n")];
        let nodes = parse(&parts).unwrap();
        assert_eq!(nodes.len(), 1);
        let Node::Element(card) = &nodes[0] else { panic!() };
        assert!(card.is_component());
        assert_eq!(card.children.len(), 2);
        let Node::Element(badge) = &card.children[1] else { panic!() };
        assert!(badge.is_component());
        assert_eq!(badge.tag, "ui.Badge");
    }

    #[test]
    fn entities() {
        let nodes = parse(&[lit("<p>a &amp; b &lt;3 &#65;</p>")]).unwrap();
        let Node::Element(p) = &nodes[0] else { panic!() };
        assert_eq!(p.children, vec![Node::Text("a & b <3 A".into())]);
    }

    #[test]
    fn errors() {
        let err = |text: &str| parse(&[lit(text)]).unwrap_err().message;
        assert_eq!(err("<div><span></div>"), "`</div>` closes `<span>`; close `<span>` first");
        assert_eq!(err("<div>"), "`<div>` is not closed; close it with `</div>`");
        assert_eq!(err("<br>"), "`<br>` has no content; write it `<br />`");
        assert_eq!(err("<p class=x></p>"), "the value of `class` must be quoted text or `{value}`");
        assert!(parse(&[lit("<p a=\"1\" a=\"2\"></p>")]).unwrap_err().attribute);
        let quoted = parse(&[lit("<a href=\"/u/"), hole(), lit("\"></a>")]).unwrap_err();
        assert!(quoted.attribute && quoted.message.contains("put the whole value in braces"));
    }
}
