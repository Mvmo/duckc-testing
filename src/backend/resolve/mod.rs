//! Name resolution, in three steps:
//!
//! 1. [`collect`] gives every item a [`DefId`] and fills one scope per module.
//! 2. [`imports`] resolves `use` items until nothing changes, because imports can depend on each other.
//! 3. [`bodies`] resolves signatures and bodies with lexical scopes.
//!
//! The result maps the span of every name (path segments, locals and definitions) to what it refers to.
//! Later phases and the language server look names up by span.

mod bodies;
mod collect;
mod cursor;
mod imports;
mod symbol_table;
#[cfg(test)]
mod tests;
mod unknown;
mod unused;

pub(crate) use cursor::{CURSOR_MARK, VisibleName, is_at_cursor};

use crate::collections::{FxHashMap, FxHashSet, IndexVec, TypedIndex};
use std::fmt;

use crate::diagnostics::Diagnostic;
use crate::frontend::ast;
use crate::frontend::source_tree::SourceTree;
use crate::source::{FileId, Span, Symbol, Symbols};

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
    /// `extend Type with impl { ... }`, which has no name.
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

#[derive(Debug)]
pub struct Resolutions {
    pub defs: IndexVec<DefId, Definition>,
    pub locals: IndexVec<LocalId, Local>,
    /// Sorted by file and start offset, without overlaps.
    pub references: Vec<Reference>,
    /// Definitions by the span of their name, extensions by the span of the item.
    definitions: FxHashMap<Span, DefId>,
    private: FxHashSet<DefId>,
    /// The implicit `self` of every instance method.
    self_locals: FxHashMap<DefId, LocalId>,
    used_in_go: FxHashSet<LocalId>,
    packages: Packages,
    /// The contents of every module, for completion.
    scopes: FxHashMap<DefId, symbol_table::ModuleScope>,
    cursor: Option<cursor::CursorScope>,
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
    /// Whether code in `module` can use `def`.
    pub fn is_visible(&self, def: DefId, module: DefId) -> bool {
        is_visible(&self.defs, &self.private, def, module)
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

    /// Go-to-definition: the declaration of the name under the cursor.
    pub fn definition_at(&self, file: FileId, offset: u32) -> Option<Span> {
        match self.reference_at(file, offset)?.resolution {
            Resolution::Def(def) | Resolution::SelfType(def) => Some(self.defs[def].name_span),
            Resolution::Local(local) => Some(self.locals[local].span),
            Resolution::SchemaFunction(schema, _) => Some(self.defs[schema].name_span),
            Resolution::Builtin(_)
            | Resolution::BuiltinFunction(_)
            | Resolution::Associated
            | Resolution::Err => None,
        }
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
                .filter(|candidate| is_visible(package_root(&self.defs, *candidate)))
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
    pub(crate) fn find_std(&self, path: &str, symbols: &Symbols) -> Option<DefId> {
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

    pub fn def_path(&self, def: DefId, symbols: &Symbols) -> String {
        def_path(&self.defs, def, symbols)
    }
}

/// A `private` definition is visible in its module and the modules inside it.
fn is_visible(
    defs: &IndexVec<DefId, Definition>,
    private: &FxHashSet<DefId>,
    def: DefId,
    module: DefId,
) -> bool {
    if !private.contains(&def) {
        return true;
    }

    let mut home = defs[def].parent;
    while let Some(candidate) = home
        && defs[candidate].kind != DefKind::Module
    {
        home = defs[candidate].parent;
    }

    let Some(home) = home else {
        return true;
    };

    let mut current = Some(module);
    while let Some(inner) = current {
        if inner == home {
            return true;
        }

        current = defs[inner].parent;
    }

    false
}

fn package_root(defs: &IndexVec<DefId, Definition>, def: DefId) -> DefId {
    let mut current = def;
    while let Some(parent) = defs[current].parent {
        current = parent;
    }

    current
}

pub(crate) fn def_path(
    defs: &IndexVec<DefId, Definition>,
    def: DefId,
    symbols: &Symbols,
) -> String {
    let mut names = names_below_root(defs, def, symbols);
    let root = symbols.text(defs[package_root(defs, def)].name);
    if !root.is_empty() {
        names.insert(0, root);
    }

    names.join("::")
}

/// The path segments from the package root to `def`, without the package name.
fn names_below_root<'symbols>(
    defs: &IndexVec<DefId, Definition>,
    def: DefId,
    symbols: &'symbols Symbols,
) -> Vec<&'symbols str> {
    let mut names = Vec::new();
    let mut current = def;
    while let Some(parent) = defs[current].parent {
        let name = symbols.text(defs[current].name);
        if !name.is_empty() {
            names.push(name);
        }

        current = parent;
    }

    names.reverse();
    names
}

fn reference_key(span: Span) -> (usize, u32) {
    (span.file.index(), span.start)
}

impl fmt::Display for Namespace {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Namespace::Type => "type",
            Namespace::Value => "value",
        })
    }
}

/// Resolves all names of the program. The diagnostics are sorted by position.
pub(crate) fn resolve_names(
    tree: &SourceTree<'_>,
    symbols: &mut Symbols,
) -> (Resolutions, Vec<Diagnostic>) {
    let mut tables = collect::collect(tree, symbols);
    imports::resolve_imports(&mut tables);
    bodies::resolve_bodies(&mut tables);
    tables.finish()
}
