//! Markup f-strings, for the Fang dialect (Fang's docs/spec, "Markup f-strings").
//!
//! An f-string expected as `StaticHtml` or `Html` is parsed as markup
//! (`lang_syntax::markup`) and rewritten into ordinary code that is then checked as usual: an
//! element becomes `__h_el(tag, [name, value, ...], [children])`, text becomes `__h_text(...)`,
//! and a component tag `<Card title="x">...</Card>` becomes the call `Card(title="x",
//! children=[...])`, so props are checked like any keyword arguments. The `__h_` functions are
//! declared in `prelude_fang.lang` and implemented by Fang's JavaScript runtime.
//!
//! Each hole's type decides how it goes into the page: text is escaped; a `StaticHtml`, or any
//! `Html`, is put in as markup; a list or an option of those puts in each element, or nothing.
//! The type is learnt by checking the hole quietly first (`speculate`).

use super::{Checker, FnCx, Global, closest, error_expr};
use crate::hir;
use crate::types::{TraitId, Ty, TyKind};
use lang_diag::{Diagnostic, Span, codes};
use lang_syntax::ast;
use lang_syntax::markup::{self, AttrValue, Element, Node};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// The prelude's markup types.
#[derive(Clone, Copy, Debug)]
pub(super) struct MarkupTypes {
    static_html: Ty,
    html: Ty,
    html_trait: TraitId,
    component_trait: TraitId,
    /// `__h_text`, which makes a text node of a `str`.
    text: hir::FuncId,
}

/// The element, attribute and event tables (`html_data.txt`, Fang task P2.2).
struct HtmlData {
    global: HashSet<&'static str>,
    boolean: HashSet<&'static str>,
    url: HashSet<&'static str>,
    foreign: HashSet<&'static str>,
    /// Each element's own attributes.
    elements: HashMap<&'static str, HashSet<&'static str>>,
    /// For each event name, the event types a handler may take.
    events: HashMap<&'static str, Vec<&'static str>>,
}

fn html_data() -> &'static HtmlData {
    static DATA: OnceLock<HtmlData> = OnceLock::new();
    DATA.get_or_init(|| {
        let mut data = HtmlData {
            global: HashSet::new(),
            boolean: HashSet::new(),
            url: HashSet::new(),
            foreign: HashSet::new(),
            elements: HashMap::new(),
            events: HashMap::new(),
        };
        for line in include_str!("html_data.txt").lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (head, rest) = line.split_once(':').expect("a `head: names` line");
            let names = rest.split_whitespace();
            match head.split_once(' ') {
                Some(("element", name)) => {
                    data.elements.insert(name, names.collect());
                }
                Some(("event", ty)) => {
                    for event in names {
                        data.events.entry(event).or_default().push(ty);
                    }
                }
                _ => {
                    let set = match head {
                        "global" => &mut data.global,
                        "boolean" => &mut data.boolean,
                        "url" => &mut data.url,
                        "foreign" => &mut data.foreign,
                        "void" => continue,
                        other => panic!("unknown line `{other}:` in html_data.txt"),
                    };
                    set.extend(names);
                }
            }
        }
        data
    })
}

/// The names markup may use, for completion in the Fang dialect's language server, sorted: the
/// elements, or the attributes or events of one.
pub fn html_names() -> HtmlNames {
    let data = html_data();
    fn sorted<'a>(names: impl Iterator<Item = &'a &'static str>) -> Vec<&'static str> {
        let mut names: Vec<&str> = names.copied().collect();
        names.sort_unstable();
        names
    }
    HtmlNames {
        elements: data.elements.iter().map(|(name, own)| (*name, sorted(own.union(&data.global)))).collect(),
        foreign: sorted(data.foreign.iter()),
        events: data.events.iter().map(|(name, types)| (*name, types.clone())).collect(),
        boolean: sorted(data.boolean.iter()),
    }
}

/// See [`html_names`].
pub struct HtmlNames {
    /// Elements with the attributes they may have.
    pub elements: std::collections::BTreeMap<&'static str, Vec<&'static str>>,
    /// SVG and MathML elements, whose attributes are not checked.
    pub foreign: Vec<&'static str>,
    /// Events with the types of event their handlers may take.
    pub events: std::collections::BTreeMap<&'static str, Vec<&'static str>>,
    /// Attributes without a value.
    pub boolean: Vec<&'static str>,
}

/// The value of a boolean attribute that is present, which the runtime writes as the bare name.
const PRESENT: &str = "\u{0}";

fn ex(kind: ast::ExprKind, span: Span) -> ast::Expr {
    ast::Expr { kind, span }
}

fn name(text: &str, span: Span) -> ast::Expr {
    ex(ast::ExprKind::Name(text.to_string()), span)
}

fn string(text: &str, span: Span) -> ast::Expr {
    ex(ast::ExprKind::Str(text.to_string()), span)
}

fn call(callee: &str, args: Vec<ast::Expr>, span: Span) -> ast::Expr {
    let args = args.into_iter().map(|value| ast::Arg { name: None, value }).collect();
    ex(ast::ExprKind::Call { callee: Box::new(name(callee, span)), args }, span)
}

fn list(items: Vec<ast::Expr>, span: Span) -> ast::Expr {
    ex(ast::ExprKind::List(items), span)
}

/// `lambda: body`.
fn thunk(body: ast::Expr) -> ast::Expr {
    let span = body.span;
    ex(ast::ExprKind::Lambda { params: Vec::new(), body: Box::new(body) }, span)
}

