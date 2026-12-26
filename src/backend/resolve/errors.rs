//! Everything name resolution reports. The other files say when something is wrong, this one says what it is called.

use super::modules::SymbolTable;
use super::{
    Binding, BuiltinType, DefId, DefKind, Local, LocalId, Namespace, Resolution, reference_key,
};
use crate::collections::FxHashSet;
use crate::diagnostics::{Diagnostic, Edit, Fix, Label, codes, similar};
use crate::frontend::ast;
use crate::source::{FileId, Span, Symbol};

/// The maximum number of import suggestions.
const MAX_IMPORT_SUGGESTIONS: usize = 3;

impl Namespace {
    /// What was expected where a name of this namespace belongs.
    pub(super) fn expected(self) -> &'static str {
        match self {
            Namespace::Type => "a type",
            Namespace::Value => "a value",
        }
    }
}

impl SymbolTable<'_> {
    /// Adds an error, unless its name already has one.
    fn report(&mut self, diagnostic: Diagnostic) {
        if self.reported.insert(diagnostic.primary.span) {
            self.diagnostics.push(diagnostic);
        }
    }
}

// Names that are not found

impl SymbolTable<'_> {
    /// `known` contains the candidates for a suggestion.
    pub(super) fn report_unknown(
        &mut self,
        name: &ast::Ident,
        namespace: Namespace,
        module: Option<DefId>,
        known: &[Symbol],
    ) {
        let written = self.symbols.text(name.name);
        let (message, label) = match module {
            Some(module) => {
                let path = self
                    .path_from(name.span.file, module)
                    .unwrap_or_else(|| self.result.def_path(module, self.symbols));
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
                    namespace.expected().trim_start_matches("a "),
                    written
                ),
                "not found in this scope".to_string(),
            ),
        };

        let mut diagnostic =
            Diagnostic::error(codes::UNKNOWN_NAME, message, Label::new(name.span, label));

        let meant = similar(written, known.iter().map(|known| self.symbols.text(*known)));
        let is_other_case = |meant: &&str| meant.eq_ignore_ascii_case(written);
        if let Some(meant) = meant.first().filter(|meant| is_other_case(meant)) {
            diagnostic = diagnostic.with_correction(name.span, meant);
        } else if module.is_none() {
            let paths = self.importable_paths(name, namespace);
            diagnostic.help = match paths.as_slice() {
                [] => None,
                [path] => Some(format!(
                    "a definition with this name exists; import it with `use {path};`"
                )),
                _ => {
                    let imports: Vec<String> =
                        paths.iter().map(|path| format!("`use {path};`")).collect();
                    let imports = imports.join(", ");
                    Some(format!(
                        "definitions with this name exist; import one of them: {imports}"
                    ))
                }
            };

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
                let paths = Namespace::BOTH.map(|namespace| self.importable_paths(name, namespace));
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

        self.report(diagnostic);
    }

    /// `count` instead of `self.count`.
    pub(super) fn report_without_self(&mut self, name: &ast::Ident) {
        let written = self.symbols.text(name.name);
        self.report(
            Diagnostic::error(
                codes::UNKNOWN_NAME,
                format!("cannot find value `{written}` in this scope"),
                Label::new(name.span, "a member of `self`"),
            )
            .with_correction(name.span, &format!("self.{written}")),
        );
    }

    /// The candidates for a suggestion: the names in `module`, and private ones only if `user` is that module.
    pub(super) fn known_names(
        &self,
        module: DefId,
        namespace: Namespace,
        user: Option<DefId>,
    ) -> Vec<Symbol> {
        let Some(scope) = self.result.scopes.get(&module) else {
            return Vec::new();
        };

        let is_usable = |binding: &Binding| match binding.resolution {
            Resolution::Def(def) => user == Some(module) || !self.result.private.contains(&def),
            _ => true,
        };

        let bindings = scope.bindings.iter();
        bindings
            .filter(|((found, _), binding)| *found == namespace && is_usable(binding))
            .map(|((_, name), _)| *name)
            .collect()
    }

    /// The paths that could be imported for an unknown name.
    fn importable_paths(&self, name: &ast::Ident, namespace: Namespace) -> Vec<String> {
        let mut paths: Vec<String> = self
            .result
            .defs
            .iter_enumerated()
            .filter(|(_, data)| data.name == name.name && data.kind.namespace() == Some(namespace))
            .filter(|(_, data)| {
                data.parent
                    .is_some_and(|parent| self.result.defs[parent].kind == DefKind::Module)
            })
            .filter_map(|(def, _)| self.path_from(name.span.file, def))
            .collect();
        paths.sort();
        paths.dedup();
        paths.truncate(MAX_IMPORT_SUGGESTIONS);
        paths
    }

    /// The path to `def` for the package of `file`: `std::io::println`, or `::helper` within the package.
    /// `None` if the package of `def` is not a dependency.
    fn path_from(&self, file: FileId, def: DefId) -> Option<String> {
        let package = *self.result.packages.by_file.get(&file)?;
        let root = self.result.package_root(def);
        let mut names = self.result.names_below_root(def, self.symbols);
        if root == package {
            return Some(format!("::{}", names.join("::")));
        }

        let (dependency, _) = self
            .result
            .packages
            .dependencies
            .get(&package)?
            .iter()
            .find(|(_, dependency_root)| *dependency_root == root)?;
        names.insert(0, self.symbols.text(*dependency));
        Some(names.join("::"))
    }

    /// Inserts `use path;` into the module that contains `user`, before its first import or item.
    fn import_edit(&self, user: Span, path: &str) -> Option<Edit> {
        let file = self.tree.file(user.file)?;
        let mut items = &file.items;
        while let Some(inner) = items.iter().find_map(|item| match &item.kind {
            ast::ItemKind::Module(module) => {
                module.items.as_ref().filter(|_| item.span.contains(user))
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

// Names that mean something else

impl SymbolTable<'_> {
    pub(super) fn report_wrong_kind(
        &mut self,
        name: &ast::Ident,
        found: Resolution,
        expected: &str,
    ) {
        let mut diagnostic = Diagnostic::error(
            codes::WRONG_KIND_OF_NAME,
            format!("expected {expected}, found {}", self.describe(found)),
            Label::new(name.span, format!("not {expected}")),
        );

        let kind = match found {
            Resolution::Def(def) => Some(self.result.defs[def].kind),
            _ => None,
        };

        if expected == Namespace::Value.expected() {
            diagnostic.help = match kind {
                Some(DefKind::Struct) => Some(format!(
                    "a struct is made with its fields: `{0} {{ ... }}`; a static function is \
                     called with `{0}::name()`",
                    self.symbols.text(name.name)
                )),
                Some(DefKind::Module) => Some(format!(
                    "what is in it is reached with `{}::`",
                    self.symbols.text(name.name)
                )),
                Some(DefKind::TypeAlias) => Some("a tag is written alone: `.name`".to_string()),
                _ => match found {
                    Resolution::Builtin(BuiltinType::String) => {
                        Some("a value becomes a text with `value.to_string()`".to_string())
                    }
                    Resolution::Builtin(
                        builtin @ (BuiltinType::Int
                        | BuiltinType::UInt
                        | BuiltinType::Byte
                        | BuiltinType::Float),
                    ) => Some(format!(
                        "a number is converted with `value as {}`",
                        builtin.name()
                    )),
                    _ => None,
                },
            };
        }

        self.report(diagnostic);
    }

    pub(super) fn report_import_from(&mut self, owner_name: &ast::Ident, owner: Resolution) {
        self.report(Diagnostic::error(
            codes::WRONG_KIND_OF_NAME,
            format!(
                "`use` can only import from modules, but `{}` is a {}",
                self.symbols.text(owner_name.name),
                self.describe(owner)
            ),
            Label::new(owner_name.span, "not a module"),
        ));
    }

    pub(super) fn report_private(&mut self, name: &ast::Ident, def: DefId) {
        let description = self.describe(Resolution::Def(def));
        let owner = self.result.defs[def]
            .parent
            .map_or_else(String::new, |parent| {
                format!(" in `{}`", self.result.def_path(parent, self.symbols))
            });

        self.report(
            Diagnostic::error(
                codes::PRIVATE_ITEM,
                format!("{description} is private{owner}"),
                Label::new(name.span, "private"),
            )
            .with_help("only its module and the modules inside it can name it"),
        );
    }

    pub(super) fn report_duplicate(&mut self, name: &ast::Ident, previous: Span) {
        let written = self.symbols.text(name.name);
        self.report(
            Diagnostic::error(
                codes::DUPLICATE_DEFINITION,
                format!("`{written}` is defined multiple times"),
                Label::new(name.span, "defined again here"),
            )
            .with_secondary(previous, "first defined here"),
        );
    }

    pub(super) fn report_dependency_name(&mut self, name: &ast::Ident) {
        let written = self.symbols.text(name.name);
        let (owner, help) = if name.name == Symbol::STD {
            ("the standard library", None)
        } else {
            let help = "rename this, or choose another name for the dependency in `dargo.toml`";
            ("a dependency", Some(help.to_string()))
        };

        let mut diagnostic = Diagnostic::error(
            codes::DUPLICATE_DEFINITION,
            format!("`{written}` is already the name of {owner}"),
            Label::new(name.span, "this name is taken in the whole package"),
        );

        diagnostic.help = help;
        self.report(diagnostic);
    }

    pub(super) fn report_name_in_alternative(&mut self, local: LocalId) {
        let Local { name, span } = self.result.locals[local];
        let name = self.symbols.text(name);
        self.diagnostics.push(
            Diagnostic::error(
                codes::NAME_IN_ALTERNATIVES,
                format!("`{name}` would not have a value in every alternative"),
                Label::new(span, "a pattern with `|` cannot bind names"),
            )
            .with_help("write `_`, or an arm for each alternative"),
        );
    }

    fn describe(&self, resolution: Resolution) -> String {
        match resolution {
            Resolution::Def(def) => {
                let data = &self.result.defs[def];
                format!(
                    "{} `{}`",
                    data.kind.describe(),
                    self.symbols.text(data.name)
                )
            }
            Resolution::Local(local) => {
                format!(
                    "local variable `{}`",
                    self.symbols.text(self.result.locals[local].name)
                )
            }
            Resolution::Builtin(builtin) => format!("built-in type `{}`", builtin.name()),
            Resolution::BuiltinFunction(function) => {
                format!("built-in function `{}`", function.name())
            }
            Resolution::SchemaFunction(_, function) => {
                format!("schema function `{}`", function.name())
            }
            Resolution::SelfType(_) => "`Self`".to_string(),
            Resolution::Associated => "a name in a type".to_string(),
            Resolution::Err => "unknown name".to_string(),
        }
    }
}

// Code that does something else than it seems to

impl SymbolTable<'_> {
    /// A global `let` can be changed concurrently, for example by the requests of a web server.
    pub(super) fn warn_global_variable(&mut self, name: &ast::Ident) {
        let written = self.symbols.text(name.name);
        self.diagnostics.push(
            Diagnostic::warning(
                codes::GLOBAL_VARIABLE,
                format!("the global variable `{written}` is shared by everything that runs at once"),
                Label::new(name.span, "changed without a lock"),
            )
            .with_help("keep it in a `std::sync::Mutex`: `const name: Mutex<T> = Mutex::new(...);`, or make it a `const`"),
        );
    }

    pub(super) fn warn_unreachable_in_go(&mut self, local: LocalId, go_code: Span) {
        let Local { name, span } = self.result.locals[local];
        let name = self.symbols.text(name);
        self.diagnostics.push(
            Diagnostic::warning(
                codes::UNREACHABLE_LOCAL_IN_GO,
                format!("`{name}` in inline Go does not mean the variable `{name}`"),
                Label::new(go_code, format!("Go reserves `{name}`")),
            )
            .with_secondary(span, "this variable has another name in Go")
            .with_help("rename the variable to use it in inline Go"),
        );
    }

    /// `className` and `htmlFor` are names of React.
    pub(super) fn warn_attribute_of_react(&mut self, name: &ast::Ident) {
        let written = self.symbols.text(name.name);
        let meant = match written {
            "className" => "class",
            "htmlFor" => "for",
            _ => return,
        };

        self.diagnostics.push(
            Diagnostic::warning(
                codes::LITERAL_ATTRIBUTE,
                format!("HTML has no attribute `{written}`"),
                Label::new(name.span, "the browser ignores it"),
            )
            .with_correction(name.span, meant),
        );
    }

    pub(super) fn warn_braces_in_attribute(&mut self, text: &ast::StringLiteral) {
        self.diagnostics.push(
            Diagnostic::warning(
                codes::LITERAL_ATTRIBUTE,
                "nothing is filled in between quotes",
                Label::new(text.span, "the braces are part of the text"),
            )
            .with_help(format!("write `{{f\"{}\"}}`", text.value)),
        );
    }

    pub(super) fn warn_braces_in_printed(&mut self, text: Span) {
        self.diagnostics.push(
            Diagnostic::warning(
                codes::LITERAL_BRACES,
                "the braces are part of the text",
                Label::new(text, "nothing is filled in"),
            )
            .with_help("only a format string takes values: `f\"... {value} ...\"`")
            .with_fix(Fix::new(
                "Make it a format string",
                Edit::insert_before(text, "f"),
            )),
        );
    }
}

// Names that nothing uses

impl SymbolTable<'_> {
    /// Warns about unused locals. Parameters are excluded, because callbacks often have to accept ones they do not need.
    pub(super) fn warn_unused_locals(&mut self) {
        let mut used = FxHashSet::default();
        for reference in &self.result.references {
            if let Resolution::Local(local) = reference.resolution
                && reference.span != self.result.locals[local].span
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
        for (local, data) in self.result.locals.iter_enumerated() {
            if used.contains(&local)
                || with_error.contains(&data.span)
                || self.result.used_in_go.contains(&local)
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
        let mut unused = self.result.private.clone();
        for reference in &self.result.references {
            if let Resolution::Def(def) = reference.resolution
                && reference.span != self.result.defs[def].name_span
            {
                unused.remove(&def);
            }
        }

        for def in unused {
            let data = &self.result.defs[def];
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
            .result
            .scopes
            .values()
            .flat_map(|scope| scope.bindings.iter())
            .filter(|(_, binding)| binding.is_import && binding.resolution != Resolution::Err)
            .filter(|(_, binding)| !used.contains(&binding.span))
            .map(|((_, name), binding)| (binding.span, *name))
            .collect();
        imports.sort_by_key(|(span, _)| reference_key(*span));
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
