//! `@route` components and `css` literals, for the Fang dialect (Fang's docs/spec, "Routing" and
//! "Styles").
//!
//! `@route("/notes/{id}")` on a `@component` struct gives it a URL. Its fields are bound as the
//! parameters of an `@http` route are (`path_binding` and `query_binding` in `http.rs`), so a
//! path type that the server accepts is accepted in the browser too. Nothing is generated:
//! the checked routes are listed in `hir::Program::routes` for Fang's code generator.

use super::{Checker, Dialect, Global, closest, error_expr};
use crate::hir;
use crate::types::StructId;
use lang_diag::{Diagnostic, Span, codes};
use lang_syntax::ast;

impl<'m> Checker<'_, 'm> {
    /// A `css` literal: its text goes to `hir::Program::stylesheets`.
    pub(super) fn css_literal(&mut self, text: &str, text_span: Span, span: Span) -> hir::Expr {
        let Some(&(Global::Struct(id), _)) = self.globals.get("Css") else { return error_expr(span) };
        // A literal in generic or speculatively checked code is checked more than once.
        let index = self.stylesheets.iter().position(|s| s.span == text_span).unwrap_or_else(|| {
            self.stylesheets.push(hir::Stylesheet { text: text.to_string(), span: text_span });
            self.stylesheets.len() - 1
        });
        let number = hir::Expr { kind: hir::ExprKind::Int(index as i64), ty: crate::types::Ty::INT, span };
        hir::Expr { kind: hir::ExprKind::StructNew { id, fields: vec![number] }, ty: self.structs[id.0].ty, span }
    }

    pub(super) fn check_component_routes(&mut self) {
        if self.dialect != Dialect::Fang {
            return;
        }
        let items: Vec<(StructId, &'m ast::StructDecl)> = self.struct_items.clone();
        for (id, decl) in items {
            let mut found = decl.annotations.iter().filter(|a| a.name.name == "route");
            let Some(annotation) = found.next() else { continue };
            if let Some(second) = found.next() {
                self.route_error("a component has one `@route`", second.span, "second one", None);
                continue;
            }
            self.enter_module(self.module_of(decl.name.span));
            let Some(route) = self.component_route(id, decl, annotation) else { continue };
            if let Some(first) = self.component_routes.iter().find(|r| r.path == route.path).map(|r| r.span) {
                self.error(
                    Diagnostic::error(
                        codes::BAD_ROUTE,
                        format!("two components have the route `{}`", route.path),
                        route.span,
                        "declared again here",
                    )
                    .with_label(first, "first declared here"),
                );
                continue;
            }
            self.component_routes.push(route);
        }
    }

    /// The route of an annotated component, or `None` after reporting why not.
    fn component_route(
        &mut self,
        id: StructId,
        decl: &'m ast::StructDecl,
        annotation: &ast::Annotation,
    ) -> Option<hir::Route> {
        let span = annotation.span;
        let ty = self.structs[id.0].ty;
        if !self.is_component(ty) {
            self.route_error(
                format!("`@route` is on `{}`, which is not a component", decl.name.name),
                span,
                "not a component",
                Some("add `@component` to the struct"),
            );
            return None;
        }
        let [ast::AnnotationArg { keyword: None, value: ast::AnnotationValue::Str(path), .. }, options @ ..] =
            annotation.args.as_slice()
        else {
            self.route_error(
                "`@route` takes a path",
                span,
                "not a path",
                Some("for example `@route(\"/notes/{id}\")`, or `@route(\"*\")` for the page shown when nothing else matches"),
            );
            return None;
        };
        let prerender = match options {
            [] => false,
            [
                ast::AnnotationArg {
                    keyword: Some(ast::Ident { name, .. }),
                    value: ast::AnnotationValue::Bool(value),
                    ..
                },
            ] if name == "prerender" => *value,
            _ => {
                self.route_error(
                    "after its path, `@route` takes only `prerender`",
                    span,
                    "not `prerender=True`",
                    Some("for example `@route(\"/about\", prerender=True)`"),
                );
                return None;
            }
        };
        if prerender && (path == "*" || path.contains('{')) {
            self.route_error(
                format!("`{path}` cannot be prerendered: it stands for many addresses"),
                span,
                "has `prerender=True`",
                Some("a prerendered page has a path without `{name}` parts"),
            );
            return None;
        }
        let names = if path == "*" { Vec::new() } else { self.path_names(path, span)? };
        for name in &names {
            let field = decl.fields.iter().find(|f| f.name.name == *name);
            if field.is_some_and(|f| f.visibility != ast::Visibility::Priv) {
                continue;
            }
            let public = decl.fields.iter().filter(|f| f.visibility != ast::Visibility::Priv);
            let mut diagnostic = Diagnostic::error(
                codes::ROUTE_FIELD,
                format!("the path has `{{{name}}}`, but `{}` has no field `{name}` to put it in", decl.name.name),
                span,
                format!("`{{{name}}}` is not used"),
            );
            if let Some(field) = field {
                diagnostic =
                    diagnostic.with_label(field.name.span, "this field is `priv`, so it cannot come from the URL");
            } else {
                let close = closest(name, public.map(|f| f.name.name.as_str()).filter(|n| *n != "children"));
                diagnostic = diagnostic.with_help(match close {
                    Some(close) => format!("did you mean `{{{close}}}`?"),
                    None => format!("add the field, for example `{name}: str`"),
                });
            }
            self.error(diagnostic);
            return None;
        }
        let mut fields = Vec::new();
        for (index, field) in decl.fields.iter().enumerate() {
            let name = &field.name.name;
            let (field_ty, hint) = (self.structs[id.0].fields[index].ty, field.ty.span);
            let source = if names.contains(name) {
                self.path_binding(name, field_ty, hint)?;
                hir::RouteField::Path
            } else if field.visibility != ast::Visibility::Priv
                && self.query_scalar(field_ty).is_some_and(|(_, optional)| optional || field.default.is_some())
            {
                self.query_binding(name, field_ty, field.default.as_ref())?;
                hir::RouteField::Query
            } else if field.default.is_some() {
                hir::RouteField::Default
            } else {
                let shown = self.display(field_ty);
                self.route_error(
                    format!("cannot tell where field `{name}` comes from"),
                    hint,
                    format!("a `{shown}` with no default"),
                    Some("a routed component's field is a `{name}` in the path, or has a default or type `T?`, which is read from the query if it is text, a number or a `bool`"),
                );
                return None;
            };
            fields.push(source);
        }
        Some(hir::Route { path: path.clone(), component: id, fields, prerender, span })
    }
}
