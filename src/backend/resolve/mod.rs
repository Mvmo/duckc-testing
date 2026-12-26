//! What does every name mean? Name resolution answers it in three steps:
//!
//! 1. [`modules`] gives every item a [`DefId`] and fills one scope per module,
//! 2. then resolves `use` items until nothing changes, because imports can depend on each other.
//! 3. [`bodies`] resolves signatures and bodies with lexical scopes.
//!
//! The result, [`Resolutions`], maps the span of every name to what it refers to.
//! Later phases and the language server look names up by span. All messages are in [`errors`].

mod bodies;
mod errors;
mod modules;
#[cfg(test)]
mod tests;

use crate::collections::{FxHashMap, FxHashSet, IndexVec, TypedIndex};
use crate::diagnostics::Diagnostic;
use crate::frontend::{SourceTree, ast};
use crate::source::{FileId, Span, Symbol, Symbols};
use modules::SymbolTable;

/// Resolves all names of the program. The diagnostics are sorted by position.
pub(crate) fn resolve_names(
    tree: &SourceTree<'_>,
    symbols: &mut Symbols,
) -> (Resolutions, Vec<Diagnostic>) {
    let mut table = SymbolTable::collect(tree, symbols);
    table.resolve_imports();
    bodies::resolve_bodies(&mut table);
    table.warn_unused_locals();
    table.warn_unused_imports();
    table.warn_unused_items();

    let (mut result, mut diagnostics) = (table.result, table.diagnostics);
    result
        .references
        .sort_by_key(|reference| reference_key(reference.span));
    result
        .references
        .dedup_by_key(|reference| reference_key(reference.span));
    diagnostics.sort_by_key(|diagnostic| reference_key(diagnostic.primary.span));
    (result, diagnostics)
}

define_index! {
    pub struct DefId;
}

