//! `@extern(module="m", name="f")` on functions and structs, for the Fang dialect (Fang's
//! docs/spec, "Calling JavaScript"). A function stands for a JavaScript function; a struct for a
//! class, whose values only JavaScript makes, and whose body-less methods are the class's own.
//!
//! `desugar` moves a struct's methods into an `impl` block before checking. What a declaration
//! names goes to `hir::Function::extern_js` and `hir::StructDef::extern_js`, which native code
//! generation does not read. Everything wrong with a declaration is F0307.

use super::{Checker, Signature};
use crate::hir::JsExtern;
use crate::types::{Ty, TyKind};
use lang_diag::{Diagnostic, Diagnostics, Span, codes};
use lang_syntax::ast;

fn bad(message: impl Into<String>, span: Span, label: &str) -> Diagnostic {
    Diagnostic::error(codes::BAD_JS_EXTERN, message, span, label)
}

fn extern_annotation(annotations: &[ast::Annotation]) -> Option<&ast::Annotation> {
    annotations.iter().find(|a| a.name.name == "extern")
}

/// Whether an `@extern` is of this kind rather than `@extern("symbol")`.
pub(super) fn is_js(annotation: &ast::Annotation) -> bool {
    annotation.args.iter().any(|a| a.keyword.is_some())
}

/// `@extern(module="m", name="f", new=True)`; `new` only on functions.
fn parse(annotation: &ast::Annotation, function: bool) -> Result<JsExtern, Diagnostic> {
    let (mut module, mut name, mut new) = (None, None, None);
    for arg in &annotation.args {
        let keyword = arg.keyword.as_ref().map(|k| k.name.as_str());
        match (keyword, &arg.value) {
            (Some("module"), ast::AnnotationValue::Str(text)) if module.is_none() && !text.is_empty() => {
                module = Some(text.clone())
            }
            (Some("name"), ast::AnnotationValue::Str(text)) if name.is_none() && is_path(text) => {
                name = Some(text.clone())
            }
            (Some("new"), ast::AnnotationValue::Bool(value)) if function && new.is_none() => new = Some(*value),
            _ => {
                let takes = if function { "`module`, `name` and `new`" } else { "`module` and `name`" };
                return Err(bad("this argument does not fit `@extern`", arg.span, "not allowed here").with_help(
                    format!("`@extern` takes {takes}: `module` and `name` are text, for example `@extern(module=\"chart.js\", name=\"Chart\")`"),
                ));
            }
        }
    }
    match (module, name) {
        (Some(module), Some(name)) => Ok(JsExtern { module, name, new: new == Some(true) }),
        _ => Err(bad(
            "`@extern` needs a `module` and a `name`",
            annotation.span,
            "for example `@extern(module=\"chart.js\", name=\"Chart\")`",
        )),
    }
}

/// An export's name, or a path from one: `Chart`, `default.defaults`.
fn is_path(text: &str) -> bool {
    text.split('.').all(is_name)
}

