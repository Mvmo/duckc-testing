//! Warnings about unused names.

use super::symbol_table::SymbolTable;
use super::{DefKind, Resolution};
use crate::collections::FxHashSet;
use crate::diagnostics::{Diagnostic, Label, codes};
use crate::source::{Span, Symbol};

impl SymbolTable<'_> {
    /// Warns about unused locals. Parameters are excluded, because callbacks often have to accept ones they do not need.
    pub(super) fn warn_unused_locals(&mut self) {
        let mut used = FxHashSet::default();
        for reference in &self.references {
            if let Resolution::Local(local) = reference.resolution
                && reference.span != self.locals[local].span
            {
                used.insert(local);
            }
        }

        // Names with an error need no second message.
        let with_error: FxHashSet<Span> = self
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.primary.span)
            .collect();
        for (local, data) in self.locals.iter_enumerated() {
            if used.contains(&local)
                || with_error.contains(&data.span)
                || self.used_in_go.contains(&local)
                || self.parameters.contains(&local)
                || self.symbols.text(data.name).starts_with('_')
            {
                continue;
            }

            let name = self.symbols.text(data.name);
            self.diagnostics.push(
                Diagnostic::warning(
                    codes::UNUSED_VARIABLE,
                    format!("`{name}` is never used"),
                    Label::new(data.span, "unused variable"),
                )
                .with_help(format!(
                    "remove it, or call it `_{name}` if that is on purpose"
                )),
            );
        }
    }

    /// Warns about unused `private` items. Others can be used by another package or program.
    pub(super) fn warn_unused_items(&mut self) {
        let mut unused = self.private.clone();
        for reference in &self.references {
            if let Resolution::Def(def) = reference.resolution
                && reference.span != self.defs[def].name_span
            {
                unused.remove(&def);
            }
        }

        for def in unused {
            let data = &self.defs[def];
            // The method that a call refers to is only known with types.
            let name = self.symbols.text(data.name);
            if matches!(data.kind, DefKind::Method { .. }) || name.starts_with('_') {
                continue;
            }

            self.diagnostics.push(
                Diagnostic::warning(
                    codes::UNUSED_ITEM,
                    format!("{} `{name}` is never used", data.kind.describe()),
                    Label::new(
                        data.name_span,
                        "private, and nothing in this module uses it",
                    ),
                )
                .with_help("remove it, or remove `private` if others should use it"),
            );
        }
    }

    pub(super) fn warn_unused_imports(&mut self) {
        let used = self.used_imports.take();
        let mut imports: Vec<(Span, Symbol)> = self
            .scopes
            .values()
            .flat_map(|scope| scope.bindings.iter())
            .filter(|(_, binding)| binding.is_import && binding.resolution != Resolution::Err)
            .filter(|(_, binding)| !used.contains(&binding.span))
            .map(|((_, name), binding)| (binding.span, *name))
            .collect();
        imports.sort_by_key(|(span, _)| super::reference_key(*span));
        imports.dedup_by_key(|(span, _)| *span);

        for (span, name) in imports {
            let name = self.symbols.text(name);
            self.diagnostics.push(
                Diagnostic::warning(
                    codes::UNUSED_IMPORT,
                    format!("`{name}` is imported but never used"),
                    Label::new(span, "unused import"),
                )
                .with_help("remove it from the `use` item"),
            );
        }
    }
}
