//! `@component` structs, for the Fang dialect (Fang's docs/spec, "Components").
//!
//! Before checking, a struct marked `@component` is rewritten into ordinary code:
//! - it gets a `children: list[Html] = []` field unless it declares one;
//! - its `render`, `mount` and `unmount` methods move from `impl S:` into a generated
//!   `impl Component for S:`, which also lists the struct's props (its fields that are not
//!   `priv`) in `__props`;
//! - `impl Html for S` and `impl Display for S` are generated, both through `__h_comp(self)`,
//!   unless the struct already has its own `Display`.
//!
//! The generated code is parsed from text, added to the source map as `<component>`.

use lang_diag::{Diagnostic, Diagnostics, SourceMap, codes};
use lang_syntax::ast;

const LIFECYCLE: &[&str] = &["render", "mount", "unmount"];

/// Rewrite the `@component` structs of one module. Returns the file holding the generated
/// code, which belongs to the same module.
pub(super) fn desugar(
    module: &mut ast::Module,
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) -> Option<lang_diag::FileId> {
    let mut components = Vec::new();
    for item in &mut module.items {
        let ast::Item::Struct(decl) = item else { continue };
        let Some(position) = decl.annotations.iter().position(|a| a.name.name == "component") else { continue };
        let annotation = decl.annotations.remove(position);
        if !annotation.args.is_empty() {
            diags.push(Diagnostic::error(
                codes::BAD_ANNOTATION,
                "`@component` takes no arguments",
                annotation.span,
                "remove the arguments",
            ));
        }
        if !decl.generics.is_empty() {
            diags.push(Diagnostic::error(
                codes::NOT_SUPPORTED,
                format!("component `{}` cannot be generic", decl.name.name),
                decl.name.span,
                "a generic component",
            ));
            continue;
        }
        let derives_display = decl.annotations.iter().any(|a| {
            a.name.name == "derive"
                && a.args.iter().any(|arg| matches!(&arg.value, ast::AnnotationValue::Name(n) if n.name == "Display"))
        });
        components.push((decl.name.clone(), derives_display));
    }
    if components.is_empty() {
        return None;
    }

    let mut text = String::new();
    for (name, derives_display) in &components {
        let decl = module
            .items
            .iter()
            .find_map(|item| match item {
                ast::Item::Struct(d) if d.name.name == name.name => Some(d),
                _ => None,
            })
            .expect("the component struct");
        let mut props: Vec<String> = decl
            .fields
            .iter()
            .filter(|f| f.visibility != ast::Visibility::Priv)
            .map(|f| format!("{:?}", f.name.name))
            .collect();
        let has_children = decl.fields.iter().any(|f| f.name.name == "children");
        if !has_children {
            props.push("\"children\"".into());
        }
        let explicit_component = has_impl(module, "Component", &name.name);
        let has_render = module.items.iter().any(|item| {
            matches!(item, ast::Item::Impl(imp) if imp.target.name == name.name
                && (imp.trait_name.is_none() || imp.trait_name.as_ref().is_some_and(|t| t.name == "Component"))
                && imp.methods.iter().any(|m| m.name.name == "render"))
        });
        if !has_render {
            diags.push(
                Diagnostic::error(
                    codes::MISSING_REQUIRED_TRAIT,
                    format!("component `{}` has no `render` method", name.name),
                    name.span,
                    "needs `def render(self) -> Html`",
                )
                .with_help(format!("add `def render(self) -> Html:` to `impl {}:`", name.name)),
            );
        }
        let placeholder =
            if has_render { "" } else { "    def render(self) -> Html:\n        return __h_text(\"\")\n" };
        let explicit_display = *derives_display || has_impl(module, "Display", &name.name);
        let n = &name.name;
        if !explicit_component {
            text.push_str(&format!(
                "impl Component for {n}:\n    def __props(self) -> list[str]:\n        return [{}]\n{placeholder}\n",
                props.join(", ")
            ));
        }
        text.push_str(&format!(
            "impl Html for {n}:\n    def __node(self) -> StaticHtml:\n        return __h_comp(self)\n\n"
        ));
        if !explicit_display {
            text.push_str(&format!(
                "impl Display for {n}:\n    def to_str(self) -> str:\n        return __h_render(__h_comp(self))\n\n"
            ));
        }
        if !has_children {
            text.push_str(&format!("struct __Children{n}:\n    children: list[Html] = []\n\n"));
        }
    }
    let file = sources.add("<component>", text.clone());
    let tokens = lang_syntax::lex(file, &text, diags);
    let generated = lang_syntax::parse(&tokens, diags);

    for item in generated.items {
        match item {
            ast::Item::Struct(holder) => {
                let name = holder.name.name.trim_start_matches("__Children").to_string();
                if let Some(ast::Item::Struct(decl)) =
                    module.items.iter_mut().find(|i| matches!(i, ast::Item::Struct(d) if d.name.name == name))
                {
                    decl.fields.extend(holder.fields);
                }
            }
            other => module.items.push(other),
        }
    }

    for (name, _) in &components {
        // Move the lifecycle methods out of the inherent impls.
        let mut moved = Vec::new();
        for item in &mut module.items {
            if let ast::Item::Impl(imp) = item
                && imp.trait_name.is_none()
                && imp.target.name == name.name
            {
                let (lifecycle, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut imp.methods)
                    .into_iter()
                    .partition(|m| LIFECYCLE.contains(&m.name.name.as_str()));
                imp.methods = rest;
                moved.extend(lifecycle);
            }
        }
        let component_impl = module.items.iter_mut().find_map(|item| match item {
            ast::Item::Impl(imp)
                if imp.trait_name.as_ref().is_some_and(|t| t.name == "Component") && imp.target.name == name.name =>
            {
                Some(imp)
            }
            _ => None,
        });
        if let Some(component_impl) = component_impl {
            component_impl.methods.extend(moved);
        }
    }
    Some(file)
}

/// Whether the module has `impl Trait for Target`.
fn has_impl(module: &ast::Module, trait_name: &str, target: &str) -> bool {
    module.items.iter().any(|item| {
        matches!(item, ast::Item::Impl(imp)
            if imp.target.name == target && imp.trait_name.as_ref().is_some_and(|t| t.name == trait_name))
    })
}