/// Whether an expression reads nothing that can change: literals, names (locals, parameters
/// and constants), lambdas, and operators and f-strings made of those. Markup puts anything else
/// in as a function that the runtime runs again when what it reads changes.
fn is_fixed(expr: &ast::Expr) -> bool {
    use ast::ExprKind as K;
    match &expr.kind {
        K::Int(_) | K::Float(_) | K::Str(_) | K::Bool(_) | K::None | K::Name(_) | K::Lambda { .. } => true,
        K::FString(parts) => parts.iter().all(|p| match p {
            ast::FStringPart::Literal(_) => true,
            ast::FStringPart::Expr { expr, .. } => is_fixed(expr),
        }),
        K::Unary { operand, .. } => is_fixed(operand),
        K::Binary { lhs, rhs, .. } => is_fixed(lhs) && is_fixed(rhs),
        K::Tuple(items) | K::List(items) => items.iter().all(is_fixed),
        _ => false,
    }
}

/// The place an expression names, for `bind:` and `ref`: `self.field`, `a.b[i]`.
fn as_place(expr: &ast::Expr) -> Option<ast::Target> {
    let kind = match &expr.kind {
        ast::ExprKind::Attr { object, name } => {
            ast::TargetKind::Attr { object: (**object).clone(), field: name.clone() }
        }
        ast::ExprKind::Index { object, index } => {
            ast::TargetKind::Index { object: (**object).clone(), index: (**index).clone() }
        }
        _ => return None,
    };
    Some(ast::Target { kind, span: expr.span })
}

/// `place = value`, as an expression.
fn set_place(place: ast::Target, value: ast::Expr) -> ast::Expr {
    let span = place.span;
    ex(ast::ExprKind::SetPlace { target: Box::new(place), value: Box::new(value) }, span)
}

/// The last part of a type's name: `KeyboardEvent` for `dom.KeyboardEvent`.
fn short_name(shown: &str) -> &str {
    shown.rsplit('.').next().unwrap_or(shown)
}

/// The `fang.dom` struct for an element: `Input` for `<input>`.
fn element_struct(tag: &str) -> String {
    let mut chars = tag.chars();
    chars.next().map(|c| c.to_ascii_uppercase().to_string() + chars.as_str()).unwrap_or_default()
}

impl Checker<'_, '_> {
    pub(super) fn find_markup_types(&mut self) {
        let static_html = match self.globals.get("StaticHtml") {
            Some((Global::Struct(id), _)) => self.structs[id.0].ty,
            other => panic!("the Fang prelude must define StaticHtml, found {other:?}"),
        };
        let trait_named = |this: &Self, name: &str| match this.globals.get(name) {
            Some((Global::Trait(id), _)) => *id,
            other => panic!("the Fang prelude must define the trait {name}, found {other:?}"),
        };
        let html_trait = trait_named(self, "Html");
        let component_trait = trait_named(self, "Component");
        let html = self.types.dyn_(html_trait);
        let text = match self.globals.get("__h_text") {
            Some((Global::Function(id), _)) => *id,
            other => panic!("the Fang prelude must define __h_text, found {other:?}"),
        };
        self.markup = Some(MarkupTypes { static_html, html, html_trait, component_trait, text });
    }

    /// A `str` used as `Html` or `StaticHtml` is a text node, as it is in a markup hole:
    /// `Li(children=[text])`. `Err` gives the value back for any other type.
    pub(super) fn text_node(&mut self, value: hir::Expr, expected: Ty) -> Result<hir::Expr, hir::Expr> {
        let Some(m) = self.markup else { return Err(value) };
        if value.ty != Ty::STR || !self.is_markup_type(expected) {
            return Err(value);
        }
        let span = value.span;
        let node = hir::Expr { kind: hir::ExprKind::Call { func: m.text, args: vec![value] }, ty: m.static_html, span };
        Ok(match self.conversion(m.static_html, expected) {
            Some(conversion) => self.convert(node, conversion, expected),
            None => node,
        })
    }

    pub(super) fn is_component(&self, ty: Ty) -> bool {
        self.markup.is_some_and(|m| self.implements(ty, m.component_trait))
    }

    /// Whether an f-string expected as `ty` is markup.
    pub(super) fn is_markup_type(&self, ty: Ty) -> bool {
        self.markup.is_some_and(|m| ty == m.static_html || ty == m.html)
    }

    /// W0901: an f-string whose type is left to be `str` but which starts like markup.
    pub(super) fn warn_markup_as_str(&mut self, parts: &[ast::FStringPart], span: Span) {
        if self.markup.is_none() {
            return;
        }
        let Some(ast::FStringPart::Literal(first)) = parts.first() else { return };
        let first = first.trim_start();
        let looks_like_tag =
            first.starts_with('<') && first[1..].starts_with(|c: char| c.is_ascii_alphabetic()) && first.contains('>');
        let closes =
            parts.iter().any(|p| matches!(p, ast::FStringPart::Literal(t) if t.contains("</") || t.contains("/>")));
        if looks_like_tag && closes {
            self.diags.push(
                Diagnostic::warning(
                    codes::MARKUP_AS_STR,
                    "this f-string looks like markup, but it is a `str`",
                    span,
                    "a `str`, so its holes are not escaped as markup",
                )
                .with_help("give it a type to make it markup: `row: Html = f\"...\"`"),
            );
        }
    }

