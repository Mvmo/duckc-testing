//! The tables shared by all resolution steps, with the lookups and errors that imports and bodies have in common.

use crate::collections::{FxHashMap, FxHashSet, IndexVec};
use std::cell::RefCell;

use super::cursor::CursorScope;
use super::{
    BuiltinFunction, BuiltinType, DefId, DefKind, Definition, Local, LocalId, Namespace, Packages,
    Reference, Resolution, Resolutions, SchemaFunction,
};
use crate::diagnostics::{Diagnostic, Label, codes};
use crate::frontend::ast;
use crate::frontend::source_tree::SourceTree;
use crate::source::{FileId, Span, Symbol, Symbols};

#[derive(Clone, Copy, Debug)]
pub(super) struct Binding {
    pub resolution: Resolution,
    /// The definition or import, for "defined multiple times" errors.
    pub span: Span,
    /// Imports are only visible inside their module. `a::b` never finds an import of `a`.
    pub is_import: bool,
}

#[derive(Default, Debug)]
pub(super) struct ModuleScope {
    pub bindings: FxHashMap<(Namespace, Symbol), Binding>,
}

/// One name of a `use` item. `use a::{b, c};` becomes two requests.
#[derive(Debug)]
pub(super) struct ImportRequest<'tree> {
    pub module: DefId,
    pub is_rooted: bool,
    pub prefix: Vec<&'tree ast::Ident>,
    pub name: &'tree ast::Ident,
}

/// An item whose signature and body are not resolved yet.
#[derive(Clone, Copy, Debug)]
pub(super) struct ItemWork<'tree> {
    pub module: DefId,
    pub item: &'tree ast::Item,
}

#[derive(Debug)]
pub(super) struct SymbolTable<'tree> {
    pub tree: &'tree SourceTree<'tree>,
    pub symbols: &'tree mut Symbols,
    pub defs: IndexVec<DefId, Definition>,
    pub locals: IndexVec<LocalId, Local>,
    pub scopes: FxHashMap<DefId, ModuleScope>,
    /// Static methods in a struct's own `impl` block, for `Struct::method`.
    /// The type checker resolves instance methods.
    pub methods: FxHashMap<(DefId, Symbol), DefId>,
    pub schemas: FxHashSet<DefId>,
    pub private: FxHashSet<DefId>,
    /// Definitions by the span of their name, extensions by the span of the item.
    pub definitions: FxHashMap<Span, DefId>,
    pub missing_modules: FxHashSet<DefId>,
    pub packages: Packages,
    pub imports: Vec<ImportRequest<'tree>>,
    pub items: Vec<ItemWork<'tree>>,
    pub self_locals: FxHashMap<DefId, LocalId>,
    /// Parameters and `self`, which get no warning if they are unused.
    pub parameters: FxHashSet<LocalId>,
    /// Locals that only inline Go uses.
    pub used_in_go: FxHashSet<LocalId>,
    /// The imports that lookups went through. A `RefCell`, because lookups take `&self`.
    pub used_imports: RefCell<FxHashSet<Span>>,
    /// Set when the name at the cursor is looked up.
    pub cursor: Option<CursorScope>,
    pub references: Vec<Reference>,
    pub diagnostics: Vec<Diagnostic>,
    /// Spans with an error, so no name is reported twice.
    reported: FxHashSet<Span>,
}

impl<'tree> SymbolTable<'tree> {
    pub(super) fn new(tree: &'tree SourceTree<'tree>, symbols: &'tree mut Symbols) -> Self {
        Self {
            tree,
            symbols,
            defs: IndexVec::new(),
            locals: IndexVec::new(),
            scopes: FxHashMap::default(),
            methods: FxHashMap::default(),
            schemas: FxHashSet::default(),
            private: FxHashSet::default(),
            definitions: FxHashMap::default(),
            missing_modules: FxHashSet::default(),
            packages: Packages::default(),
            imports: Vec::new(),
            items: Vec::new(),
            self_locals: FxHashMap::default(),
            parameters: FxHashSet::default(),
            used_in_go: FxHashSet::default(),
            used_imports: RefCell::default(),
            cursor: None,
            references: Vec::new(),
            diagnostics: Vec::new(),
            reported: FxHashSet::default(),
        }
    }

