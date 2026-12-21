//! Step 2: `use` items. Imports can depend on each other (`use X::{Y}; use Y::Z;`), so they are retried until a round makes no progress.
//! The rest is reported.

use super::symbol_table::{ImportRequest, SymbolTable};
use super::{DefKind, Namespace, Resolution};
use crate::diagnostics::{Diagnostic, Label, codes};
use crate::frontend::ast;

pub(super) fn resolve_imports(tables: &mut SymbolTable<'_>) {
    let mut pending = std::mem::take(&mut tables.imports);
    loop {
        let before = pending.len();
        pending.retain(|request| !try_import(tables, request, false));

        if pending.is_empty() || pending.len() == before {
            break;
        }
    }

    for request in &pending {
        try_import(tables, request, true);
    }
}

/// Returns `false` if the first segment is still unknown and `report` is off.
fn try_import(tables: &mut SymbolTable<'_>, request: &ImportRequest<'_>, report: bool) -> bool {
    let segments: Vec<&ast::Ident> = request
        .prefix
        .iter()
        .copied()
        .chain([request.name])
        .collect();
    let Some((first, rest)) = segments.split_first() else {
        return true;
    };

    tables.record_cursor(first.name, request.module, &[], &[]);

    let scope_module = if request.is_rooted {
        tables.package_root(request.module)
    } else {
        request.module
    };

    // `use name;` imports from the current scope, so it can also refer to a value.
    let namespaces: &[Namespace] = if rest.is_empty() {
        &[Namespace::Type, Namespace::Value]
    } else {
        &[Namespace::Type]
    };

    let found = namespaces.iter().find_map(|namespace| {
        tables
            .lookup_in_module(scope_module, *namespace, first.name, !request.is_rooted)
            .or_else(|| tables.lookup_universal(request.module, *namespace, first.name))
    });

    let Some(mut resolution) = found else {
        if !report {
            return false;
        }

        tables.report_unknown(first, Namespace::Type, None, &[]);
        bind_failed(tables, request);
        return true;
    };

    tables.record(first.span, resolution);

    if rest.is_empty() {
        tables.bind_import(request.module, Namespace::Type, request.name, resolution);
        return true;
    }

    let mut previous = *first;
    for segment in &rest[..rest.len() - 1] {
        resolution = tables.resolve_member(resolution, previous, segment, Namespace::Type);
        tables.record(segment.span, resolution);
        tables.check_visible(segment, resolution, request.module);
        previous = segment;
    }

    import_from(tables, request, resolution, previous);
    true
}

/// Binds the last segment of an import, looked up in the resolved prefix.
fn import_from(
    tables: &mut SymbolTable<'_>,
    request: &ImportRequest<'_>,
    owner: Resolution,
    owner_name: &ast::Ident,
) {
    let name = request.name;
    let module = match owner {
        Resolution::Def(def) if tables.defs[def].kind == DefKind::Module => def,
        Resolution::Err => {
            tables.record(name.span, Resolution::Err);
            bind_failed(tables, request);
            return;
        }
        _ => {
            let found = tables.describe_resolution(owner);
            tables.push_diagnostic(Diagnostic::error(
                codes::WRONG_KIND_OF_NAME,
                format!(
                    "`use` can only import from modules, but `{}` is a {found}",
                    tables.text(owner_name.name)
                ),
                Label::new(owner_name.span, "not a module"),
            ));

            tables.record(name.span, Resolution::Err);
            bind_failed(tables, request);
            return;
        }
    };

    if tables.missing_modules.contains(&module) {
        tables.record(name.span, Resolution::Err);
        bind_failed(tables, request);
        return;
    }

    let mut imported_any = false;
    for namespace in [Namespace::Type, Namespace::Value] {
        if let Some(resolution) = tables.lookup_in_module(module, namespace, name.name, false) {
            // A name can exist in both namespaces. Go-to-definition prefers the type.
            if !imported_any {
                tables.record(name.span, resolution);
                tables.check_visible(name, resolution, request.module);
            }

            tables.bind_import(request.module, namespace, name, resolution);
            imported_any = true;
        }
    }

    if !imported_any {
        let mut known = tables.names_in(module, Namespace::Value, None);
        known.extend(tables.names_in(module, Namespace::Type, None));
        tables.report_unknown(name, Namespace::Value, Some(module), &known);
        tables.record(name.span, Resolution::Err);
        bind_failed(tables, request);
    }
}

/// Binds the name to an error, so uses of a failed import are not reported.
fn bind_failed(tables: &mut SymbolTable<'_>, request: &ImportRequest<'_>) {
    for namespace in [Namespace::Type, Namespace::Value] {
        tables.bind_import(request.module, namespace, request.name, Resolution::Err);
    }
}