    pub(super) fn markup_fstring(
        &mut self,
        cx: &mut FnCx,
        parts: &[ast::FStringPart],
        span: Span,
        expected: Ty,
    ) -> hir::Expr {
        let types = self.markup.expect("markup types");
        let nodes = match markup::parse(parts) {
            Ok(nodes) => nodes,
            Err(error) => {
                let code = if error.attribute { codes::MARKUP_ATTRIBUTE } else { codes::MARKUP_SYNTAX };
                self.error(Diagnostic::error(code, error.message, span, "in this markup"));
                return error_expr(span);
            }
        };
        let mut lower = Lower { parts, span, is_static: expected == types.static_html, types, ok: true };
        let code = match nodes.as_slice() {
            [Node::Element(element)] if !element.is_component() => lower.element(self, cx, element),
            _ => {
                let children = lower.children(self, cx, &nodes);
                call("__h_frag", vec![list(children, span)], span)
            }
        };
        if !lower.ok {
            return error_expr(span);
        }
        self.expr(cx, &code, Some(types.static_html))
    }
}

/// Rewriting one f-string's markup into calls.
struct Lower<'p> {
    parts: &'p [ast::FStringPart],
    span: Span,
    /// The f-string is expected as `StaticHtml`.
    is_static: bool,
    types: MarkupTypes,
    ok: bool,
}

