//! Pure, fail-closed CSS sanitization for Live Canvas (189-P1).
//!
//! Canvas writes share this policy for stylesheets, inline declarations and
//! SVG paint attributes (whose URL exception permits local fragments only).
//! Output is rebuilt from allowed tokens, never copied from input source ranges.

use std::collections::{BTreeMap, BTreeSet};

use cssparser::{Parser, ParserInput, Token, ToCss};

pub const MAX_CSS_INPUT_BYTES: usize = 256 * 1024;
pub const MAX_CSS_BYTES: usize = 32 * 1024;
pub const MAX_CSS_RULES: usize = 500;
const MAX_DEPTH: usize = 16;
const SCOPE: &str = ".ddc-canvas";

/// Fixed categories only: reports never echo attacker-supplied CSS.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CssDropReason {
    Url,
    Import,
    FontFace,
    OtherAtRule,
    Property,
    Selector,
    OverLimit,
    Syntax,
    Value,
}

/// Counts refer to discarded constructs, not to tokens. Media wrappers count
/// as rules. A rejected wrapper is counted once; its contents are not visited.
/// Input-wide lexical/size rejection counts once in the relevant drop map.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CssReport {
    pub rules_kept: usize,
    pub rules_dropped: BTreeMap<CssDropReason, usize>,
    pub declarations_dropped: BTreeMap<CssDropReason, usize>,
}

impl CssReport {
    fn drop_rule(&mut self, reason: CssDropReason) {
        *self.rules_dropped.entry(reason).or_default() += 1;
    }

    fn drop_declaration(&mut self, reason: CssDropReason) {
        *self.declarations_dropped.entry(reason).or_default() += 1;
    }
}

/// Sanitize an entire stylesheet, retaining at most 500 rules / 32 KiB.
/// Each retained selector is anchored to the canvas, including media children.
pub fn sanitize_stylesheet(css: &str) -> (String, CssReport) {
    let mut report = CssReport::default();
    let nodes = match tokenize(css) {
        Ok(nodes) => nodes,
        Err(reason) => {
            report.drop_rule(reason);
            return (String::new(), report);
        }
    };
    let output = rules(&nodes, false, MAX_CSS_BYTES, MAX_CSS_RULES, &mut report);
    (output, report)
}

/// Shared declaration policy for stylesheet blocks and inline callers.
/// URL tokens (including local fragment URLs) are forbidden here. SVG paint's
/// local-fragment exception belongs to the separate P2 attribute validator.
pub fn sanitize_declarations(decls: &str) -> (String, CssReport) {
    let mut report = CssReport::default();
    let nodes = match tokenize(decls) {
        Ok(nodes) => nodes,
        Err(reason) => {
            report.drop_declaration(reason);
            return (String::new(), report);
        }
    };
    let output = declarations(&nodes, MAX_CSS_BYTES, &mut report);
    (output, report)
}

/// SVG paint is a single color/none or a local fragment URL, never a list of
/// declarations. Use the same tokenizer, escape checks and value serializer.
pub(crate) fn sanitize_paint(value: &str) -> Result<String, CssDropReason> {
    let nodes = tokenize(value)?;
    let parts = significant(&nodes);
    let [node] = parts.as_slice() else { return Err(CssDropReason::Value) };
    if node.escaped { return Err(CssDropReason::Value) }
    let fragment = match &node.token {
        Token::UnquotedUrl(url) => Some(url.as_ref()),
        Token::Function(name) if name.eq_ignore_ascii_case("url") => {
            let children = significant(&node.children);
            match children.as_slice() {
                [child] if !child.escaped => match &child.token {
                    Token::QuotedString(url) => Some(url.as_ref()),
                    _ => return Err(CssDropReason::Url),
                },
                _ => return Err(CssDropReason::Url),
            }
        }
        _ => None,
    };
    if let Some(url) = fragment {
        let id = url.strip_prefix('#').ok_or(CssDropReason::Url)?;
        if id.is_empty() || !id.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_')) {
            return Err(CssDropReason::Url);
        }
        return Ok(format!("url(#{id})"));
    }
    let allowed = match &node.token {
        Token::Ident(name) => matches!(name.to_ascii_lowercase().as_str(), "none" | "transparent" | "currentcolor")
            || cssparser::color::parse_named_color(name).is_ok(),
        Token::Hash(_) | Token::IDHash(_) => true,
        Token::Function(name) => matches!(name.to_ascii_lowercase().as_str(),
            "rgb" | "rgba" | "hsl" | "hsla" | "hwb" | "lab" | "lch" | "oklab" | "oklch" | "color" | "color-mix"),
        _ => false,
    };
    if !allowed { return Err(CssDropReason::Value) }
    value_tokens(&parts, true)
}

/// Reporting only: class selectors present in retained rules, including media
/// children and :not(). Declaration strings must never count as selectors.
pub(crate) fn stylesheet_classes(css: &str) -> BTreeSet<String> {
    fn selector_classes(nodes: &[Node<'_>], classes: &mut BTreeSet<String>) {
        for pair in nodes.windows(2) {
            if matches!(pair[0].token, Token::Delim('.')) {
                if let Some(name) = pair[1].ident() { classes.insert(name.to_owned()); }
            }
        }
        for node in nodes {
            if matches!(node.token, Token::Function(_)) {
                selector_classes(&node.children, classes);
            }
        }
    }
    fn visit_rules(nodes: &[Node<'_>], classes: &mut BTreeSet<String>) {
        let mut head = Vec::new();
        for node in nodes {
            if matches!(node.token, Token::CurlyBracketBlock) {
                if head.iter().any(|item: &&Node<'_>| matches!(item.token, Token::AtKeyword(_))) {
                    visit_rules(&node.children, classes);
                } else {
                    // The head is contiguous in `nodes`; collect classes without
                    // interpreting declarations or reparsing attacker text.
                    for pair in head.windows(2) {
                        if matches!(pair[0].token, Token::Delim('.')) {
                            if let Some(name) = pair[1].ident() { classes.insert(name.to_owned()); }
                        }
                    }
                    for item in &head { selector_classes(&item.children, classes); }
                }
                head.clear();
            } else {
                head.push(node);
            }
        }
    }
    let mut classes = BTreeSet::new();
    if let Ok(nodes) = tokenize(css) { visit_rules(&nodes, &mut classes); }
    classes
}

#[derive(Debug)]
struct Node<'i> {
    token: Token<'i>,
    children: Vec<Node<'i>>,
    escaped: bool,
}

impl Node<'_> {
    fn whitespace(&self) -> bool {
        matches!(self.token, Token::WhiteSpace(_))
    }

    fn ident(&self) -> Option<&str> {
        match &self.token {
            Token::Ident(name) if !self.escaped => Some(name),
            _ => None,
        }
    }
}