define_index! {
    pub struct LocalId;
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Namespace {
    /// Modules, structs, type aliases and generic parameters.
    Type,
    /// Functions, globals and components.
    Value,
}

impl Namespace {
    const BOTH: [Self; 2] = [Namespace::Type, Namespace::Value];

    fn other(self) -> Self {
        match self {
            Namespace::Type => Namespace::Value,
            Namespace::Value => Namespace::Type,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DefKind {
    /// A package root, `module name { ... }` or `module name;`.
    Module,
    Struct,
    TypeAlias,
    Function,
    /// A function in the `impl { ... }` of a struct or in an `extend` block.
    Method {
        is_static: bool,
    },
    /// `extend Type { ... }`, which has no name.
    Extension,
    Global {
        is_const: bool,
    },
    Component,
    Test,
    GenericParam,
    /// `use go "net/http";`.
    /// A definition for the language server, but not part of any scope, because only inline Go and Go types can use it.
    GoPackage,
}

impl DefKind {
    pub fn namespace(self) -> Option<Namespace> {
        match self {
            DefKind::Module | DefKind::Struct | DefKind::TypeAlias | DefKind::GenericParam => {
                Some(Namespace::Type)
            }
            DefKind::Function | DefKind::Global { .. } | DefKind::Component => {
                Some(Namespace::Value)
            }
            DefKind::Method { .. } | DefKind::Extension | DefKind::Test | DefKind::GoPackage => {
                None
            }
        }
    }

    /// The kind for diagnostics: "function `main`".
    pub fn describe(self) -> &'static str {
        match self {
            DefKind::Module => "module",
            DefKind::Struct => "struct",
            DefKind::TypeAlias => "type alias",
            DefKind::Function => "function",
            DefKind::Method { .. } => "method",
            DefKind::Extension => "extension",
            DefKind::Global { is_const: true } => "constant",
            DefKind::Global { is_const: false } => "global variable",
            DefKind::Component => "component",
            DefKind::Test => "test",
            DefKind::GenericParam => "generic parameter",
            DefKind::GoPackage => "Go package",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Definition {
    pub kind: DefKind,
    pub name: Symbol,
    /// The name at the declaration. Package roots have an empty span at the start of the file.
    pub name_span: Span,
    pub span: Span,
    /// The enclosing module, struct or extension. `None` for package roots.
    pub parent: Option<DefId>,
}

/// A variable in a body: `let`, a parameter, `self`, or the binding of a `for` or `match`.
#[derive(Clone, Debug)]
pub struct Local {
    pub name: Symbol,
    pub span: Span,
}

/// Defines an enum of names that the compiler provides, each with its [`Symbol`].
macro_rules! provided_names {
    (
        $(#[$enum_doc:meta])*
        $enum_name:ident { $($(#[$doc:meta])* $variant:ident = $symbol:ident,)* }
    ) => {
        $(#[$enum_doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum $enum_name {
            $($(#[$doc])* $variant,)*
        }

        impl $enum_name {
            pub const ALL: [Self; [$(stringify!($variant)),*].len()] = [$(Self::$variant),*];

            pub fn symbol(self) -> Symbol {
                match self {
                    $(Self::$variant => Symbol::$symbol,)*
                }
            }

            pub fn name(self) -> &'static str {
                self.symbol().known_text()
            }

            pub fn from_symbol(symbol: Symbol) -> Option<Self> {
                Self::ALL.into_iter().find(|known| known.symbol() == symbol)
            }
        }
    };
}

provided_names! {
    BuiltinType {
        Int = INT,
        UInt = UINT,
        Byte = BYTE,
        Float = FLOAT,
        Bool = BOOL,
        String = STRING,
        Char = CHAR,
        Html = HTML,
        /// `Form<Schema>` (ADR 0010)
        Form = FORM,
    }
}

provided_names! {
    /// Functions provided by the compiler, because they cannot be written in Duck.
    BuiltinFunction {
        /// `parse_json<T>(text)`, which depends on the type argument.
        ParseJson = PARSE_JSON,
    }
}

provided_names! {
    /// The generated functions of schemas, such as `SignUp::parse_form(data)` (ADR 0010).
    SchemaFunction {
        Empty = EMPTY_FORM,
        Filled = FILLED_FORM,
        Parse = PARSE_FORM,
    }
}

/// What a name refers to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Resolution {
    Def(DefId),
    Local(LocalId),
    Builtin(BuiltinType),
    BuiltinFunction(BuiltinFunction),
    SchemaFunction(DefId, SchemaFunction),
    /// `Self` in an `extend` block. Its target is a type expression, not a definition.
    SelfType(DefId),
    /// `Type::name` where the struct does not declare `name` itself, for example because it is from an `extend` block.
    /// The type checker resolves it with the type of the previous segment.
    Associated,
    /// An unresolved name, which is already reported.
    Err,
}

/// One occurrence of a name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Reference {
    pub span: Span,
    pub resolution: Resolution,
}

// The result, and the questions that later phases and the editor ask it

#[derive(Debug, Default)]
pub struct Resolutions {
    pub defs: IndexVec<DefId, Definition>,
    pub locals: IndexVec<LocalId, Local>,
    /// Sorted by file and start offset, without overlaps.
    pub references: Vec<Reference>,
    /// Definitions by the span of their name, extensions by the span of the item.
    definitions: FxHashMap<Span, DefId>,
    private: FxHashSet<DefId>,
    /// Methods by struct or `extend` block, name, and whether they are static.
    /// A static and an instance method can share a name (`Result::ok(v)` and `result.ok()`), because the call syntax differs.
    pub methods: FxHashMap<(DefId, Symbol, bool), DefId>,
    /// The implicit `self` of every instance method.
    self_locals: FxHashMap<DefId, LocalId>,
    /// Locals that only inline Go uses.
    used_in_go: FxHashSet<LocalId>,
    packages: Packages,
    /// The contents of every module, for completion.
    scopes: FxHashMap<DefId, ModuleScope>,
    cursor: Option<CursorScope>,
}

#[derive(Default, Debug)]
struct ModuleScope {
    bindings: FxHashMap<(Namespace, Symbol), Binding>,
}

#[derive(Clone, Copy, Debug)]
struct Binding {
    resolution: Resolution,
    /// The definition or import, for "defined multiple times" errors.
    span: Span,
    /// Imports are only visible inside their module. `a::b` never finds an import of `a`.
    is_import: bool,
}

/// The packages of a program and their dependencies (ADR 0007). Packages are identified by their root module.
#[derive(Debug, Default)]
struct Packages {
    by_file: FxHashMap<FileId, DefId>,
    /// `std` is a dependency of every package.
    dependencies: FxHashMap<DefId, Vec<(Symbol, DefId)>>,
}

impl Packages {
    fn dependency(&self, package: DefId, name: Symbol) -> Option<DefId> {
        self.dependencies
            .get(&package)?
            .iter()
            .find(|(dependency, _)| *dependency == name)
            .map(|(_, root)| *root)
    }
}

/// The result of looking up a name without a path (ADR 0007, rule 5).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum NameLookup {
    None,
    One(DefId),
    Ambiguous(Vec<DefId>),
}

impl Resolutions {
    /// Whether code in `module` can use `def`. A `private` definition is visible in its module and the modules inside it.
    pub fn is_visible(&self, def: DefId, module: DefId) -> bool {
        if !self.private.contains(&def) {
            return true;
        }

        let home = self.module_around(def);
        home.is_none_or(|home| self.with_ancestors(module).any(|outer| outer == home))
    }

    /// The module that `def` is declared in. `None` for package roots.
    pub fn module_around(&self, def: DefId) -> Option<DefId> {
        let mut around = self.with_ancestors(def).skip(1);
        around.find(|outer| self.defs[*outer].kind == DefKind::Module)
    }

    /// The instance method that `owner` itself declares.
    pub fn find_method(&self, owner: DefId, name: Symbol) -> Option<DefId> {
        self.methods.get(&(owner, name, false)).copied()
    }

    pub fn find_static_method(&self, owner: DefId, name: Symbol) -> Option<DefId> {
        self.methods.get(&(owner, name, true)).copied()
    }

    /// The struct or `extend` block that declares the method `def`. `None` for everything else.
    pub fn owner_of(&self, def: DefId) -> Option<DefId> {
        let data = &self.defs[def];
        let is_method = matches!(data.kind, DefKind::Method { .. });
        data.parent.filter(|_| is_method)
    }

    /// `fn main` of the root module.
    pub fn find_main(&self) -> Option<DefId> {
        let is_program_root = |module: DefId| {
            let module = &self.defs[module];
            module.parent.is_none() && module.name == Symbol::EMPTY
        };

        let mut defs = self.defs.iter_enumerated();
        let main = defs.find(|(_, data)| {
            data.kind == DefKind::Function
                && data.name == Symbol::MAIN
                && data.parent.is_some_and(is_program_root)
        });

        main.map(|(def, _)| def)
    }

    /// `def`, the definition around it, and so on up to the package root.
    fn with_ancestors(&self, def: DefId) -> impl Iterator<Item = DefId> {
        std::iter::successors(Some(def), |inner| self.defs[*inner].parent)
    }

    /// Whether inline Go uses the variable, which `references` does not contain.
    pub fn is_used_in_go(&self, local: LocalId) -> bool {
        self.used_in_go.contains(&local)
    }

    /// The definition whose name is at `span`. Extensions have no name and use the span of the item.
    pub fn definition_of(&self, span: Span) -> Option<DefId> {
        self.definitions.get(&span).copied()
    }

    /// The local for `self` of an instance method.
    pub fn self_local(&self, method: DefId) -> Option<LocalId> {
        self.self_locals.get(&method).copied()
    }

    /// The resolution of the name with exactly this span.
    pub fn resolution_at(&self, span: Span) -> Option<Resolution> {
        let index = self
            .references
            .binary_search_by_key(&reference_key(span), |reference| {
                reference_key(reference.span)
            })
            .ok()?;
        let reference = self.references[index];
        (reference.span == span).then_some(reference.resolution)
    }

    /// The resolution of the last segment.
    pub fn path_resolution(&self, path: &ast::Path) -> Option<Resolution> {
        self.resolution_at(path.segments.last()?.span)
    }

    /// The local that the name with exactly this span introduces or refers to.
    pub fn local_at(&self, span: Span) -> Option<LocalId> {
        match self.resolution_at(span)? {
            Resolution::Local(local) => Some(local),
            _ => None,
        }
    }

    /// The local that `path` names.
    pub fn local_of_path(&self, path: &ast::Path) -> Option<LocalId> {
        self.local_at(path.segments.last()?.span)
    }

    /// The name under the cursor.
    pub fn reference_at(&self, file: FileId, offset: u32) -> Option<Reference> {
        // References do not overlap, so only the last one that starts at or before the cursor can contain it.
        // A cursor right after a name counts too (`touches_offset`).
        let after = self
            .references
            .partition_point(|reference| reference_key(reference.span) <= (file.index(), offset));
        let candidate = *self.references.get(after.checked_sub(1)?)?;
        (candidate.span.file == file && candidate.span.touches_offset(offset)).then_some(candidate)
    }

    pub fn are_in_same_package(&self, left: FileId, right: FileId) -> bool {
        let package = |file| self.packages.by_file.get(&file);
        package(left).is_some() && package(left) == package(right)
    }

    /// Selects among definitions that were found by name alone.
    /// Those of the package of `file` come first, then those of `std` and direct dependencies. Others are ignored.
    pub fn nearest(&self, file: FileId, candidates: &[DefId]) -> NameLookup {
        let Some(package) = self.packages.by_file.get(&file) else {
            return NameLookup::None;
        };

        let in_packages = |is_visible: &dyn Fn(DefId) -> bool| -> Vec<DefId> {
            candidates
                .iter()
                .copied()
                .filter(|candidate| is_visible(self.package_root(*candidate)))
                .collect()
        };

        let mut found = in_packages(&|root| root == *package);
        if found.is_empty() {
            let dependencies = self.packages.dependencies.get(package);
            found = in_packages(&|root| {
                dependencies.is_some_and(|known| known.iter().any(|(_, other)| *other == root))
            });
        }

        match found.as_slice() {
            [] => NameLookup::None,
            [one] => NameLookup::One(*one),
            _ => NameLookup::Ambiguous(found),
        }
    }

    /// The definition at `path` in the standard library, such as `col::Iter` or `col::Map::from`.
    pub fn find_std(&self, path: &str, symbols: &Symbols) -> Option<DefId> {
        let is_std_root = |data: &Definition| data.parent.is_none() && data.name == Symbol::STD;
        let mut current = self
            .defs
            .iter_enumerated()
            .find(|(_, data)| is_std_root(data))?
            .0;
        for name in path.split("::") {
            let name = symbols.find(name)?;
            let child = self
                .defs
                .iter_enumerated()
                .find(|(_, data)| data.parent == Some(current) && data.name == name);
            current = child?.0;
        }

        Some(current)
    }

    /// `std::col::Map`, with the name of the package.
    pub fn def_path(&self, def: DefId, symbols: &Symbols) -> String {
        let mut names = self.names_below_root(def, symbols);
        let root = symbols.text(self.defs[self.package_root(def)].name);
        if !root.is_empty() {
            names.insert(0, root);
        }

        names.join("::")
    }

    /// Whether a struct is `std::col::Map`.
    /// JSON contains its entries instead of its fields, because the buckets depend on `hash`, which differs between runs.
    pub fn is_map(&self, def: DefId, symbols: &Symbols) -> bool {
        self.def_path(def, symbols) == "std::col::Map"
    }

    /// The root module of the package that contains `def`, which `::path` starts from.
    fn package_root(&self, def: DefId) -> DefId {
        self.with_ancestors(def).last().unwrap_or(def)
    }

    /// The path segments from the package root to `def`, without the package name.
    fn names_below_root<'symbols>(
        &self,
        def: DefId,
        symbols: &'symbols Symbols,
    ) -> Vec<&'symbols str> {
        let below_root = self.with_ancestors(def).map(|inner| &self.defs[inner]);
        let mut names: Vec<&str> = below_root
            .filter(|data| data.parent.is_some())
            .map(|data| symbols.text(data.name))
            .filter(|name| !name.is_empty())
            .collect();
        names.reverse();
        names
    }
}

/// Part of the identifier at the cursor.
/// Starts with an uppercase letter, so that `<` before the cursor starts a component tag and not an HTML element.
pub(crate) const CURSOR_MARK: &str = "Duck__cursor__";

pub(crate) fn is_at_cursor(name: Symbol, symbols: &Symbols) -> bool {
    symbols.text(name).contains(CURSOR_MARK)
}

#[derive(Debug)]
struct CursorScope {
    module: DefId,
    /// Outermost first.
    locals: Vec<LocalId>,
    /// Generic parameters and `Self`, outermost first.
    types: Vec<(Symbol, Resolution)>,
}

/// A name that can be used at the cursor.
#[derive(Clone, Debug)]
pub struct VisibleName {
    pub name: Symbol,
    pub namespace: Namespace,
    pub resolution: Resolution,
}

/// For completion, an identifier with [`CURSOR_MARK`] is inserted at the cursor, and the phase records what is visible when it reaches it.
impl Resolutions {
    /// The names that are visible at the cursor, innermost scopes first, without shadowed ones.
    /// Empty if the cursor is not at the start of a path.
    pub fn visible_at_cursor(&self, symbols: &Symbols) -> Vec<VisibleName> {
        let Some(cursor) = &self.cursor else {
            return Vec::new();
        };

        let visible = |namespace, name, resolution| VisibleName {
            name,
            namespace,
            resolution,
        };

        let package = self.package_root(cursor.module);
        let dependencies = self.packages.dependencies.get(&package);
        let dependencies = dependencies.into_iter().flatten();
        let locals = cursor.locals.iter().rev();
        let types = cursor.types.iter().rev();
        let builtin_types = BuiltinType::ALL.into_iter();
        let builtin_functions = BuiltinFunction::ALL.into_iter();

        let names = locals
            .map(|local| {
                let name = self.locals[*local].name;
                visible(Namespace::Value, name, Resolution::Local(*local))
            })
            .chain(types.map(|(name, found)| visible(Namespace::Type, *name, *found)))
            .chain(self.names_in(cursor.module, true, symbols))
            .chain(
                dependencies
                    .map(|(name, root)| visible(Namespace::Type, *name, Resolution::Def(*root))),
            )
            .chain(
                builtin_types.map(|known| {
                    visible(Namespace::Type, known.symbol(), Resolution::Builtin(known))
                }),
            )
            .chain(builtin_functions.map(|known| {
                let resolution = Resolution::BuiltinFunction(known);
                visible(Namespace::Value, known.symbol(), resolution)
            }));

        let mut found: Vec<VisibleName> = Vec::new();
        for visible in names {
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
            .filter(|(_, data)| data.span.contains(place))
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

fn reference_key(span: Span) -> (usize, u32) {
    (span.file.index(), span.start)
}
