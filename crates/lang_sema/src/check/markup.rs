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

use super::{Checker, FnCx, Global, error_expr};
use crate::hir;
use crate::types::{TraitId, Ty, TyKind};
use lang_diag::{Diagnostic, Span, codes};
use lang_syntax::ast;
use lang_syntax::markup::{self, AttrValue, Element, Node};

/// The prelude's markup types.
#[derive(Clone, Copy, Debug)]
pub(super) struct MarkupTypes {
    static_html: Ty,
    html: Ty,
    html_trait: TraitId,
}

/// Elements of HTML and the common SVG ones. A name with a `-` is a custom element.
const ELEMENTS: &[&str] = &[
    "a",
    "abbr",
    "address",
    "area",
    "article",
    "aside",
    "audio",
    "b",
    "base",
    "bdi",
    "bdo",
    "blockquote",
    "body",
    "br",
    "button",
    "canvas",
    "caption",
    "cite",
    "code",
    "col",
    "colgroup",
    "data",
    "datalist",
    "dd",
    "del",
    "details",
    "dfn",
    "dialog",
    "div",
    "dl",
    "dt",
    "em",
    "embed",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "i",
    "iframe",
    "img",
    "input",
    "ins",
    "kbd",
    "label",
    "legend",
    "li",
    "link",
    "main",
    "map",
    "mark",
    "menu",
    "meta",
    "meter",
    "nav",
    "noscript",
    "object",
    "ol",
    "optgroup",
    "option",
    "output",
    "p",
    "picture",
    "pre",
    "progress",
    "q",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "script",
    "search",
    "section",
    "select",
    "slot",
    "small",
    "source",
    "span",
    "strong",
    "style",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "time",
    "title",
    "tr",
    "track",
    "u",
    "ul",
    "var",
    "video",
    "wbr", // SVG
    "svg",
    "g",
    "path",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "rect",
    "text",
    "tspan",
    "defs",
    "use",
    "symbol",
    "clipPath",
    "mask",
    "pattern",
    "linearGradient",
    "radialGradient",
    "stop",
    "image",
    "foreignObject",
    "marker",
    "filter",
    "desc",
];

/// Attributes that are present or absent; a value for one must be a `bool`.
const BOOLEAN_ATTRIBUTES: &[&str] = &[
    "allowfullscreen",
    "async",
    "autofocus",
    "autoplay",
    "checked",
    "controls",
    "default",
    "defer",
    "disabled",
    "formnovalidate",
    "hidden",
    "inert",
    "ismap",
    "itemscope",
    "loop",
    "multiple",
    "muted",
    "nomodule",
    "novalidate",
    "open",
    "playsinline",
    "readonly",
    "required",
    "reversed",
    "selected",
];

/// Attributes holding a URL: a value from a hole is checked at run time (`javascript:` URLs are
/// replaced).
const URL_ATTRIBUTES: &[&str] = &["href", "src", "action", "formaction", "poster", "cite", "data", "xlink:href"];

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
        let html = self.types.dyn_(html_trait);
        self.markup = Some(MarkupTypes { static_html, html, html_trait });
    }

    /// Whether an f-string expected as `ty` is markup.
    pub(super) fn is_markup_type(&self, ty: Ty) -> bool {
        self.markup.is_some_and(|m| ty == m.static_html || ty == m.html)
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
                    let ty = self.type_of(checker, cx, &expr);
                    self.as_node(checker, expr, ty, 0)
                }
                Node::Element(element) if element.is_component() => self.component(checker, cx, element),
                Node::Element(element) => call("__h_node", vec![self.element(checker, cx, element)], span),
            })
            .collect()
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

    /// `__h_el(tag, [name, value, ...], [children])`.
    fn element(&mut self, checker: &mut Checker, cx: &mut FnCx, element: &Element) -> ast::Expr {
        let span = self.span;
        if !element.tag.contains('-') && !ELEMENTS.contains(&element.tag.as_str()) {
            self.fail_help(
                checker,
                codes::UNKNOWN_ELEMENT,
                format!("unknown element `<{}>`", element.tag),
                span,
                "not an HTML element",
                Some("custom elements have a `-` in their name; components start with a capital letter"),
            );
        }
        let mut attrs = Vec::new();
        for attr in &element.attrs {
            if let Some((namespace, _)) = attr.name.split_once(':')
                && namespace != "xlink"
                && namespace != "xml"
            {
                let message = if self.is_static {
                    format!("`StaticHtml` cannot contain `{}`: events and bindings need `Html`", attr.name)
                } else {
                    format!("`{}` needs components with state, which are not built yet (Fang Phase 3)", attr.name)
                };
                let code = if self.is_static { codes::NOT_STATIC } else { codes::NOT_SUPPORTED };
                self.fail(checker, code, message, span, "not available here");
                continue;
            }
            let value = match &attr.value {
                AttrValue::Present => string(PRESENT, span),
                AttrValue::Text(text) => string(text, span),
                AttrValue::Hole(index) => {
                    let expr = self.hole_expr(*index);
                    let ty = self.type_of(checker, cx, &expr);
                    self.attr_value(checker, &attr.name, expr, ty)
                }
            };
            attrs.push(string(&attr.name, span));
            attrs.push(value);
        }
        let children = self.children(checker, cx, &element.children);
        call("__h_el", vec![string(&element.tag, span), list(attrs, span), list(children, span)], span)
    }

    fn attr_value(&mut self, checker: &mut Checker, attr: &str, value: ast::Expr, ty: Ty) -> ast::Expr {
        let span = value.span;
        let boolean = BOOLEAN_ATTRIBUTES.contains(&attr);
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
        if URL_ATTRIBUTES.contains(&attr) && ty == Ty::STR {
            return call("__h_url", vec![text], span);
        }
        text
    }

    /// `Card(title="x", children=[...])`, as an `Html`.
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
        let mut args: Vec<ast::Arg> = element
            .attrs
            .iter()
            .map(|attr| {
                let value = match &attr.value {
                    AttrValue::Present => ex(ast::ExprKind::Bool(true), span),
                    AttrValue::Text(text) => string(text, span),
                    AttrValue::Hole(index) => self.hole_expr(*index),
                };
                ast::Arg { name: Some(ast::Ident { name: attr.name.clone(), span }), value }
            })
            .collect();
        if !element.children.is_empty() {
            let children = self.children(checker, cx, &element.children);
            args.push(ast::Arg {
                name: Some(ast::Ident { name: "children".into(), span }),
                value: list(children, span),
            });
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
        call("__h_node", vec![component], span)
    }
}