/// cssparser follows browser error recovery (e.g. EOF closes a block/string).
/// Require explicit closure before tokenizing, with a bounded stack. This scan
/// only rejects malformed input; all acceptance decisions use parsed tokens.
fn check_structure(css: &str) -> Result<(), CssDropReason> {
    if css.len() > MAX_CSS_INPUT_BYTES {
        return Err(CssDropReason::OverLimit);
    }
    let mut chars = css.chars().peekable();
    let mut stack = Vec::new();
    let mut quote = None;
    while let Some(ch) = chars.next() {
        if ch == '\0' || (ch.is_control() && !matches!(ch, '\t' | '\n' | '\r' | '\x0c')) {
            return Err(CssDropReason::Syntax);
        }
        if ch == '\\' {
            if chars.next().is_none() {
                return Err(CssDropReason::Syntax);
            }
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if matches!(ch, '\n' | '\r' | '\x0c') {
                return Err(CssDropReason::Syntax);
            }
            continue;
        }
        if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    closed = true;
                    break;
                }
            }
            if !closed {
                return Err(CssDropReason::Syntax);
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' | '[' | '{' => {
                if stack.len() == MAX_DEPTH {
                    return Err(CssDropReason::OverLimit);
                }
                stack.push(ch);
            }
            ')' | ']' | '}' => {
                let expected = match ch { ')' => '(', ']' => '[', _ => '{' };
                if stack.pop() != Some(expected) {
                    return Err(CssDropReason::Syntax);
                }
            }
            _ => {}
        }
    }
    if quote.is_some() || !stack.is_empty() {
        return Err(CssDropReason::Syntax);
    }
    Ok(())
}

fn tokenize(css: &str) -> Result<Vec<Node<'_>>, CssDropReason> {
    check_structure(css)?;
    let mut input = ParserInput::new(css);
    tokens(&mut Parser::new(&mut input), 0)
}

fn tokens<'i>(parser: &mut Parser<'i, '_>, depth: usize) -> Result<Vec<Node<'i>>, CssDropReason> {
    let mut result = Vec::new();
    loop {
        let start = parser.position();
        let token = match parser.next_including_whitespace_and_comments() {
            Ok(token) => token.clone(),
            Err(_) => break,
        };
        if matches!(token, Token::Comment(_)) {
            continue;
        }
        // Source ranges are used only to reject escapes, never serialized.
        let escaped = parser.slice_from(start).contains('\\');
        if token.is_parse_error() {
            return Err(CssDropReason::Syntax);
        }
        let children = if matches!(token, Token::Function(_) | Token::ParenthesisBlock
            | Token::SquareBracketBlock | Token::CurlyBracketBlock)
        {
            if depth >= MAX_DEPTH {
                return Err(CssDropReason::OverLimit);
            }
            parser.parse_nested_block(|nested| {
                tokens(nested, depth + 1).map_err(|reason| nested.new_custom_error::<_, CssDropReason>(reason))
            }).map_err(|_| CssDropReason::Syntax)?
        } else {
            Vec::new()
        };
        result.push(Node { token, children, escaped });
    }
    Ok(result)
}

fn significant<'a, 'i>(nodes: &'a [Node<'i>]) -> Vec<&'a Node<'i>> {
    nodes.iter().filter(|node| !node.whitespace()).collect()
}

fn at_reason(name: &str) -> CssDropReason {
    match name.to_ascii_lowercase().as_str() {
        "import" => CssDropReason::Import,
        "font-face" => CssDropReason::FontFace,
        _ => CssDropReason::OtherAtRule,
    }
}