fn is_name(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// Check `@extern` on structs, and move their methods into `impl` blocks.
pub(super) fn desugar(module: &mut ast::Module, diags: &mut Diagnostics) {
    let mut impls = Vec::new();
    for item in &mut module.items {
        let ast::Item::Struct(decl) = item else { continue };
        let Some(annotation) = extern_annotation(&decl.annotations) else { continue };
        if let Err(diagnostic) = parse(annotation, false) {
            diags.push(diagnostic);
        }
        if let Some(other) = decl.annotations.iter().find(|a| a.name.name != "extern") {
            diags.push(bad(
                format!("`@{}` cannot be on an `@extern` struct", other.name.name),
                other.span,
                "remove this",
            ));
        }
        if let Some(param) = decl.generics.first() {
            diags.push(bad("an `@extern` struct cannot be generic", param.name.span, "remove the type parameters"));
        }
        for field in &decl.fields {
            diags.push(
                bad("an `@extern` struct has no fields", field.name.span, "only body-less methods")
                    .with_help("its values are JavaScript objects; declare the methods that read what you need"),
            );
        }
        decl.fields.clear();
        let mut methods = std::mem::take(&mut decl.methods);
        methods.retain(|method| {
            if method.has_body {
                diags.push(
                    bad("a method of an `@extern` struct has no body", method.name.span, "remove the body")
                        .with_help(format!("methods of your own go in `impl {}:`, after the struct", decl.name.name)),
                );
            } else if method.self_param.is_none() {
                diags.push(
                    bad("a method of an `@extern` struct takes `self`", method.name.span, "add `self`")
                        .with_help("declare a static function of the class as a `def` with its own `@extern`"),
                );
            } else if let Some(param) = method.generics.first() {
                diags.push(bad("an `@extern` method cannot be generic", param.name.span, "remove this"));
            } else {
                return true;
            }
            false
        });
        if methods.is_empty() || !decl.generics.is_empty() {
            continue;
        }
        impls.push(ast::Item::Impl(ast::ImplDecl {
            generics: Vec::new(),
            trait_name: None,
            target: decl.name.clone(),
            target_args: Vec::new(),
            methods,
        }));
    }
    module.items.extend(impls);
}

/// What an `@extern` struct stands for. Its declaration was checked by `desugar`.
pub(super) fn of_struct(decl: &ast::StructDecl) -> Option<JsExtern> {
    parse(extern_annotation(&decl.annotations)?, false).ok()
}

impl Checker<'_, '_> {
    /// What a function with `@extern(module=...)` stands for; `None` after reporting.
    pub(super) fn js_function(
        &mut self,
        function: &ast::Function,
        annotation: &ast::Annotation,
        signature: &Signature,
    ) -> Option<JsExtern> {
        let found = match parse(annotation, true) {
            Ok(found) => found,
            Err(diagnostic) => {
                self.error(diagnostic);
                return None;
            }
        };
        if function.has_body {
            self.error(
                bad("an `@extern` function has no body", function.name.span, "remove the body")
                    .with_help("the declaration ends after the return type: `def confetti(options: Options)`"),
            );
            return None;
        }
        if !self.js_signature(signature) {
            return None;
        }
        if found.new {
            let made = self.types.result_parts(signature.ret).map_or(signature.ret, |(ok, _)| ok);
            if !self.is_js_struct(made) {
                self.error(bad(
                    "an `@extern` function with `new=True` returns an `@extern` struct, or a `Result` of one",
                    signature.ret_span.unwrap_or(signature.name_span),
                    "not a JavaScript class",
                ));
                return None;
            }
        }
        Some(found)
    }

    /// What a body-less method of an `@extern` struct stands for: the method named by its own
    /// `@extern(name="...")`, or else its name in camel case. `None` for any other method.
    pub(super) fn js_method(&mut self, method: &ast::Function, target: Ty, signature: &Signature) -> Option<JsExtern> {
        if method.has_body || method.self_param.is_none() || !self.is_js_struct(target) {
            return None;
        }
        let mut name = camel(&method.name.name);
        for annotation in &method.annotations {
            match annotation.args.as_slice() {
                [ast::AnnotationArg { keyword: Some(k), value: ast::AnnotationValue::Str(text), .. }]
                    if annotation.name.name == "extern" && k.name == "name" && is_name(text) =>
                {
                    name = text.clone()
                }
                _ => {
                    self.error(bad(
                        "only `@extern(name=\"...\")` can be on a method of an `@extern` struct",
                        annotation.span,
                        "not allowed here",
                    ));
                    return None;
                }
            }
        }
        self.js_signature(signature).then(|| JsExtern { module: String::new(), name, new: false })
    }

    pub(super) fn is_js_struct(&self, ty: Ty) -> bool {
        self.struct_of(ty).is_some_and(|id| self.structs[id.0].extern_js.is_some())
    }

    fn js_signature(&mut self, signature: &Signature) -> bool {
        let mut ok = true;
        for param in &signature.params {
            if !self.js_type(param.ty, false, &mut Vec::new()) {
                let shown = self.display(param.ty);
                self.js_type_error(
                    format!("a value of type `{shown}` cannot be passed to JavaScript"),
                    param.hint_span,
                );
                ok = false;
            }
        }
        if !self.js_return(signature.ret, true, &mut Vec::new()) {
            let shown = self.display(signature.ret);
            self.js_type_error(
                format!("JavaScript cannot give a value of type `{shown}`"),
                signature.ret_span.unwrap_or(signature.name_span),
            );
            ok = false;
        }
        ok
    }

    fn js_type_error(&mut self, message: String, span: Span) {
        self.error(bad(message, span, "not supported").with_help(
            "numbers, `bool`, `str`, `list`, `tuple`, `dict[str, T]`, `T?`, functions, `json.Value`, `@extern` structs and structs of these can cross; a returned `Result` has the error type `Error`",
        ));
    }

    fn js_return(&self, ty: Ty, from_js: bool, seen: &mut Vec<Ty>) -> bool {
        match self.types.result_parts(ty) {
            Some((ok, error)) => {
                *self.types.kind(error) == TyKind::Dyn(self.builtin().error) && self.js_type(ok, from_js, seen)
            }
            None => self.js_type(ty, from_js, seen),
        }
    }

    /// Whether values of a type can go to JavaScript, or come from it. `seen` ends the recursion
    /// of structs that contain themselves.
    fn js_type(&self, ty: Ty, from_js: bool, seen: &mut Vec<Ty>) -> bool {
        match self.types.kind(ty).clone() {
            TyKind::Error | TyKind::None | TyKind::Bool | TyKind::Int | TyKind::Float | TyKind::Str => true,
            TyKind::List(item) | TyKind::FrozenList(item) | TyKind::Option(item) => self.js_type(item, from_js, seen),
            TyKind::Tuple(items) => items.iter().all(|t| self.js_type(*t, from_js, seen)),
            TyKind::Dict(key, value) | TyKind::FrozenDict(key, value) => {
                // With the value type `None`, it is a set.
                key == Ty::STR && value != Ty::NONE && self.js_type(value, from_js, seen)
            }
            TyKind::Func(params, ret) => {
                params.iter().all(|t| self.js_type(*t, !from_js, seen)) && self.js_return(ret, from_js, seen)
            }
            TyKind::Enum(_) => self.json_value_ty() == Some(ty),
            TyKind::Struct(id) => {
                let info = &self.structs[id.0];
                if info.extern_js.is_some() || seen.contains(&ty) {
                    return true;
                }
                // Elements and events of the page stand for the browser's objects.
                if info.fields.iter().any(|f| f.name == "__handle") {
                    return !from_js;
                }
                // The other standard types have an inside of their own, which means nothing there.
                if self.stdlib_modules.get(self.module_of(info.span)).copied().unwrap_or(false) {
                    return false;
                }
                seen.push(ty);
                let ok = info.fields.iter().all(|f| self.js_type(f.ty, from_js, seen));
                seen.pop();
                ok
            }
            _ => false,
        }
    }
}

/// `to_fixed` is `toFixed`.
fn camel(name: &str) -> String {
    let mut out = String::new();
    for (i, part) in name.split('_').filter(|p| !p.is_empty()).enumerate() {
        match part.chars().next() {
            Some(first) if i > 0 => {
                out.extend(first.to_uppercase());
                out.push_str(&part[first.len_utf8()..]);
            }
            _ => out.push_str(part),
        }
    }
    out
}
