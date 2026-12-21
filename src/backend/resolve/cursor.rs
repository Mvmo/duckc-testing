//! What is visible at the cursor in an editor.
//! For completion, an identifier with [`CURSOR_MARK`] is inserted at the cursor, and the phases record what they know when they reach it.

use super::symbol_table::SymbolTable;
use super::{
    BuiltinFunction, BuiltinType, DefId, LocalId, Namespace, Resolution, Resolutions, package_root,
};
use crate::source::{FileId, Span, Symbol, Symbols};

/// Part of the identifier at the cursor.
/// Starts with an uppercase letter, so that `<` before the cursor starts a component tag and not an HTML element.
pub(crate) const CURSOR_MARK: &str = "Duck__cursor__";

pub(crate) fn is_at_cursor(name: Symbol, symbols: &Symbols) -> bool {
    symbols.text(name).contains(CURSOR_MARK)
}

#[derive(Debug)]
pub(super) struct CursorScope {
    pub module: DefId,
    /// Outermost first.
    pub locals: Vec<LocalId>,
    /// Generic parameters and `Self`, outermost first.
    pub types: Vec<(Symbol, Resolution)>,
}

/// A name that can be used at the cursor.
#[derive(Clone, Debug)]
pub struct VisibleName {
    pub name: Symbol,
    pub namespace: Namespace,
    pub resolution: Resolution,
}

impl Resolutions {
    /// The names that are visible at the cursor, innermost scopes first, without shadowed ones.
    /// Empty if the cursor is not at the start of a path.
    pub fn visible_at_cursor(&self, symbols: &Symbols) -> Vec<VisibleName> {
        let Some(cursor) = &self.cursor else {
            return Vec::new();
        };

        let locals = cursor.locals.iter().rev().map(|local| VisibleName {
            name: self.locals[*local].name,
            namespace: Namespace::Value,
            resolution: Resolution::Local(*local),
        });

        let types = cursor
            .types
            .iter()
            .rev()
            .map(|(name, resolution)| VisibleName {
                name: *name,
                namespace: Namespace::Type,
                resolution: *resolution,
            });

        let package = package_root(&self.defs, cursor.module);
        let dependencies = self.packages.dependencies.get(&package);
        let dependencies = dependencies
            .into_iter()
            .flatten()
            .map(|(name, root)| VisibleName {
                name: *name,
                namespace: Namespace::Type,
                resolution: Resolution::Def(*root),
            });

        let builtins = BuiltinType::ALL.into_iter().map(|builtin| VisibleName {
            name: builtin.symbol(),
            namespace: Namespace::Type,
            resolution: Resolution::Builtin(builtin),
        });

        let parse_json = BuiltinFunction::ParseJson;
        let functions = std::iter::once(VisibleName {
            name: Symbol::PARSE_JSON,
            namespace: Namespace::Value,
            resolution: Resolution::BuiltinFunction(parse_json),
        });

        let mut found: Vec<VisibleName> = Vec::new();
        for visible in locals
            .chain(types)
            .chain(self.names_in(cursor.module, true, symbols))
            .chain(dependencies)
            .chain(builtins)
            .chain(functions)
        {
            let is_hidden = found
                .iter()
                .any(|other| other.name == visible.name && other.namespace == visible.namespace);
            if !is_hidden && visible.resolution != Resolution::Err {
                found.push(visible);
            }
        }

        found
    }

    /// Whether the code at `place` can use `resolution`, which it cannot if that is `private` to another module.
    pub fn is_visible_at(&self, resolution: Resolution, place: Span) -> bool {
        let Resolution::Def(def) = resolution else {
            return true;
        };

        let around = self
            .defs
            .iter_enumerated()
            .filter(|(_, data)| {
                data.span.file == place.file
                    && data.span.start <= place.start
                    && place.end <= data.span.end
            })
            .min_by_key(|(_, data)| data.span.end - data.span.start)
            .map(|(around, _)| around)
            .or_else(|| self.packages.by_file.get(&place.file).copied());
        around.is_none_or(|around| self.is_visible(def, around))
    }

    /// The names that can follow `::` in `file`.
    pub fn names_at_root_of(&self, file: FileId, symbols: &Symbols) -> Vec<VisibleName> {
        match self.packages.by_file.get(&file) {
            Some(package) => self.names_in(*package, false, symbols),
            None => Vec::new(),
        }
    }

    /// The names of a module, sorted. Imports are only visible inside the module.
    pub fn names_in(
        &self,
        module: DefId,
        with_imports: bool,
        symbols: &Symbols,
    ) -> Vec<VisibleName> {
        let Some(scope) = self.scopes.get(&module) else {
            return Vec::new();
        };

        let mut names: Vec<VisibleName> = scope
            .bindings
            .iter()
            .filter(|(_, binding)| with_imports || !binding.is_import)
            .filter(|((_, name), _)| !is_at_cursor(*name, symbols))
            .map(|((namespace, name), binding)| VisibleName {
                name: *name,
                namespace: *namespace,
                resolution: binding.resolution,
            })
            .collect();
        names.sort_by(|left, right| {
            let key = |visible: &VisibleName| (symbols.text(visible.name), visible.namespace as u8);
            key(left).cmp(&key(right))
        });

        names
    }
}

impl SymbolTable<'_> {
    pub(super) fn record_cursor(
        &mut self,
        name: Symbol,
        module: DefId,
        locals: &[(Symbol, LocalId)],
        types: &[(Symbol, Resolution)],
    ) {
        if is_at_cursor(name, self.symbols) {
            self.cursor = Some(CursorScope {
                module,
                locals: locals.iter().map(|(_, local)| *local).collect(),
                types: types.to_vec(),
            });
        }
    }
}