fn rules(nodes: &[Node<'_>], in_media: bool, byte_limit: usize, rule_limit: usize,
    report: &mut CssReport) -> String
{
    let mut output = String::new();
    let initial_kept = report.rules_kept;
    let mut cursor = 0;
    while cursor < nodes.len() {
        if nodes[cursor].whitespace() {
            cursor += 1;
            continue;
        }
        let start = cursor;
        while cursor < nodes.len()
            && !matches!(nodes[cursor].token, Token::CurlyBracketBlock | Token::Semicolon)
        {
            cursor += 1;
        }
        let head = &nodes[start..cursor];
        let body = nodes.get(cursor).filter(|node| matches!(node.token, Token::CurlyBracketBlock));
        cursor += usize::from(cursor < nodes.len());
        let first = &nodes[start];
        let at_name = match &first.token {
            Token::AtKeyword(name) => Some(name.as_ref()),
            _ => None,
        };
        if let Some(name) = at_name {
            if first.escaped || !name.eq_ignore_ascii_case("media") || in_media {
                report.drop_rule(at_reason(name));
                continue;
            }
        }
        let Some(body) = body else {
            report.drop_rule(CssDropReason::Syntax);
            continue;
        };
        let slots = rule_limit.saturating_sub(report.rules_kept - initial_kept);
        if slots == 0 {
            report.drop_rule(CssDropReason::OverLimit);
            continue;
        }
        let header = if at_name.is_some() {
            media_condition(&head[1..]).map(|condition| format!("@media {condition}"))
        } else {
            selectors(head)
        };
        let Some(header) = header else {
            report.drop_rule(if at_name.is_some() { CssDropReason::OtherAtRule } else { CssDropReason::Selector });
            continue;
        };
        let available = byte_limit.saturating_sub(output.len());
        if header.len() + 2 >= available {
            report.drop_rule(CssDropReason::OverLimit);
            continue;
        }
        let body_limit = available - header.len() - 2;
        let content = if at_name.is_some() {
            rules(&body.children, true, body_limit, slots - 1, report)
        } else {
            declarations(&body.children, body_limit, report)
        };
        if content.is_empty() {
            report.drop_rule(CssDropReason::Syntax);
            continue;
        }
        output.push_str(&header);
        output.push('{');
        output.push_str(&content);
        output.push('}');
        report.rules_kept += 1;
    }
    output
}

// Enumerate longhands explicitly: prefix matching would admit future properties
// without a security decision (in particular resource-bearing extensions).
const PROPERTIES: &[&str] = &[
    "color", "font", "font-family", "font-size", "font-style", "font-weight",
    "font-variant", "font-variant-numeric", "line-height", "letter-spacing", "word-spacing",
    "text-align", "text-decoration", "text-decoration-line", "text-decoration-color",
    "text-decoration-style", "text-transform", "text-indent", "text-overflow", "white-space",
    "word-break", "overflow-wrap", "vertical-align",
    "margin", "margin-top", "margin-right", "margin-bottom", "margin-left", "margin-block",
    "margin-block-start", "margin-block-end", "margin-inline", "margin-inline-start", "margin-inline-end",
    "padding", "padding-top", "padding-right", "padding-bottom", "padding-left", "padding-block",
    "padding-block-start", "padding-block-end", "padding-inline", "padding-inline-start", "padding-inline-end",
    "border", "border-width", "border-style", "border-color", "border-top", "border-right",
    "border-bottom", "border-left", "border-top-width", "border-right-width", "border-bottom-width",
    "border-left-width", "border-top-style", "border-right-style", "border-bottom-style", "border-left-style",
    "border-top-color", "border-right-color", "border-bottom-color", "border-left-color",
    "border-block", "border-block-start", "border-block-end", "border-block-width", "border-block-style",
    "border-block-color", "border-block-start-width", "border-block-start-style", "border-block-start-color",
    "border-block-end-width", "border-block-end-style", "border-block-end-color",
    "border-inline", "border-inline-start", "border-inline-end", "border-inline-width", "border-inline-style",
    "border-inline-color", "border-inline-start-width", "border-inline-start-style", "border-inline-start-color",
    "border-inline-end-width", "border-inline-end-style", "border-inline-end-color",
    "border-radius", "border-top-left-radius", "border-top-right-radius", "border-bottom-left-radius",
    "border-bottom-right-radius", "border-start-start-radius", "border-start-end-radius",
    "border-end-start-radius", "border-end-end-radius", "border-collapse", "border-spacing",
    "border-image", "border-image-source", "border-image-slice", "border-image-width", "border-image-outset",
    "border-image-repeat", "box-sizing", "width", "min-width", "max-width", "height", "min-height",
    "max-height", "overflow", "overflow-x", "overflow-y", "box-shadow", "outline", "outline-width",
    "outline-style", "outline-color", "outline-offset", "opacity", "float", "clear", "display", "position",
    "background", "background-color", "background-image",
    "flex", "flex-basis", "flex-direction", "flex-flow", "flex-grow", "flex-shrink", "flex-wrap",
    "justify-content", "justify-items", "justify-self", "align-content", "align-items", "align-self",
    "place-content", "place-items", "place-self", "gap", "row-gap", "column-gap", "order",
    "grid-template", "grid-template-columns", "grid-template-rows", "grid-template-areas",
    "grid-auto-columns", "grid-auto-rows", "grid-auto-flow", "grid-column", "grid-column-start",
    "grid-column-end", "grid-row", "grid-row-start", "grid-row-end", "grid-area",
    "columns", "column-count", "column-width", "list-style-type", "list-style-position", "list-style",
    "table-layout", "caption-side", "empty-cells",
];

const DISPLAYS: &[&str] = &[
    "block", "inline", "inline-block", "flex", "inline-flex", "grid", "inline-grid", "table",
    "table-row", "table-cell", "table-header-group", "table-row-group", "table-footer-group",
    "table-caption", "list-item", "contents", "none",
];
const FUNCTIONS: &[&str] = &[
    "linear-gradient", "radial-gradient", "repeating-linear-gradient", "repeating-radial-gradient",
    "rgb", "rgba", "hsl", "hsla", "hwb", "lab", "lch", "oklab", "oklch", "color", "color-mix",
];

fn declarations(nodes: &[Node<'_>], byte_limit: usize, report: &mut CssReport) -> String {
    let mut output = String::new();
    for chunk in nodes.split(|node| matches!(node.token, Token::Semicolon)) {
        let parts = significant(chunk);
        if parts.is_empty() {
            continue;
        }
        match declaration(&parts) {
            Ok(declaration) if output.len() + declaration.len() <= byte_limit => output.push_str(&declaration),
            Ok(_) => report.drop_declaration(CssDropReason::OverLimit),
            Err(reason) => report.drop_declaration(reason),
        }
    }
    output
}

fn declaration(parts: &[&Node<'_>]) -> Result<String, CssDropReason> {
    let Some(first) = parts.first() else { return Err(CssDropReason::Syntax) };
    if let Token::AtKeyword(name) = &first.token {
        return Err(at_reason(name));
    }
    let property = first.ident().ok_or(CssDropReason::Property)?.to_ascii_lowercase();
    if !PROPERTIES.contains(&property.as_str()) {
        return Err(CssDropReason::Property);
    }
    if !parts.get(1).is_some_and(|node| matches!(node.token, Token::Colon)) {
        return Err(CssDropReason::Syntax);
    }
    let mut value = &parts[2..];
    let important = value.len() >= 2
        && matches!(value[value.len() - 2].token, Token::Delim('!'))
        && value.last().and_then(|node| node.ident()).is_some_and(|name| name.eq_ignore_ascii_case("important"));
    if important {
        value = &value[..value.len() - 2];
    }
    if value.is_empty() {
        return Err(CssDropReason::Syntax);
    }
    if property == "display" || property == "position" {
        let allowed = if property == "display" { DISPLAYS } else { &["static", "relative"] };
        if value.len() != 1 || !value[0].ident().is_some_and(|name| allowed.iter().any(|item| name.eq_ignore_ascii_case(item))) {
            return Err(CssDropReason::Value);
        }
        let canonical = value[0].ident().ok_or(CssDropReason::Value)?.to_ascii_lowercase();
        return Ok(format!("{property}:{canonical}{};", if important { " !important" } else { "" }));
    }
    let serialized = value_tokens(value, property != "list-style")?;
    Ok(format!("{property}:{serialized}{};", if important { " !important" } else { "" }))
}

fn forbidden_ident(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "url" | "image-set" | "image" | "element"
        | "cross-fade" | "expression" | "attr" | "var" | "env" | "-moz-binding" | "behavior")
        || name.starts_with("--")
}

fn safe_token(token: &Token<'_>) -> Result<String, CssDropReason> {
    let text = token.to_css_string();
    // A style raw-text element must never see '<', even inside a CSS string.
    // Reject serializer-generated escapes too, making accepted output idempotent.
    if text.chars().any(|ch| matches!(ch, '<' | '\\' | '\0') || ch.is_control()) {
        return Err(CssDropReason::Value);
    }
    Ok(text)
}

fn value_tokens(nodes: &[&Node<'_>], functions: bool) -> Result<String, CssDropReason> {
    let mut pieces = Vec::new();
    for node in nodes {
        if matches!(node.token, Token::UnquotedUrl(_))
            || matches!(&node.token, Token::Function(name) if name.eq_ignore_ascii_case("url"))
        {
            return Err(CssDropReason::Url);
        }
        if node.escaped {
            return Err(CssDropReason::Value);
        }
        let piece = match &node.token {
            Token::Ident(name) if !forbidden_ident(name) => safe_token(&node.token)?,
            Token::Hash(value) | Token::IDHash(value)
                if matches!(value.len(), 3 | 4 | 6 | 8) && value.chars().all(|ch| ch.is_ascii_hexdigit()) => safe_token(&node.token)?,
            Token::QuotedString(_) => safe_token(&node.token)?,
            Token::Number { value, .. } if value.is_finite() => safe_token(&node.token)?,
            Token::Percentage { unit_value, .. } if unit_value.is_finite() => safe_token(&node.token)?,
            Token::Dimension { value, unit, .. } if value.is_finite() && length_unit(unit) => safe_token(&node.token)?,
            Token::Comma | Token::Delim('/') => safe_token(&node.token)?,
            Token::Function(name) if functions && FUNCTIONS.contains(&name.to_ascii_lowercase().as_str()) => {
                let children = significant(&node.children);
                if children.is_empty() { return Err(CssDropReason::Value) }
                format!("{}({})", name.to_ascii_lowercase(), value_tokens(&children, true)?)
            }
            Token::SquareBracketBlock => {
                let children = significant(&node.children);
                if children.is_empty() || children.iter().any(|child| child.ident().is_none_or(forbidden_ident)) {
                    return Err(CssDropReason::Value);
                }
                format!("[{}]", value_tokens(&children, false)?)
            }
            _ => return Err(CssDropReason::Value),
        };
        pieces.push(piece);
    }
    Ok(pieces.join(" "))
}

fn length_unit(unit: &str) -> bool {
    matches!(unit.to_ascii_lowercase().as_str(), "px" | "em" | "rem" | "ex" | "ch" | "cap"
        | "ic" | "lh" | "rlh" | "vw" | "vh" | "vmin" | "vmax" | "vi" | "vb"
        | "svw" | "svh" | "lvw" | "lvh" | "dvw" | "dvh" | "cm" | "mm" | "q"
        | "in" | "pt" | "pc" | "fr" | "deg" | "grad" | "rad" | "turn")
}

const PSEUDOS: &[&str] = &[
    "first-child", "last-child", "only-child", "first-of-type", "last-of-type", "hover",
];

struct Compound {
    css: String,
    root: bool,
    scope: bool,
    simples: usize,
}

fn compound(nodes: &[Node<'_>], cursor: &mut usize, functions: bool, rewrite_root: bool) -> Option<Compound> {
    let mut result = Compound { css: String::new(), root: false, scope: false, simples: 0 };
    while let Some(node) = nodes.get(*cursor) {
        if node.whitespace() || matches!(node.token, Token::Delim('>' | '+' | '~')) {
            break;
        }
        if node.escaped { return None }
        let first = result.simples == 0;
        let mut root = false;
        let piece = match &node.token {
            Token::Ident(name) if first => {
                root = name.eq_ignore_ascii_case("html") || name.eq_ignore_ascii_case("body");
                safe_token(&node.token).ok()?
            }
            Token::Delim('*') if first => "*".to_owned(),
            Token::IDHash(_) => safe_token(&node.token).ok()?,
            Token::Delim('.') => {
                *cursor += 1;
                let class = nodes.get(*cursor)?;
                let name = class.ident()?;
                if first && name == "ddc-canvas" { result.scope = true; }
                format!(".{}", safe_token(&class.token).ok()?)
            }
            Token::Colon => {
                *cursor += 1;
                let pseudo = nodes.get(*cursor)?;
                if pseudo.escaped { return None }
                match &pseudo.token {
                    Token::Ident(name) => {
                        let name = name.to_ascii_lowercase();
                        if name == "root" && first {
                            root = true;
                        } else if !PSEUDOS.contains(&name.as_str()) {
                            return None;
                        }
                        format!(":{name}")
                    }
                    Token::Function(name) if functions => {
                        let name = name.to_ascii_lowercase();
                        let argument = match name.as_str() {
                            "nth-child" | "nth-of-type" => nth(&pseudo.children)?,
                            "not" => {
                                let mut inner_cursor = 0;
                                skip_space(&pseudo.children, &mut inner_cursor);
                                let inner = compound(&pseudo.children, &mut inner_cursor, false, false)?;
                                skip_space(&pseudo.children, &mut inner_cursor);
                                if inner_cursor != pseudo.children.len() || inner.simples != 1 { return None }
                                inner.css
                            }
                            _ => return None,
                        };
                        format!(":{name}({argument})")
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        if root {
            result.root = true;
            result.css.push_str(if rewrite_root { SCOPE } else { &piece });
        } else {
            result.css.push_str(&piece);
        }
        result.simples += 1;
        *cursor += 1;
    }
    (result.simples > 0).then_some(result)
}

fn skip_space(nodes: &[Node<'_>], cursor: &mut usize) {
    while nodes.get(*cursor).is_some_and(|node| node.whitespace()) {
        *cursor += 1;
    }
}

fn nth(nodes: &[Node<'_>]) -> Option<String> {
    let mut pieces = Vec::new();
    for node in significant(nodes) {
        if node.escaped { return None }
        match &node.token {
            Token::Ident(_) | Token::Delim('+') | Token::Delim('-') => {}
            Token::Number { value, .. } | Token::Dimension { value, .. }
                if value.is_finite() && value.abs() <= 1_000_000.0 => {}
            _ => return None,
        }
        pieces.push(safe_token(&node.token).ok()?);
    }
    let source = pieces.join(" ");
    let mut input = ParserInput::new(&source);
    let mut parser = Parser::new(&mut input);
    let (a, b) = cssparser::parse_nth(&mut parser).ok()?;
    if !parser.is_exhausted() || a.unsigned_abs() > 1_000_000 || b.unsigned_abs() > 1_000_000 {
        return None;
    }
    Some(format!("{a}n{b:+}"))
}

fn selectors(nodes: &[Node<'_>]) -> Option<String> {
    let mut output = Vec::new();
    for selector in nodes.split(|node| matches!(node.token, Token::Comma)) {
        let mut cursor = 0;
        skip_space(selector, &mut cursor);
        let first = compound(selector, &mut cursor, true, true)?;
        let anchored = first.root || first.scope;
        let mut css = if anchored { first.css } else { format!("{SCOPE} {}", first.css) };
        let mut at_anchor = anchored;
        loop {
            let before_space = cursor;
            skip_space(selector, &mut cursor);
            if cursor == selector.len() { break }
            let combinator = match selector[cursor].token {
                Token::Delim(ch @ ('>' | '+' | '~')) => {
                    cursor += 1;
                    skip_space(selector, &mut cursor);
                    ch
                }
                _ if cursor > before_space => ' ',
                _ => return None,
            };
            let next = compound(selector, &mut cursor, true, true)?;
            // A sibling of the canvas is outside its subtree. Never permit a
            // rewritten root or an already-prefixed selector to escape this way.
            if at_anchor && matches!(combinator, '+' | '~') { return None }
            if next.root {
                if !at_anchor { return None }
                // html body / :root > body collapse to one container anchor.
                css.push_str(next.css.strip_prefix(SCOPE)?);
                continue;
            }
            if combinator == ' ' {
                css.push(' ');
            } else {
                css.push(' ');
                css.push(combinator);
                css.push(' ');
            }
            css.push_str(&next.css);
            at_anchor = false;
        }
        output.push(css);
    }
    Some(output.join(", "))
}

fn media_condition(nodes: &[Node<'_>]) -> Option<String> {
    let mut queries = Vec::new();
    for query in nodes.split(|node| matches!(node.token, Token::Comma)) {
        let parts = significant(query);
        let mut cursor = 0;
        let mut terms = Vec::new();
        if let Some(name) = parts.first().and_then(|node| node.ident()) {
            if !matches!(name.to_ascii_lowercase().as_str(), "screen" | "print") { return None }
            terms.push(name.to_ascii_lowercase());
            cursor += 1;
        }
        while cursor < parts.len() {
            if !terms.is_empty() {
                if !parts[cursor].ident().is_some_and(|name| name.eq_ignore_ascii_case("and")) { return None }
                cursor += 1;
            }
            let node = parts.get(cursor)?;
            if node.escaped || !matches!(node.token, Token::ParenthesisBlock) { return None }
            let feature = significant(&node.children);
            if feature.len() != 3 || !matches!(feature[1].token, Token::Colon) { return None }
            let name = feature[0].ident()?.to_ascii_lowercase();
            let value = feature[2];
            if value.escaped { return None }
            let serialized = match name.as_str() {
                "prefers-color-scheme" => {
                    let scheme = value.ident()?.to_ascii_lowercase();
                    if !matches!(scheme.as_str(), "light" | "dark") { return None }
                    scheme
                }
                "min-width" | "max-width" => match &value.token {
                    Token::Dimension { value: number, unit, .. }
                        if number.is_finite() && *number >= 0.0
                            && matches!(unit.to_ascii_lowercase().as_str(), "px" | "em") => safe_token(&value.token).ok()?,
                    _ => return None,
                },
                _ => return None,
            };
            terms.push(format!("({name}: {serialized})"));
            cursor += 1;
        }
        if terms.is_empty() { return None }
        queries.push(terms.join(" and "));
    }
    Some(queries.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stable_sheet(input: &str) -> (String, CssReport) {
        let result = sanitize_stylesheet(input);
        assert_eq!(sanitize_stylesheet(&result.0).0, result.0, "not idempotent: {input:?}");
        assert!(result.0.len() <= MAX_CSS_BYTES);
        assert!(result.1.rules_kept <= MAX_CSS_RULES);
        assert!(!result.0.contains('<'));
        assert!(!result.0.contains('\\'));
        result
    }

    fn stable_declarations(input: &str) -> (String, CssReport) {
        let result = sanitize_declarations(input);
        assert_eq!(sanitize_declarations(&result.0).0, result.0, "not idempotent: {input:?}");
        assert!(result.0.len() <= MAX_CSS_BYTES);
        assert!(!result.0.contains('<'));
        assert!(!result.0.contains('\\'));
        result
    }

    #[test]
    fn every_allowlisted_property_and_display_is_retained() {
        // Inheritance is valid for each ordinary property; position/display
        // intentionally disallow it so they cannot inherit unsafe host values.
        for property in PROPERTIES {
            let value = match *property { "position" => "relative", "display" => "grid", _ => "inherit" };
            let input = format!("{property}:{value};");
            assert_eq!(stable_declarations(&input), (input.clone(), CssReport::default()), "{property}");
            assert_eq!(stable_sheet(&format!("p{{{input}}}")).0, format!(".ddc-canvas p{{{input}}}"));
        }
        for display in DISPLAYS {
            assert_eq!(stable_declarations(&format!("display:{display}")).0, format!("display:{display};"));
        }
        for position in ["static", "relative", "RELATIVE"] {
            assert_eq!(stable_declarations(&format!("position:{position} !IMPORTANT")).0,
                format!("position:{} !important;", position.to_ascii_lowercase()));
        }
    }

    #[test]
    fn preserves_layout_colors_strings_and_important() {
        for input in [
            "margin:1em 2px; padding-inline:3%; border:1px solid #123; border-radius:4px / 2px",
            "font:italic 16px / 1.4 Arial; font-family:'思源黑體', sans-serif",
            "grid-template-columns:[start] 1fr 2fr [end]; grid-template-areas:'a b'; gap:1rem",
            "color:#abcd; background-color:#12345678; opacity:0.5 !important",
            "text-decoration:underline; box-shadow:0 1px 2px rgba(0,0,0,0.2)",
            "background:linear-gradient(45deg, rgb(0 0 0 / 0.5), #fff)",
            "list-style:square inside; position:static; display:flex",
            "/* discarded */ COLOR : red /**/ ! important;",
        ] {
            let (output, report) = stable_declarations(input);
            assert!(!output.is_empty(), "{input}");
            assert_eq!(report, CssReport::default(), "{input}");
            assert!(!output.contains("/*"));
        }
        for function in FUNCTIONS {
            let argument = match *function {
                "linear-gradient" | "radial-gradient" | "repeating-linear-gradient" | "repeating-radial-gradient" => "red, blue",
                "rgb" | "rgba" => "1, 2, 3, 0.5",
                "hsl" | "hsla" | "hwb" => "30 20% 40%",
                "color" => "srgb 0.1 0.2 0.3",
                "color-mix" => "in srgb, red, blue",
                _ => "50% 0.1 0.2",
            };
            let (output, report) = stable_declarations(&format!("background:{function}({argument})"));
            assert!(!output.is_empty(), "{function}");
            assert_eq!(report, CssReport::default());
        }
    }

    #[test]
    fn rejects_properties_and_restricted_values() {
        for property in [
            "content", "--x", "top", "right", "bottom", "left", "z-index", "animation", "animation-name",
            "transition", "transform", "filter", "cursor", "behavior", "-moz-binding", "fill", "stroke",
            "background-attachment", "margin-unknown", "border-unknown", "flex-unknown", "grid-template-unknown",
            "outline-unknown", "place-unknown", "made-up",
        ] {
            let (output, report) = stable_declarations(&format!("{property}:red;color:blue"));
            assert_eq!(output, "color:blue;", "{property}");
            assert_eq!(report.declarations_dropped.get(&CssDropReason::Property), Some(&1));
        }
        for value in ["fixed", "absolute", "sticky", "inherit", "initial", "unset", "revert", "var(--p)", "relative static"] {
            assert!(stable_declarations(&format!("position:{value}")).0.is_empty(), "{value}");
        }
        for value in ["inherit", "run-in", "flow-root", "block flex", "var(--d)"] {
            assert!(stable_declarations(&format!("display:{value}")).0.is_empty(), "{value}");
        }
    }

    #[test]
    fn removes_fetches_escapes_and_unknown_functions_in_shared_declarations() {
        for value in [
            "url(https://evil.invalid/a)", "URL('https://evil.invalid/a')", "uRl(#local)",
            r"u\72l(https://evil.invalid)", "u/**/rl('https://evil.invalid')", "url/**/('https://evil.invalid')",
            "image-set('https://evil.invalid' 1x)", "image('https://evil.invalid')", "element(#x)",
            "cross-fade(red,blue)", "expression(alert(1))", "EXPRESSION(1)", "ex/**/pression(1)",
            "attr(data-secret)", "var(--x)", "env(safe-area-inset-top)", "-moz-binding", "behavior",
            "calc(1px + 2px)", "repeat(2,1fr)", "minmax(1px,1fr)", "unknown(1)",
            "linear-gradient(red, url(https://evil.invalid))", "rgb(var(--r),0,0)",
            r"r\65 d", "1e999px", "1e999", "1e999%", "12unknown", "red !im/**/portant",
            "red !important junk", "red !important !important", "red { color:blue }",
            "red @import 'https://evil.invalid'", "</style><script>alert(1)</script>",
            "'before</STYLE><script>alert(1)</script>'", r#"'a"b'"#,
        ] {
            let input = format!("background:{value};color:blue;");
            let (output, report) = stable_declarations(&input);
            assert_eq!(output, "color:blue;", "{value}");
            assert_eq!(report.declarations_dropped.values().sum::<usize>(), 1, "{value}");
            let (sheet, _) = stable_sheet(&format!("p{{{input}}}"));
            assert_eq!(sheet, ".ddc-canvas p{color:blue;}", "{value}");
        }
        assert!(stable_declarations("list-style:linear-gradient(red,blue)").0.is_empty());
        let (_, report) = stable_declarations("background:url(#local);background:URL('x');--x:url(x)");
        assert_eq!(report.declarations_dropped.get(&CssDropReason::Url), Some(&2));
        assert_eq!(report.declarations_dropped.get(&CssDropReason::Property), Some(&1));
    }

    #[test]
    fn selectors_are_scoped_and_root_aliases_are_idempotent() {
        for (input, expected) in [
            ("p", ".ddc-canvas p"), ("*", ".ddc-canvas *"),
            (".hero#main", ".ddc-canvas .hero#main"),
            ("ul > li + li ~ li", ".ddc-canvas ul > li + li ~ li"),
            ("h1, p, .中文", ".ddc-canvas h1, .ddc-canvas p, .ddc-canvas .中文"),
            ("html, body, :root", ".ddc-canvas, .ddc-canvas, .ddc-canvas"),
            ("HTML body > .hero", ".ddc-canvas > .hero"),
            ("body.dark p", ".ddc-canvas.dark p"),
            ("html body.dark > p", ".ddc-canvas.dark > p"),
            (".ddc-canvas", ".ddc-canvas"),
            (".ddc-canvas > p + p", ".ddc-canvas > p + p"),
            (".ddc-canvas-other p", ".ddc-canvas .ddc-canvas-other p"),
            ("p:not(.hidden)", ".ddc-canvas p:not(.hidden)"),
            ("p:not(body)", ".ddc-canvas p:not(body)"),
            ("p:nth-child(2n + 1)", ".ddc-canvas p:nth-child(2n+1)"),
            ("p:nth-of-type(even)", ".ddc-canvas p:nth-of-type(2n+0)"),
            (".a/**/.b", ".ddc-canvas .a.b"),
        ] {
            assert_eq!(stable_sheet(&format!("{input}{{color:red}}")).0, format!("{expected}{{color:red;}}"), "{input}");
        }
        for pseudo in PSEUDOS {
            assert_eq!(stable_sheet(&format!("p:{pseudo}{{color:red}}")).0,
                format!(".ddc-canvas p:{pseudo}{{color:red;}}"));
        }
        for argument in ["#x", "*", "p", ":hover"] {
            assert!(!stable_sheet(&format!("p:not({argument}){{color:red}}")).0.is_empty());
        }
    }

    #[test]
    fn rejects_selector_smuggling_nesting_and_scope_escape() {
        for selector in [
            "[data-secret]", "p[data-secret=x]", "p::before", "p:before", "p:has(a)", "a:visited",
            "p:focus", "p:unknown", "p:is(a)", "p:where(a)", "p:not(.a .b)", "p:not(.a.b)",
            "p:not(a,b)", "p:not(:not(a))", "p:nth-child(2n of .x)", "p:nth-child(garbage)",
            r".cl\61 ss", r"b\6f dy", "& .child", "svg|rect", ".a,", ",.a", "p >", ". x",
            "body + .outside", "html ~ p", ":root:hover + p", ".ddc-canvas + p", ".ddc-canvas ~ p",
            ".ddc-canvas#x + p", ".ddc-canvas:not(.x) ~ p", ".a body", ".a :root",
            "p, body + .outside", "p:nth-child(99999999999999999999999n)",
        ] {
            let (output, report) = stable_sheet(&format!("{selector}{{color:red}}"));
            assert!(output.is_empty(), "{selector}: {output}");
            assert_eq!(report.rules_dropped.get(&CssDropReason::Selector), Some(&1), "{selector}");
        }
        assert_eq!(stable_sheet(".a{& .b{color:red}} p{color:blue}").0, ".ddc-canvas p{color:blue;}");
    }

    #[test]
    fn media_is_the_only_at_rule_and_never_nests() {
        for condition in [
            "screen", "print", "screen, print", "(prefers-color-scheme: dark)",
            "(prefers-color-scheme: light)", "screen and (min-width: 600px)",
            "print and (max-width: 40em)", "(min-width: 1px) and (max-width: 2em)",
        ] {
            let (output, report) = stable_sheet(&format!("@media {condition}{{p{{color:red}}}}"));
            assert_eq!(output, format!("@media {condition}{{.ddc-canvas p{{color:red;}}}}"));
            assert_eq!(report.rules_kept, 2);
            assert!(report.rules_dropped.is_empty());
        }
        for condition in [
            "all", "speech", "not screen", "only screen", "screen or print", "screen and",
            "(orientation: landscape)", "(min-width: 1rem)", "(max-width: -1px)",
            "(min-width: 0)", "(min-width: 1e999px)", "(prefers-color-scheme: custom)",
            "(width > 1px)", "((min-width: 1px))", "screen,", r"scr\65 en",
        ] {
            let (output, report) = stable_sheet(&format!("@media {condition}{{p{{color:red}}}}"));
            assert!(output.is_empty(), "{condition}");
            assert_eq!(report.rules_dropped.get(&CssDropReason::OtherAtRule), Some(&1));
        }
        for (name, reason) in [
            ("import", CssDropReason::Import), ("font-face", CssDropReason::FontFace),
            ("namespace", CssDropReason::OtherAtRule), ("keyframes", CssDropReason::OtherAtRule),
            ("page", CssDropReason::OtherAtRule), ("layer", CssDropReason::OtherAtRule),
            ("container", CssDropReason::OtherAtRule), ("property", CssDropReason::OtherAtRule),
            ("supports", CssDropReason::OtherAtRule), ("scope", CssDropReason::OtherAtRule),
            ("charset", CssDropReason::OtherAtRule), ("unknown", CssDropReason::OtherAtRule),
        ] {
            for rejected in [format!("@{name} 'x';"), format!("@{name} x{{p{{color:red}}}}"), format!("@{} 'x';", name.to_ascii_uppercase())] {
                let (output, report) = stable_sheet(&format!("{rejected}p{{color:blue}}"));
                assert_eq!(output, ".ddc-canvas p{color:blue;}");
                assert_eq!(report.rules_dropped.get(&reason), Some(&1));
                let (output, report) = stable_sheet(&format!("@media screen{{{rejected}p{{color:blue}}}}"));
                assert_eq!(output, "@media screen{.ddc-canvas p{color:blue;}}");
                assert_eq!(report.rules_dropped.get(&reason), Some(&1));
            }
        }
        let (output, report) = stable_sheet("@media screen{@media print{p{color:red}}p{color:blue}}");
        assert_eq!(output, "@media screen{.ddc-canvas p{color:blue;}}");
        assert_eq!(report.rules_dropped.get(&CssDropReason::OtherAtRule), Some(&1));
    }

    #[test]
    fn size_rule_and_depth_limits_drop_excess_without_truncating_tokens() {
        let input = "p{color:red}".repeat(MAX_CSS_RULES + 1);
        let (output, report) = stable_sheet(&input);
        assert_eq!(output, ".ddc-canvas p{color:red;}".repeat(MAX_CSS_RULES));
        assert_eq!(report.rules_kept, MAX_CSS_RULES);
        assert_eq!(report.rules_dropped.get(&CssDropReason::OverLimit), Some(&1));
        let (output, report) = stable_sheet(&format!("@media screen{{{input}}}"));
        assert_eq!(report.rules_kept, MAX_CSS_RULES);
        assert!(output.ends_with("}}"));
        assert_eq!(report.rules_dropped.get(&CssDropReason::OverLimit), Some(&2));

        let value = "字".repeat(400);
        let input = format!("font-family:'{value}';").repeat(100);
        let (output, report) = stable_declarations(&input);
        assert!(!output.is_empty());
        assert!(report.declarations_dropped.get(&CssDropReason::OverLimit).is_some());
        assert!(output.ends_with(';'));
        let (sheet, report) = stable_sheet(&format!("@media screen{{p{{{input}}}}}"));
        assert!(!sheet.is_empty());
        assert!(report.declarations_dropped.get(&CssDropReason::OverLimit).is_some());

        // A single oversize declaration does not consume the following budget.
        let huge = "x".repeat(MAX_CSS_BYTES);
        let (output, report) = stable_declarations(&format!("font-family:'{huge}';color:red"));
        assert_eq!(output, "color:red;");
        assert_eq!(report.declarations_dropped.get(&CssDropReason::OverLimit), Some(&1));
        let (sheet, report) = stable_sheet(&format!(".{huge}{{color:red}}p{{color:blue}}"));
        assert_eq!(sheet, ".ddc-canvas p{color:blue;}");
        assert_eq!(report.rules_dropped.get(&CssDropReason::OverLimit), Some(&1));
        for input in [" ".repeat(MAX_CSS_INPUT_BYTES + 1), format!("{}{}", "(".repeat(4096), ")".repeat(4096))] {
            let (output, report) = stable_sheet(&input);
            assert!(output.is_empty());
            assert_eq!(report.rules_dropped.get(&CssDropReason::OverLimit), Some(&1));
            let (output, report) = stable_declarations(&input);
            assert!(output.is_empty());
            assert_eq!(report.declarations_dropped.get(&CssDropReason::OverLimit), Some(&1));
        }
        assert!(stable_sheet(&" ".repeat(MAX_CSS_INPUT_BYTES)).1.rules_dropped.is_empty());
    }

    #[test]
    fn malformed_and_fuzz_style_inputs_fail_closed_without_panics() {
        for input in [
            "p{color:red", "p{font-family:'unterminated}", "color:'x", "color:'x\ny'", "/*",
            "p{color:rgb(0,0,0}", "p{color:red}}", "([)]", "color:red\\", "color:\0red",
            "color:\u{1}red", "background:url(x y)", "color:'x\r'", "color:'x\x0c'",
        ] {
            assert!(stable_sheet(input).0.is_empty(), "{input:?}");
            assert!(stable_declarations(input).0.is_empty(), "{input:?}");
        }
        for input in ["color", "color red", "color:", ":red", "color:!important"] {
            let (output, report) = stable_declarations(input);
            assert!(output.is_empty());
            assert_eq!(report.declarations_dropped.values().sum::<usize>(), 1);
        }
        // Deterministic malformed-prefix and mixed-token corpus; no fuzz crate.
        for seed in [
            ".中文:hover{color:rgb(1,2,3)}", "@media screen{p{font-family:'字🙂'}}",
            "a:not(.x){background:linear-gradient(red,blue)}", r"p{background:u\72l('x')}",
        ] {
            for count in 0..=seed.chars().count() {
                let prefix: String = seed.chars().take(count).collect();
                stable_sheet(&prefix);
                stable_declarations(&prefix);
            }
        }
        let fragments = ["a", "字🙂", "{", "}", "(", ")", "[", "]", "'", "\"", "\\", "/*", "*/", ";", ":", "url", "@", "\n", "#", "1e999"];
        let mut state = 0x189_u32;
        for _ in 0..512 {
            let mut input = String::new();
            for _ in 0..24 {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                input.push_str(fragments[state as usize % fragments.len()]);
            }
            stable_sheet(&input);
            stable_declarations(&input);
        }
    }
}