    pub(super) fn finish(mut self) -> (Resolutions, Vec<Diagnostic>) {
        self.warn_unused_locals();
        self.warn_unused_imports();
        self.warn_unused_items();
        self.references
            .sort_by_key(|reference| super::reference_key(reference.span));
        self.references
            .dedup_by_key(|reference| super::reference_key(reference.span));
        self.diagnostics
            .sort_by_key(|diagnostic| super::reference_key(diagnostic.primary.span));

        let resolutions = Resolutions {
            defs: self.defs,
            locals: self.locals,
            references: self.references,
            definitions: self.definitions,
            private: self.private,
            self_locals: self.self_locals,
            used_in_go: self.used_in_go,
            packages: self.packages,
            scopes: self.scopes,
            cursor: self.cursor,
        };

        (resolutions, self.diagnostics)
    }

    pub(super) fn record(&mut self, span: Span, resolution: Resolution) {
        self.references.push(Reference { span, resolution });
    }

    pub(super) fn text(&self, symbol: Symbol) -> &str {
        self.symbols.text(symbol)
    }

    pub(super) fn new_def(&mut self, data: Definition) -> DefId {
        let span = if data.kind == DefKind::Extension {
            data.span
        } else {
            data.name_span
        };

        let is_extension = data.kind == DefKind::Extension;
        let def = self.defs.push(data);
        self.definitions.insert(span, def);

        // The segments of an extension's target have their own references.
        if !is_extension {
            self.record(self.defs[def].name_span, Resolution::Def(def));
        }

        def
    }

    pub(super) fn new_local(&mut self, name: &ast::Ident) -> LocalId {
        let local = self.locals.push(Local {
            name: name.name,
            span: name.span,
        });

        self.record(name.span, Resolution::Local(local));
        local
    }

    /// Adds an item to the scope of its module and reports duplicates.
    pub(super) fn define(&mut self, module: DefId, namespace: Namespace, def: DefId) {
        let data = &self.defs[def];
        let binding = Binding {
            resolution: Resolution::Def(def),
            span: data.name_span,
            is_import: false,
        };

        let (name, name_span) = (data.name, data.name_span);
        self.bind(module, namespace, name, name_span, binding);
    }

    pub(super) fn bind_import(
        &mut self,
        module: DefId,
        namespace: Namespace,
        name: &ast::Ident,
        resolution: Resolution,
    ) {
        let binding = Binding {
            resolution,
            span: name.span,
            is_import: true,
        };

        self.bind(module, namespace, name.name, name.span, binding);
    }

    fn bind(
        &mut self,
        module: DefId,
        namespace: Namespace,
        name: Symbol,
        name_span: Span,
        binding: Binding,
    ) {
        // The name of a dependency cannot be redefined anywhere in the package.
        let package = self.package_root(module);
        if namespace == Namespace::Type
            && let Some(dependency) = self.packages.dependency(package, name)
            && binding.resolution != Resolution::Def(dependency)
            && binding.resolution != Resolution::Err
        {
            self.report_dependency_name(name, name_span);
            return;
        }

        let scope = self.scopes.entry(module).or_default();
        match scope.bindings.get(&(namespace, name)) {
            None => {
                scope.bindings.insert((namespace, name), binding);
            }
            // Importing the same item twice is harmless, for example from two files of one module. A failed import is already reported.
            Some(existing)
                if existing.resolution == binding.resolution
                    || binding.resolution == Resolution::Err => {}
            Some(existing) if existing.resolution == Resolution::Err => {
                scope.bindings.insert((namespace, name), binding);
            }
            Some(existing) => {
                let previous = existing.span;
                self.report_duplicate(name, name_span, previous);
            }
        }
    }

    pub(super) fn lookup_in_module(
        &self,
        module: DefId,
        namespace: Namespace,
        name: Symbol,
        include_imports: bool,
    ) -> Option<Resolution> {
        let binding = self.scopes.get(&module)?.bindings.get(&(namespace, name))?;
        if binding.is_import && include_imports {
            self.used_imports.borrow_mut().insert(binding.span);
        }

        (include_imports || !binding.is_import).then_some(binding.resolution)
    }

    /// Names visible in every module: `std`, the dependencies of the package, and the built-in types.
    pub(super) fn lookup_universal(
        &self,
        module: DefId,
        namespace: Namespace,
        name: Symbol,
    ) -> Option<Resolution> {
        if namespace == Namespace::Value {
            return BuiltinFunction::from_symbol(name).map(Resolution::BuiltinFunction);
        }

        if let Some(root) = self.packages.dependency(self.package_root(module), name) {
            return Some(Resolution::Def(root));
        }

        BuiltinType::from_symbol(name).map(Resolution::Builtin)
    }

