//! Errors about unknown names, with suggestions.

use super::symbol_table::{Binding, SymbolTable, expected_for};
use super::{BuiltinType, DefId, DefKind, Namespace, Resolution};
use crate::diagnostics::spelling::similar;
use crate::diagnostics::{Diagnostic, Edit, Fix, Label, codes};
use crate::frontend::ast;
use crate::source::{Span, Symbol};

/// The maximum number of import suggestions.
const MAX_IMPORT_SUGGESTIONS: usize = 3;

impl SymbolTable<'_> {
    /// The names in `module`. Those of other modules only if they are not private.
    pub(super) fn names_in(
        &self,
        module: DefId,
        namespace: Namespace,
        user: Option<DefId>,
    ) -> Vec<Symbol> {
        let Some(scope) = self.scopes.get(&module) else {
            return Vec::new();
        };

        let is_usable = |binding: &Binding| match binding.resolution {
            Resolution::Def(def) => user == Some(module) || !self.private.contains(&def),
            _ => true,
        };

        let bindings = scope.bindings.iter();
        bindings
            .filter(|((found, _), binding)| *found == namespace && is_usable(binding))
            .map(|((_, name), _)| *name)
            .collect()
    }

    /// `known` contains the candidates for a suggestion.
    pub(super) fn report_unknown(
        &mut self,
        name: &ast::Ident,
        namespace: Namespace,
        module: Option<DefId>,
        known: &[Symbol],
    ) {
        if !self.first_report(name.span) {
            return;
        }

        let written = self.text(name.name);
        let (message, label) = match module {
            Some(module) => {
                let path = self
                    .path_from(name.span.file, module)
                    .unwrap_or_else(|| super::def_path(&self.defs, module, self.symbols));
                let place = if path == "::" {
                    "the package root".to_string()
                } else {
                    format!("module `{path}`")
                };

                (
                    format!("cannot find `{written}` in {place}"),
                    format!("not found in {place}"),
                )
            }
            None => (
                format!(
                    "cannot find {} `{}` in this scope",
                    expected_for(namespace).trim_start_matches("a "),
                    written
                ),
                "not found in this scope".to_string(),
            ),
        };

        let mut diagnostic =
            Diagnostic::error(codes::UNKNOWN_NAME, message, Label::new(name.span, label));
        let meant = similar(written, known.iter().map(|known| self.text(*known)));
        let is_other_case = |meant: &&str| meant.eq_ignore_ascii_case(written);
        if let Some(meant) = meant.first().filter(|meant| is_other_case(meant)) {
            diagnostic = diagnostic.with_correction(name.span, meant);
        } else if module.is_none() {
            let paths = self.importable_paths(name, namespace);
            diagnostic.help = import_suggestion(&paths);
            diagnostic = diagnostic.with_fixes(paths.iter().filter_map(|path| {
                let edit = self.import_edit(name.span, path)?;
                Some(Fix::new(format!("Import `{path}`"), edit))
            }));
        }

        if diagnostic.help.is_none()
            && let Some(meant) = meant.first()
        {
            diagnostic = diagnostic.with_correction(name.span, meant);
        }

        if diagnostic.help.is_none() && module.is_some() {
            diagnostic.help = if BuiltinType::from_symbol(name.name).is_some() {
                Some(format!("`{written}` can be used without a `use`"))
            } else {
                // An import can refer to a type or a value.
                let paths = [Namespace::Type, Namespace::Value]
                    .map(|namespace| self.importable_paths(name, namespace));
                let path = paths.iter().flatten().next();
                path.map(|path| format!("there is `{path}`"))
            };
        }

        if diagnostic.help.is_none()
            && module.is_none()
            && namespace == Namespace::Type
            && written.starts_with(char::is_lowercase)
        {
            diagnostic = diagnostic.with_help(format!("a tag starts with a dot: `.{written}`"));
        }

        self.diagnostics.push(diagnostic);
    }

    /// `count` instead of `self.count`.
    pub(super) fn report_without_self(&mut self, name: &ast::Ident) {
        if self.first_report(name.span) {
            let written = self.text(name.name);
            let diagnostic = Diagnostic::error(
                codes::UNKNOWN_NAME,
                format!("cannot find value `{written}` in this scope"),
                Label::new(name.span, "a member of `self`"),
            );

            let correction = format!("self.{written}");
            self.diagnostics
                .push(diagnostic.with_correction(name.span, &correction));
        }
    }

    /// The paths that could be imported for an unknown name.
    fn importable_paths(&self, name: &ast::Ident, namespace: Namespace) -> Vec<String> {
        let mut paths: Vec<String> = self
            .defs
            .iter_enumerated()
            .filter(|(_, data)| data.name == name.name && data.kind.namespace() == Some(namespace))
            .filter(|(_, data)| {
                data.parent
                    .is_some_and(|parent| self.defs[parent].kind == DefKind::Module)
            })
            .filter_map(|(def, _)| self.path_from(name.span.file, def))
            .collect();
        paths.sort();
        paths.dedup();
        paths.truncate(MAX_IMPORT_SUGGESTIONS);
        paths
    }

    /// Inserts `use path;` into the module that contains `user`, before its first import or item.
    fn import_edit(&self, user: Span, path: &str) -> Option<Edit> {
        let file = self
            .tree
            .modules
            .iter_enumerated()
            .flat_map(|(_, module)| &module.files)
            .find(|file| file.span.file == user.file)?;
        let mut items = &file.items;
        while let Some(inner) = items.iter().find_map(|item| match &item.kind {
            ast::ItemKind::Module(module) => {
                let is_around = item.span.start <= user.start && user.end <= item.span.end;
                module.items.as_ref().filter(|_| is_around)
            }
            _ => None,
        }) {
            items = inner;
        }

        let is_import = |item: &&ast::Item| {
            matches!(
                item.kind,
                ast::ItemKind::Use(_) | ast::ItemKind::GoImport(_)
            )
        };

        match items.iter().find(is_import) {
            Some(import) => Some(Edit::insert_before(import.span, format!("use {path};\n"))),
            None => {
                let first = items.first()?;
                Some(Edit::insert_before(first.span, format!("use {path};\n\n")))
            }
        }
    }
}

fn import_suggestion(paths: &[String]) -> Option<String> {
    match paths {
        [] => None,
        [path] => Some(format!(
            "a definition with this name exists; import it with `use {path};`"
        )),
        _ => Some(format!(
            "definitions with this name exist; import one of them: {}",
            paths
                .iter()
                .map(|path| format!("`use {path};`"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}