impl Lower<'_> {
    fn fail(&mut self, checker: &mut Checker, code: &'static str, message: String, span: Span, label: &str) {
        self.fail_help(checker, code, message, span, label, None);
    }

    fn fail_help(
        &mut self,
        checker: &mut Checker,
        code: &'static str,
        message: String,
        span: Span,
        label: &str,
        help: Option<&str>,
    ) {
        let mut diagnostic = Diagnostic::error(code, message, span, label);
        if let Some(help) = help {
            diagnostic = diagnostic.with_help(help);
        }
        checker.error(diagnostic);
        self.ok = false;
    }

    fn hole(&self, index: usize) -> &ast::FStringPart {
        &self.parts[index]
    }

    /// A hole's expression, or for one with a format spec or `!r`, an f-string of it alone.
    /// F-strings inside the hole that are list items, comprehension elements or branches of a
    /// conditional are markup too: `{[f"<li>{x}</li>" for x in xs]}`.
    fn hole_expr(&self, index: usize) -> ast::Expr {
        match self.hole(index) {
            ast::FStringPart::Expr { expr, spec: None, conversion: None } => self.markup_inside(expr.clone()),
            part @ ast::FStringPart::Expr { expr, .. } => ex(ast::ExprKind::FString(vec![part.clone()]), expr.span),
            ast::FStringPart::Literal(_) => unreachable!("a hole refers to an expression part"),
        }
    }

    /// The hole's expression as written: for props, and for `bind:` and `ref`, which name a place.
    fn hole_place(&self, index: usize) -> Option<ast::Expr> {
        match self.hole(index) {
            ast::FStringPart::Expr { expr, spec: None, conversion: None } => Some(expr.clone()),
            _ => None,
        }
    }

    /// Mark f-strings in a hole's lists, comprehensions and conditionals as markup, by passing
    /// them to `__h_static` (or `__h_html`), whose parameter makes them markup.
    fn markup_inside(&self, expr: ast::Expr) -> ast::Expr {
        let span = expr.span;
        match expr.kind {
            ast::ExprKind::FString(_) => {
                let wrapper = if self.is_static { "__h_static" } else { "__h_html" };
                call(wrapper, vec![expr], span)
            }
            ast::ExprKind::List(items) => {
                ex(ast::ExprKind::List(items.into_iter().map(|item| self.markup_inside(item)).collect()), span)
            }
            ast::ExprKind::ListComp { element, clauses } => {
                ex(ast::ExprKind::ListComp { element: Box::new(self.markup_inside(*element)), clauses }, span)
            }
            ast::ExprKind::IfElse { cond, then, otherwise } => ex(
                ast::ExprKind::IfElse {
                    cond,
                    then: Box::new(self.markup_inside(*then)),
                    otherwise: Box::new(self.markup_inside(*otherwise)),
                },
                span,
            ),
            kind => ex(kind, span),
        }
    }

    /// The type a hole has, learnt without reporting anything (it is checked again for real).
    fn type_of(&self, checker: &mut Checker, cx: &mut FnCx, expr: &ast::Expr) -> Ty {
        checker.speculate(|this| this.expr(cx, expr, None)).ty
    }

    fn children(&mut self, checker: &mut Checker, cx: &mut FnCx, nodes: &[Node]) -> Vec<ast::Expr> {
        let span = self.span;
        nodes
            .iter()
            .map(|node| match node {
                Node::Text(text) => call("__h_node", vec![call("__h_text", vec![string(text, span)], span)], span),
                Node::Hole(index) => {
                    let expr = self.hole_expr(*index);
                    self.warn_unkeyed(checker, &expr);
                    let ty = self.type_of(checker, cx, &expr);
                    let fixed = is_fixed(&expr);
                    let node = self.as_node(checker, expr, ty, 0);
                    if self.is_static || fixed {
                        node
                    } else {
                        call("__h_node", vec![call("__h_dyn", vec![thunk(node)], span)], span)
                    }
                }
                Node::Element(element) if element.is_component() => self.component(checker, cx, element),
                Node::Element(element) => call("__h_node", vec![self.element(checker, cx, element)], span),
            })
            .collect()
    }

    /// W0902: a comprehension of elements without `key=`, over a list that is filtered or
    /// reordered, so items would be matched by position.
    fn warn_unkeyed(&self, checker: &mut Checker, expr: &ast::Expr) {
        if self.is_static {
            return;
        }
        let ast::ExprKind::ListComp { element, clauses } = &expr.kind else { return };
        let reordered = clauses.iter().any(|c| {
            !c.conditions.is_empty()
                || matches!(&c.iter.kind, ast::ExprKind::Call { callee, .. }
                    if matches!(&callee.kind, ast::ExprKind::Name(n) if n == "sorted" || n == "reversed"))
        });
        if !reordered {
            return;
        }
        let markup = match &element.kind {
            ast::ExprKind::Call { args, .. } => args.first().map(|a| &a.value),
            _ => None,
        };
        let Some(ast::Expr { kind: ast::ExprKind::FString(parts), .. }) = markup else { return };
        let Ok(nodes) = markup::parse(parts) else { return };
        let keyed = matches!(nodes.as_slice(), [Node::Element(e)] if e.attrs.iter().any(|a| a.name == "key"));
        if !keyed {
            checker.diags.push(
                Diagnostic::warning(
                    codes::UNKEYED_LIST,
                    "this list is filtered or reordered, but its items have no `key=`",
                    expr.span,
                    "items are matched by position",
                )
                .with_help("add `key={...}` with a unique id to the item's top element, so items keep their state when the list changes"),
            );
        }
    }

    /// Code that puts a value of type `ty` in the page, as an `Html`.
    fn as_node(&mut self, checker: &mut Checker, value: ast::Expr, ty: Ty, depth: usize) -> ast::Expr {
        let span = value.span;
        let node = |inner: ast::Expr| call("__h_node", vec![inner], span);
        if ty == Ty::ERROR {
            return node(value);
        }
        if ty == Ty::STR {
            return node(call("__h_text", vec![value], span));
        }
        if ty == self.types.static_html || (checker.implements(ty, self.types.html_trait) && !self.is_dyn(checker, ty))
        {
            if self.is_static && checker.implements(ty, self.types.component_trait) {
                let shown = checker.display(ty);
                self.fail_help(
                    checker,
                    codes::NOT_STATIC,
                    format!("`StaticHtml` cannot contain the component `{shown}`, which may change"),
                    span,
                    "not static",
                    Some("change the return type to `Html`"),
                );
            }
            return node(value);
        }
        if self.is_dyn(checker, ty) {
            if self.is_static {
                let shown = checker.display(ty);
                self.fail_help(
                    checker,
                    codes::NOT_STATIC,
                    format!("`StaticHtml` cannot contain `{shown}`, which may not be static"),
                    span,
                    "not static",
                    Some("change the return type to `Html`, or pass a `StaticHtml`"),
                );
            }
            return node(value);
        }
        let item = format!("__h_item{}_{depth}", checker.generated);
        checker.generated += 1;
        let element = match checker.types.kind(ty).clone() {
            TyKind::List(elem) | TyKind::FrozenList(elem) => Some((elem, false)),
            TyKind::Option(elem) => Some((elem, true)),
            _ => None,
        };
        if let Some((elem, optional)) = element {
            let source = if optional { call("__h_some", vec![value], span) } else { value };
            let inner = self.as_node(checker, name(&item, span), elem, depth + 1);
            let clause = ast::CompClause {
                target: ast::Target { kind: ast::TargetKind::Name(ast::Ident { name: item, span }), span },
                iter: source,
                conditions: Vec::new(),
            };
            let comprehension = ex(ast::ExprKind::ListComp { element: Box::new(inner), clauses: vec![clause] }, span);
            return node(call("__h_frag", vec![comprehension], span));
        }
        if checker.displayable(ty) {
            let text = call("str", vec![value], span);
            return node(call("__h_text", vec![text], span));
        }
        let shown = checker.display(ty);
        self.fail_help(
            checker,
            codes::BAD_MARKUP_VALUE,
            format!("a `{shown}` cannot be put in markup"),
            span,
            "not text or markup",
            Some("markup takes text (anything with `Display`), `StaticHtml`, `Html`, or a list or option of those"),
        );
        node(value)
    }

    fn is_dyn(&self, checker: &Checker, ty: Ty) -> bool {
        ty == self.types.html || matches!(checker.types.kind(ty), TyKind::Dyn(_))
    }

    /// F0200 for an element HTML does not have.
    fn check_element(&mut self, checker: &mut Checker, tag: &str) {
        let data = html_data();
        if tag.contains('-') || data.elements.contains_key(tag) || data.foreign.contains(tag) {
            return;
        }
        let suggestion = closest(tag, data.elements.keys().copied().chain(data.foreign.iter().copied()));
        let help = match suggestion {
            Some(s) => format!(
                "did you mean `<{s}>`? Custom elements have a `-` in their name; components start with a capital letter"
            ),
            None => "custom elements have a `-` in their name; components start with a capital letter".to_string(),
        };
        self.fail_help(
            checker,
            codes::UNKNOWN_ELEMENT,
            format!("unknown element `<{tag}>`"),
            self.span,
            "not an HTML element",
            Some(&help),
        );
    }

    /// F0200 for an attribute the element does not have.
    fn check_attribute(&mut self, checker: &mut Checker, tag: &str, attr: &str) {
        let data = html_data();
        let Some(own) = data.elements.get(tag) else { return };
        if attr.starts_with("data-") || attr.starts_with("aria-") || data.global.contains(attr) || own.contains(attr) {
            return;
        }
        let help = if let Some(event) = attr.strip_prefix("on").filter(|e| data.events.contains_key(e)) {
            format!("handlers are attached with `on:{event}={{function}}`")
        } else {
            match closest(attr, own.iter().copied().chain(data.global.iter().copied())) {
                Some(s) => format!("did you mean `{s}`?"),
                None => "`data-*` and `aria-*` attributes are allowed on any element".into(),
            }
        };
        self.fail_help(
            checker,
            codes::UNKNOWN_ELEMENT,
            format!("`<{tag}>` has no attribute `{attr}`"),
            self.span,
            "unknown attribute",
            Some(&help),
        );
    }

    /// `__h_el(tag, [name, value, ...], [children])`, wrapped in the calls that add what changes:
    /// `__h_attr`, `__h_class`, `__h_style`, `__h_on0`/`__h_on1`, `__h_bind`, `__h_ref`, `__h_key`.
    fn element(&mut self, checker: &mut Checker, cx: &mut FnCx, element: &Element) -> ast::Expr {
        let span = self.span;
        let tag = element.tag.as_str();
        self.check_element(checker, tag);
        let mut attrs = Vec::new();
        // Each is a function name and the arguments after the node.
        let mut wrappers: Vec<(&'static str, Vec<ast::Expr>)> = Vec::new();
        let mut key = None;
        let input_type = element.attrs.iter().find_map(|a| match (&a.name[..], &a.value) {
            ("type", AttrValue::Text(t)) => Some(t.clone()),
            _ => None,
        });
        for attr in &element.attrs {
            let namespaced = attr.name.split_once(':').filter(|(ns, _)| *ns != "xlink" && *ns != "xml");
            if let Some((namespace, local)) = namespaced {
                match namespace {
                    "on" | "bind" if self.is_static => {
                        let what = if namespace == "on" { "event handlers" } else { "bindings" };
                        self.fail_help(
                            checker,
                            codes::NOT_STATIC,
                            format!("`StaticHtml` cannot contain {what} (`{}`)", attr.name),
                            span,
                            "not static",
                            Some("change the return type to `Html`"),
                        );
                    }
                    "on" => {
                        if let Some(w) = self.handler(checker, cx, local, &attr.value) {
                            wrappers.push(w);
                        }
                    }
                    "bind" => {
                        if let Some(w) = self.binding(checker, cx, tag, input_type.as_deref(), local, &attr.value) {
                            wrappers.push(w);
                        }
                    }
                    "class" => {
                        let value = match &attr.value {
                            AttrValue::Present => ex(ast::ExprKind::Bool(true), span),
                            AttrValue::Hole(index) => self.hole_expr(*index),
                            AttrValue::Text(_) => {
                                self.fail(
                                    checker,
                                    codes::NOT_BOOL,
                                    format!("`{}` needs a `bool`: `{}={{condition}}`", attr.name, attr.name),
                                    span,
                                    "not a `bool`",
                                );
                                continue;
                            }
                        };
                        let ty = self.type_of(checker, cx, &value);
                        if ty != Ty::BOOL && ty != Ty::ERROR {
                            let shown = checker.display(ty);
                            self.fail(
                                checker,
                                codes::NOT_BOOL,
                                format!(
                                    "`{}` adds or removes a class, so it needs a `bool`, found `{shown}`",
                                    attr.name
                                ),
                                value.span,
                                "not a `bool`",
                            );
                        }
                        wrappers.push(("__h_class", vec![string(local, span), thunk(value)]));
                    }
                    "style" => {
                        let value = match &attr.value {
                            AttrValue::Text(text) => string(text, span),
                            AttrValue::Hole(index) => {
                                let expr = self.hole_expr(*index);
                                let ty = self.type_of(checker, cx, &expr);
                                if ty == Ty::STR || ty == Ty::ERROR { expr } else { call("str", vec![expr], span) }
                            }
                            AttrValue::Present => {
                                self.fail(
                                    checker,
                                    codes::MARKUP_ATTRIBUTE,
                                    format!("`{}` needs a value", attr.name),
                                    span,
                                    "no value",
                                );
                                continue;
                            }
                        };
                        wrappers.push(("__h_style", vec![string(local, span), thunk(value)]));
                    }
                    other => {
                        self.fail_help(
                            checker,
                            codes::MARKUP_ATTRIBUTE,
                            format!("unknown attribute prefix `{other}:` in `{}`", attr.name),
                            span,
                            "unknown prefix",
                            Some("the prefixes are `on:`, `bind:`, `class:` and `style:`"),
                        );
                    }
                }
                continue;
            }
            match attr.name.as_str() {
                "key" => {
                    key = Some(match &attr.value {
                        AttrValue::Text(text) => string(text, span),
                        AttrValue::Hole(index) => self.hole_expr(*index),
                        AttrValue::Present => ex(ast::ExprKind::Bool(true), span),
                    });
                    continue;
                }
                "ref" if self.is_static => {
                    self.fail_help(
                        checker,
                        codes::NOT_STATIC,
                        "`StaticHtml` cannot contain `ref`".into(),
                        span,
                        "not static",
                        Some("change the return type to `Html`"),
                    );
                    continue;
                }
                "ref" => {
                    if let Some(w) = self.reference(checker, cx, tag, &attr.value) {
                        wrappers.push(w);
                    }
                    continue;
                }
                _ => {}
            }
            self.check_attribute(checker, tag, &attr.name);
            let value = match &attr.value {
                AttrValue::Present => string(PRESENT, span),
                AttrValue::Text(text) => string(text, span),
                AttrValue::Hole(index) => {
                    let expr = self.hole_expr(*index);
                    let ty = self.type_of(checker, cx, &expr);
                    let fixed = is_fixed(&expr);
                    let value = self.attr_value(checker, &attr.name, expr, ty);
                    if !self.is_static && !fixed {
                        wrappers.push(("__h_attr", vec![string(&attr.name, span), thunk(value)]));
                        ex(ast::ExprKind::None, span)
                    } else {
                        value
                    }
                }
            };
            attrs.push(string(&attr.name, span));
            attrs.push(value);
        }
        let children = self.children(checker, cx, &element.children);
        let mut node = call("__h_el", vec![string(tag, span), list(attrs, span), list(children, span)], span);
        for (function, mut args) in wrappers {
            args.insert(0, node);
            node = call(function, args, span);
        }
        if let Some(key) = key {
            node = call("__h_key", vec![node, key], span);
        }
        node
    }

    fn attr_value(&mut self, checker: &mut Checker, attr: &str, value: ast::Expr, ty: Ty) -> ast::Expr {
        let span = value.span;
        let data = html_data();
        let boolean = data.boolean.contains(attr);
        if ty == Ty::ERROR {
            return value;
        }
        if ty == Ty::BOOL {
            // Present when true, left out when false.
            return ex(
                ast::ExprKind::IfElse {
                    cond: Box::new(value),
                    then: Box::new(string(PRESENT, span)),
                    otherwise: Box::new(ex(ast::ExprKind::None, span)),
                },
                span,
            );
        }
        if boolean {
            let shown = checker.display(ty);
            self.fail(
                checker,
                codes::NOT_BOOL,
                format!("`{attr}` is present or absent, so its value must be a `bool`, found `{shown}`"),
                span,
                "not a `bool`",
            );
            return value;
        }
        let text = if ty == Ty::STR || checker.types.option_inner(ty) == Some(Ty::STR) {
            value
        } else if checker.displayable(ty) {
            call("str", vec![value], span)
        } else {
            let shown = checker.display(ty);
            self.fail(
                checker,
                codes::BAD_MARKUP_VALUE,
                format!("a `{shown}` cannot be the value of `{attr}`"),
                span,
                "not text",
            );
            return value;
        };
        if data.url.contains(attr) && ty == Ty::STR {
            return call("__h_url", vec![text], span);
        }
        text
    }

    /// `on:event={handler}`: `__h_on0` for a handler that takes nothing, `__h_on1` for one that
    /// takes the event, whose type must fit the event (the `event` lines of `html_data.txt`).
    fn handler(
        &mut self,
        checker: &mut Checker,
        cx: &mut FnCx,
        event: &str,
        value: &AttrValue,
    ) -> Option<(&'static str, Vec<ast::Expr>)> {
        let span = self.span;
        let AttrValue::Hole(index) = value else {
            self.fail_help(
                checker,
                codes::MARKUP_ATTRIBUTE,
                format!("`on:{event}` needs a function: `on:{event}={{handler}}`"),
                span,
                "not a function",
                Some("handlers are functions, not JavaScript text"),
            );
            return None;
        };
        let data = html_data();
        let types = data.events.get(event);
        if types.is_none() && !event.contains('-') {
            let help = closest(event, data.events.keys().copied()).map_or_else(
                || "custom events have a `-` in their name".to_string(),
                |s| format!("did you mean `on:{s}`?"),
            );
            self.fail_help(
                checker,
                codes::UNKNOWN_ELEMENT,
                format!("unknown event `{event}`"),
                span,
                "not a DOM event",
                Some(&help),
            );
            return None;
        }
        let handler = self.hole_expr(*index);
        let ty = self.type_of(checker, cx, &handler);
        if ty == Ty::ERROR {
            return Some(("__h_on0", vec![string(event, span), handler]));
        }
        let TyKind::Func(params, _) = checker.types.kind(ty).clone() else {
            let shown = checker.display(ty);
            self.fail_help(
                checker,
                codes::BAD_MARKUP_VALUE,
                format!("`on:{event}` needs a function, found `{shown}`"),
                handler.span,
                "not a function",
                Some("pass a method (`self.save`) or a lambda (`lambda: self.select(item)`)"),
            );
            return None;
        };
        match params.as_slice() {
            [] => Some(("__h_on0", vec![string(event, span), handler])),
            [param] => {
                let shown = checker.display(*param);
                let short = short_name(&shown);
                let fits = short == "Event" || types.is_some_and(|t| t.contains(&short));
                if !fits {
                    let wanted = types.map_or("Event".to_string(), |t| {
                        t.iter().map(|t| format!("`{t}`")).collect::<Vec<_>>().join(" or ")
                    });
                    self.fail(
                        checker,
                        codes::BAD_MARKUP_VALUE,
                        format!("a handler for `{event}` takes {wanted}, but this one takes `{shown}`"),
                        handler.span,
                        "wrong event type",
                    );
                    return None;
                }
                Some(("__h_on1", vec![string(event, span), handler]))
            }
            _ => {
                self.fail(
                    checker,
                    codes::BAD_MARKUP_VALUE,
                    format!("a handler takes nothing or the event, but this one takes {} arguments", params.len()),
                    handler.span,
                    "too many parameters",
                );
                None
            }
        }
    }

    /// `bind:property={place}`: `__h_bind(node, property, lambda: place, lambda: place = ...)`,
    /// with the type rules of the spec's "Forms and binding" table (F0306).
    fn binding(
        &mut self,
        checker: &mut Checker,
        cx: &mut FnCx,
        tag: &str,
        input_type: Option<&str>,
        property: &str,
        value: &AttrValue,
    ) -> Option<(&'static str, Vec<ast::Expr>)> {
        let span = self.span;
        let expr = match value {
            AttrValue::Hole(index) => self.hole_place(*index),
            _ => None,
        };
        let Some(expr) = expr else {
            self.fail(
                checker,
                codes::BAD_BINDING,
                format!("`bind:{property}` needs a field: `bind:{property}={{self.field}}`"),
                span,
                "not a field",
            );
            return None;
        };
        let Some(place) = as_place(&expr) else {
            self.fail_help(
                checker,
                codes::BAD_BINDING,
                format!("`bind:{property}` needs a field it can set, not a value"),
                expr.span,
                "not a field",
                Some("bind to a field, such as `self.draft` or `self.form.email`"),
            );
            return None;
        };
        let ty = self.type_of(checker, cx, &expr);
        if ty == Ty::ERROR {
            return None;
        }
        let shown = checker.display(ty);
        let numeric = matches!(input_type, Some("number" | "range"));
        let problem = match property {
            "value" => {
                if !matches!(tag, "input" | "textarea" | "select") {
                    Some(format!("`bind:value` works on `<input>`, `<textarea>` and `<select>`, not `<{tag}>`"))
                } else if ty == Ty::STR {
                    None
                } else if ty == Ty::INT || ty == Ty::FLOAT {
                    (!numeric || tag != "input").then(|| {
                        format!("`bind:value` to a `{shown}` needs `<input type=\"number\">` or `type=\"range\"`")
                    })
                } else {
                    Some(format!("`bind:value` needs a `str`, `int` or `float` field, found `{shown}`"))
                }
            }
            "checked" => (ty != Ty::BOOL || tag != "input")
                .then(|| format!("`bind:checked` needs a `bool` field on a checkbox, found `{shown}` on `<{tag}>`")),
            "group" => {
                // A `str`, or an enum whose variants have no fields: each radio's `value` names one.
                let unit_enum = match checker.types.kind(ty) {
                    TyKind::Enum(id) => checker.enums[id.0].variants.iter().all(|v| v.fields.is_empty()),
                    _ => false,
                };
                ((ty != Ty::STR && !unit_enum) || tag != "input").then(|| {
                    format!(
                        "`bind:group` needs a `str` field, or an enum without fields, on radio buttons, found `{shown}` on `<{tag}>`"
                    )
                })
            }
            "files" => {
                let fits = match checker.types.kind(ty) {
                    TyKind::List(elem) => short_name(&checker.display(*elem)) == "File",
                    _ => false,
                };
                (!fits || tag != "input").then(|| {
                    format!("`bind:files` needs a `list[File]` field on `<input type=\"file\">`, found `{shown}`")
                })
            }
            other => Some(format!(
                "unknown binding `bind:{other}`; the bindings are `value`, `checked`, `group` and `files`"
            )),
        };
        if let Some(message) = problem {
            self.fail(checker, codes::BAD_BINDING, message, expr.span, "cannot bind this");
            return None;
        }
        let write = thunk(set_place(place, call("__h_bind_value", Vec::new(), span)));
        Some(("__h_bind", vec![string(property, span), thunk(expr), write]))
    }

    /// `ref={self.field}`: the field, of type `X?` for the element's `fang.dom` struct `X`, is
    /// set to the element once it exists.
    fn reference(
        &mut self,
        checker: &mut Checker,
        cx: &mut FnCx,
        tag: &str,
        value: &AttrValue,
    ) -> Option<(&'static str, Vec<ast::Expr>)> {
        let span = self.span;
        let expr = match value {
            AttrValue::Hole(index) => self.hole_place(*index),
            _ => None,
        };
        let Some((expr, place)) = expr.and_then(|e| as_place(&e).map(|p| (e, p))) else {
            self.fail(
                checker,
                codes::BAD_BINDING,
                "`ref` needs a field: `ref={self.field}`".into(),
                span,
                "not a field",
            );
            return None;
        };
        let ty = self.type_of(checker, cx, &expr);
        if ty == Ty::ERROR {
            return None;
        }
        let wanted = element_struct(tag);
        let fits = checker.types.option_inner(ty).is_some_and(|inner| {
            let shown = checker.display(inner);
            let short = short_name(&shown);
            short == wanted || short == "Element"
        });
        if !fits {
            let shown = checker.display(ty);
            self.fail_help(
                checker,
                codes::BAD_BINDING,
                format!("`ref` on `<{tag}>` needs a field of type `{wanted}?`, found `{shown}`"),
                expr.span,
                "wrong type",
                Some(&format!(
                    "declare it as `priv {}: {wanted}? = None`, with `from fang.dom import {wanted}`",
                    "field"
                )),
            );
            return None;
        }
        let write = thunk(set_place(place, call("__h_ref_value", Vec::new(), span)));
        Some(("__h_ref", vec![write]))
    }

    /// `Card(title="x", children=[...])`, as an `Html`. In `Html`, a component whose props
    /// read values is made again when they change (the runtime then updates the existing one).
    fn component(&mut self, checker: &mut Checker, cx: &mut FnCx, element: &Element) -> ast::Expr {
        let span = self.span;
        let mut segments = element.tag.split('.');
        let first = segments.next().unwrap_or_default();
        let mut callee = name(first, span);
        for segment in segments {
            callee = ex(
                ast::ExprKind::Attr { object: Box::new(callee), name: ast::Ident { name: segment.to_string(), span } },
                span,
            );
        }
        let mut key = None;
        let mut fixed = true;
        let mut args: Vec<ast::Arg> = Vec::new();
        for attr in &element.attrs {
            let value = match &attr.value {
                AttrValue::Present => ex(ast::ExprKind::Bool(true), span),
                AttrValue::Text(text) => string(text, span),
                // Whether an f-string is markup depends on the prop's type.
                AttrValue::Hole(index) => self.hole_place(*index).unwrap_or_else(|| self.hole_expr(*index)),
            };
            if attr.name == "key" {
                key = Some(value);
                continue;
            }
            if attr.name.contains(':') {
                self.fail_help(
                    checker,
                    codes::BAD_MARKUP_VALUE,
                    format!("components take props, not `{}`", attr.name),
                    span,
                    "not a prop",
                    Some("pass a function as a prop, such as `on_save={self.save}`"),
                );
                continue;
            }
            fixed &= is_fixed(&value);
            args.push(ast::Arg { name: Some(ast::Ident { name: attr.name.clone(), span }), value });
        }
        if !element.children.is_empty() {
            let children = self.children(checker, cx, &element.children);
            args.push(ast::Arg {
                name: Some(ast::Ident { name: "children".into(), span }),
                value: list(children, span),
            });
        }
        if !element.tag.contains('.') {
            self.check_props(checker, &element.tag, &args);
        }
        let component = ex(ast::ExprKind::Call { callee: Box::new(callee), args }, span);
        if self.is_static {
            let ty = self.type_of(checker, cx, &component);
            if ty != Ty::ERROR && ty != self.types.static_html {
                let shown = checker.display(ty);
                self.fail_help(
                    checker,
                    codes::NOT_STATIC,
                    format!("`StaticHtml` cannot contain `<{}>`, which gives `{shown}`", element.tag),
                    span,
                    "not static",
                    Some("change the return type to `Html`"),
                );
            }
        }
        let mut node = call("__h_node", vec![component], span);
        if !self.is_static && !fixed {
            node = call("__h_node", vec![call("__h_dyn", vec![thunk(node)], span)], span);
        }
        if let Some(key) = key {
            node = call("__h_node", vec![call("__h_key", vec![node, key], span)], span);
        }
        node
    }

    /// F0300 and F0301 for a `@component` struct's props, listing the props it has.
    fn check_props(&mut self, checker: &mut Checker, tag: &str, args: &[ast::Arg]) {
        let Some(&(Global::Struct(id), _)) = checker.globals.get(tag) else { return };
        let ty = checker.structs[id.0].ty;
        if !checker.implements(ty, self.types.component_trait) {
            return;
        }
        let fields: Vec<(String, bool, bool)> =
            checker.structs[id.0].fields.iter().map(|f| (f.name.clone(), f.private, f.default.is_some())).collect();
        let props: Vec<&str> = fields.iter().filter(|f| !f.1 && f.0 != "children").map(|f| f.0.as_str()).collect();
        let listed = if props.is_empty() {
            format!("`{tag}` has no props")
        } else {
            format!(
                "the props of `{tag}` are {}",
                props.iter().map(|p| format!("`{p}`")).collect::<Vec<_>>().join(", ")
            )
        };
        for arg in args {
            let Some(arg_name) = &arg.name else { continue };
            match fields.iter().find(|f| f.0 == arg_name.name) {
                Some((_, true, _)) => self.fail_help(
                    checker,
                    codes::PRIV_PROP,
                    format!("`{}` is `priv` state of `{tag}`, so markup cannot set it", arg_name.name),
                    arg.value.span,
                    "a `priv` field",
                    Some(&listed),
                ),
                Some(_) => {}
                None => {
                    let help = match closest(&arg_name.name, props.iter().copied()) {
                        Some(s) => format!("did you mean `{s}`? {listed}"),
                        None => listed.clone(),
                    };
                    self.fail_help(
                        checker,
                        codes::BAD_MARKUP_VALUE,
                        format!("`{tag}` has no prop `{}`", arg_name.name),
                        arg.value.span,
                        "unknown prop",
                        Some(&help),
                    );
                }
            }
        }
        for (field, private, has_default) in &fields {
            if !private && !has_default && !args.iter().any(|a| a.name.as_ref().is_some_and(|n| &n.name == field)) {
                self.fail_help(
                    checker,
                    codes::BAD_MARKUP_VALUE,
                    format!("`<{tag}>` needs the prop `{field}`"),
                    self.span,
                    "missing prop",
                    Some(&listed),
                );
            }
        }
    }
}