    /// The root module of the package that contains `def`, which `::path` starts from.
    pub(super) fn package_root(&self, def: DefId) -> DefId {
        super::package_root(&self.defs, def)
    }

    /// Resolves `segment` in the result of the previous segment.
    pub(super) fn resolve_member(
        &mut self,
        owner: Resolution,
        owner_name: &ast::Ident,
        segment: &ast::Ident,
        namespace: Namespace,
    ) -> Resolution {
        let owner_def = match owner {
            Resolution::Err => return Resolution::Err,
            Resolution::Builtin(_) | Resolution::SelfType(_) | Resolution::Associated => {
                return Resolution::Associated;
            }
            Resolution::Local(_)
            | Resolution::BuiltinFunction(_)
            | Resolution::SchemaFunction(..) => {
                self.report_wrong_kind(owner_name, owner, "a module or type");
                return Resolution::Err;
            }
            Resolution::Def(def) => def,
        };

        match self.defs[owner_def].kind {
            DefKind::Module => {
                if self.missing_modules.contains(&owner_def) {
                    return Resolution::Err;
                }

                if let Some(resolution) =
                    self.lookup_in_module(owner_def, namespace, segment.name, false)
                {
                    return resolution;
                }

                let other = other_namespace(namespace);
                if let Some(found) = self.lookup_in_module(owner_def, other, segment.name, false) {
                    self.report_wrong_kind(segment, found, expected_for(namespace));
                } else {
                    let known = self.names_in(owner_def, namespace, None);
                    self.report_unknown(segment, namespace, Some(owner_def), &known);
                }

                Resolution::Err
            }
            DefKind::Struct => {
                let method = self.methods.get(&(owner_def, segment.name));
                method.map_or_else(
                    || self.schema_function(owner_def, segment.name),
                    |method| Resolution::Def(*method),
                )
            }
            DefKind::TypeAlias | DefKind::GenericParam => Resolution::Associated,
            DefKind::Function
            | DefKind::Method { .. }
            | DefKind::Extension
            | DefKind::Global { .. }
            | DefKind::Component
            | DefKind::Test
            | DefKind::GoPackage => {
                self.report_wrong_kind(owner_name, owner, "a module or type");
                Resolution::Err
            }
        }
    }

    fn schema_function(&self, owner: DefId, name: Symbol) -> Resolution {
        match SchemaFunction::from_symbol(name) {
            Some(function) if self.schemas.contains(&owner) => {
                Resolution::SchemaFunction(owner, function)
            }
            _ => Resolution::Associated,
        }
    }

    /// Reports the use of a `private` definition outside its module.
    pub(super) fn check_visible(
        &mut self,
        segment: &ast::Ident,
        resolution: Resolution,
        module: DefId,
    ) {
        let Resolution::Def(def) = resolution else {
            return;
        };

        if super::is_visible(&self.defs, &self.private, def, module) {
            return;
        }

        let owner = self.defs[def].parent.map_or_else(String::new, |parent| {
            format!(
                " in `{}`",
                super::def_path(&self.defs, parent, self.symbols)
            )
        });

        let description = self.describe_resolution(resolution);
        self.push_diagnostic(
            Diagnostic::error(
                codes::PRIVATE_ITEM,
                format!("{description} is private{owner}"),
                Label::new(segment.span, "private"),
            )
            .with_help("only its module and the modules inside it can name it"),
        );
    }

    /// Resolves the segments after the first one and records every segment. `module` contains the path.
    pub(super) fn resolve_rest(
        &mut self,
        first: Resolution,
        segments: &[ast::Ident],
        namespace: Namespace,
        module: DefId,
    ) -> Resolution {
        let Some((first_segment, rest)) = segments.split_first() else {
            return Resolution::Err;
        };

        self.record(first_segment.span, first);
        let mut resolution = first;
        let mut previous = first_segment;
        for (index, segment) in rest.iter().enumerate() {
            let segment_namespace = if index + 1 == rest.len() {
                namespace
            } else {
                Namespace::Type
            };

            resolution = self.resolve_member(resolution, previous, segment, segment_namespace);
            self.record(segment.span, resolution);
            self.check_visible(segment, resolution, module);
            previous = segment;
        }

        resolution
    }

    pub(super) fn describe_resolution(&self, resolution: Resolution) -> String {
        match resolution {
            Resolution::Def(def) => {
                let data = &self.defs[def];
                format!("{} `{}`", data.kind.describe(), self.text(data.name))
            }
            Resolution::Local(local) => {
                format!("local variable `{}`", self.text(self.locals[local].name))
            }
            Resolution::Builtin(builtin) => format!("built-in type `{}`", builtin.name()),
            Resolution::BuiltinFunction(function) => {
                format!("built-in function `{}`", function.name())
            }
            Resolution::SchemaFunction(_, function) => {
                format!("schema function `{}`", function.name())
            }
            Resolution::SelfType(_) => "`Self`".to_string(),
            Resolution::Associated => "associated item".to_string(),
            Resolution::Err => "unknown name".to_string(),
        }
    }

    /// The path to `def` for the package of `file`: `std::io::println`, or `::helper` within the package.
    /// `None` if the package of `def` is not a dependency.
    pub(super) fn path_from(&self, file: FileId, def: DefId) -> Option<String> {
        let package = *self.packages.by_file.get(&file)?;
        let root = self.package_root(def);
        let names = super::names_below_root(&self.defs, def, self.symbols);
        if root == package {
            return Some(format!("::{}", names.join("::")));
        }

        let (dependency, _) = self
            .packages
            .dependencies
            .get(&package)?
            .iter()
            .find(|(_, dependency_root)| *dependency_root == root)?;
        let mut path = self.text(*dependency).to_string();
        for name in names {
            path.push_str("::");
            path.push_str(name);
        }

        Some(path)
    }

    pub(super) fn first_report(&mut self, span: Span) -> bool {
        self.reported.insert(span)
    }

    pub(super) fn report_wrong_kind(
        &mut self,
        name: &ast::Ident,
        found: Resolution,
        expected: &str,
    ) {
        if !self.first_report(name.span) {
            return;
        }

        let mut diagnostic = Diagnostic::error(
            codes::WRONG_KIND_OF_NAME,
            format!(
                "expected {expected}, found {}",
                self.describe_resolution(found)
            ),
            Label::new(name.span, format!("not {expected}")),
        );

        let kind = match found {
            Resolution::Def(def) => Some(self.defs[def].kind),
            _ => None,
        };

        if expected == expected_for(Namespace::Value) {
            diagnostic.help = match kind {
                Some(DefKind::Struct) => Some(format!(
                    "a struct is made with its fields: `{0} {{ ... }}`; a static function is \
                     called with `{0}::name()`",
                    self.text(name.name)
                )),
                Some(DefKind::Module) => Some(format!(
                    "what is in it is reached with `{}::`",
                    self.text(name.name)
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

        self.diagnostics.push(diagnostic);
    }

    pub(super) fn report_duplicate(&mut self, name: Symbol, span: Span, previous: Span) {
        if !self.first_report(span) {
            return;
        }

        let name = self.text(name);
        self.diagnostics.push(
            Diagnostic::error(
                codes::DUPLICATE_DEFINITION,
                format!("`{name}` is defined multiple times"),
                Label::new(span, "defined again here"),
            )
            .with_secondary(previous, "first defined here"),
        );
    }

    fn report_dependency_name(&mut self, name: Symbol, span: Span) {
        let is_std = name == Symbol::STD;
        let name = self.text(name);

        let what = if is_std {
            "the standard library"
        } else {
            "a dependency"
        };

        let mut diagnostic = Diagnostic::error(
            codes::DUPLICATE_DEFINITION,
            format!("`{name}` is already the name of {what}"),
            Label::new(span, "this name is taken in the whole package"),
        );

        if !is_std {
            diagnostic = diagnostic.with_help(
                "rename this, or choose another name for the dependency in `dargo.toml`",
            );
        }

        self.push_diagnostic(diagnostic);
    }

    pub(super) fn push_diagnostic(&mut self, diagnostic: Diagnostic) {
        if self.first_report(diagnostic.primary.span) {
            self.diagnostics.push(diagnostic);
        }
    }
}

pub(super) fn other_namespace(namespace: Namespace) -> Namespace {
    match namespace {
        Namespace::Type => Namespace::Value,
        Namespace::Value => Namespace::Type,
    }
}

pub(super) fn expected_for(namespace: Namespace) -> &'static str {
    match namespace {
        Namespace::Type => "a type",
        Namespace::Value => "a value",
    }
}
