//! Steps 1 and 2: the definitions and imports of every module, and how a path is followed through them.

use std::cell::RefCell;
use std::collections::hash_map::Entry;

use super::{
    Binding, BuiltinFunction, BuiltinType, CursorScope, DefId, DefKind, Definition, Local, LocalId,
    Namespace, Reference, Resolution, Resolutions, SchemaFunction, is_at_cursor,
};
use crate::collections::{FxHashMap, FxHashSet};
use crate::diagnostics::Diagnostic;
use crate::frontend::{SourceModuleId, SourcePackageId, SourceTree, ast};
use crate::source::{Span, Symbol, Symbols};

/// What the steps share. `result` is what the phase returns; the rest is only needed on the way.
#[derive(Debug)]
pub(super) struct SymbolTable<'tree> {
    pub tree: &'tree SourceTree<'tree>,
    pub symbols: &'tree mut Symbols,
    pub result: Resolutions,
    pub diagnostics: Vec<Diagnostic>,
    /// Spans with an error, so no name is reported twice.
    pub reported: FxHashSet<Span>,
    /// Modules loaded from files, by the span of the name in `module name;`.
    external_modules: FxHashMap<Span, SourceModuleId>,
    missing_modules: FxHashSet<DefId>,
    schemas: FxHashSet<DefId>,
    imports: Vec<Import<'tree>>,
    /// Items whose signatures and bodies are not resolved yet, with their module.
    pub items: Vec<(DefId, &'tree ast::Item)>,
    /// Parameters and `self`, which get no warning if they are unused.
    pub parameters: FxHashSet<LocalId>,
    /// The imports that lookups went through. A `RefCell`, because lookups take `&self`.
    pub used_imports: RefCell<FxHashSet<Span>>,
}

/// One name of a `use` item. `use a::{b, c};` becomes two of them.
#[derive(Clone, Copy, Debug)]
struct Import<'tree> {
    module: DefId,
    is_rooted: bool,
    prefix: &'tree [ast::Ident],
    name: &'tree ast::Ident,
}

// Step 1: definitions

impl<'tree> SymbolTable<'tree> {
    /// Gives every item a [`DefId`], fills the scopes of the modules, and queues imports and bodies.
    pub(super) fn collect(tree: &'tree SourceTree<'tree>, symbols: &'tree mut Symbols) -> Self {
        let modules = tree.modules.iter_enumerated();
        let external_modules =
            modules.filter_map(|(module, source)| Some((source.declaration?, module)));

        let mut table = Self {
            tree,
            symbols,
            result: Resolutions::default(),
            diagnostics: Vec::new(),
            reported: FxHashSet::default(),
            external_modules: external_modules.collect(),
            missing_modules: FxHashSet::default(),
            schemas: FxHashSet::default(),
            imports: Vec::new(),
            items: Vec::new(),
            parameters: FxHashSet::default(),
            used_imports: RefCell::default(),
        };

        // All roots come first, because packages refer to each other.
        let packages = tree.packages.iter_enumerated();
        let roots: FxHashMap<SourcePackageId, DefId> = packages
            .map(|(id, package)| (id, table.define_package(package.root)))
            .collect();
        for (id, package) in tree.packages.iter_enumerated() {
            let dependencies = package.dependencies.iter();
            let dependencies = dependencies.map(|(name, dependency)| (*name, roots[dependency]));
            let packages = &mut table.result.packages;
            packages
                .dependencies
                .insert(roots[&id], dependencies.collect());

            // Its definitions must not conflict with the names of its dependencies.
            table.collect_source_module(roots[&id], package.root);
        }

        table
    }

    fn define_package(&mut self, module: SourceModuleId) -> DefId {
        let source = &self.tree.modules[module];
        let name = source.name;
        let file_start = source
            .files
            .first()
            .map(|file| Span::empty_at(file.span.file, 0));
        let Some(span) = file_start else {
            bug!("package `{}` has no files", self.symbols.text(name));
        };

        self.define(Definition {
            kind: DefKind::Module,
            name,
            name_span: span,
            span,
            parent: None,
        })
    }

    fn collect_source_module(&mut self, def: DefId, module: SourceModuleId) {
        let source = &self.tree.modules[module];
        if source.is_missing {
            self.missing_modules.insert(def);
        }

        self.result.scopes.entry(def).or_default();
        let package = self.result.package_root(def);
        for file in &source.files {
            self.result.packages.by_file.insert(file.span.file, package);
            self.collect_items(def, &file.items);
        }
    }

    fn collect_items(&mut self, module: DefId, items: &'tree [ast::Item]) {
        for item in items {
            self.collect_item(module, item);
        }
    }

    fn collect_item(&mut self, module: DefId, item: &'tree ast::Item) {
        match &item.kind {
            // These have no signature and no body.
            ast::ItemKind::Use(use_item) => return self.queue_imports(module, use_item),
            ast::ItemKind::GoImport(go_import) => {
                return self.define_go_package(module, go_import, item.span);
            }
            ast::ItemKind::Module(module_item) => {
                return self.collect_module(module, module_item, item);
            }
            ast::ItemKind::Error => return,
            ast::ItemKind::TypeAlias(alias) => {
                self.define_item(module, DefKind::TypeAlias, &alias.name, item);
            }
            ast::ItemKind::Struct(struct_item) => {
                let def = self.define_item(module, DefKind::Struct, &struct_item.name, item);
                if struct_item.is_schema {
                    self.schemas.insert(def);
                }

                for method in struct_item.methods.iter().flatten() {
                    self.define_method(def, method);
                }
            }
            ast::ItemKind::Function(function) => {
                self.define_item(module, DefKind::Function, &function.name, item);
            }
            ast::ItemKind::Extend(extend) => {
                let def = self.define(Definition {
                    kind: DefKind::Extension,
                    name: Symbol::EMPTY,
                    name_span: extend.target.span,
                    span: extend.span,
                    parent: Some(module),
                });

                for method in &extend.methods {
                    self.define_method(def, method);
                }
            }
            ast::ItemKind::Component(component) => {
                self.define_item(module, DefKind::Component, &component.name, item);
            }
            ast::ItemKind::Test(test) => {
                let name = self.symbols.intern(&test.name.value);
                self.define(Definition {
                    kind: DefKind::Test,
                    name,
                    name_span: test.name.span,
                    span: item.span,
                    parent: Some(module),
                });
            }
            ast::ItemKind::Global(global) => {
                let kind = DefKind::Global {
                    is_const: global.is_const,
                };

                self.define_item(module, kind, &global.name, item);

                if !global.is_const {
                    self.warn_global_variable(&global.name);
                }
            }
        }

        self.items.push((module, item));
    }

    fn define_item(
        &mut self,
        module: DefId,
        kind: DefKind,
        name: &ast::Ident,
        item: &ast::Item,
    ) -> DefId {
        let def = self.define(Definition {
            kind,
            name: name.name,
            name_span: name.span,
            span: item.span,
            parent: Some(module),
        });

        if let Some(namespace) = kind.namespace() {
            self.bind(module, namespace, name, Resolution::Def(def), false);
        }

        if item.private.is_some() {
            self.result.private.insert(def);
        }

        def
    }

    fn define_method(&mut self, owner: DefId, method: &ast::Method) {
        let name = &method.function.name;
        let is_static = method.static_keyword.is_some();
        let def = self.define(Definition {
            kind: DefKind::Method { is_static },
            name: name.name,
            name_span: name.span,
            span: method.span,
            parent: Some(owner),
        });

        if method.private.is_some() {
            self.result.private.insert(def);
        }

        match self.result.methods.entry((owner, name.name, is_static)) {
            Entry::Vacant(entry) => {
                entry.insert(def);
            }
            Entry::Occupied(first) => {
                let first = self.result.defs[*first.get()].name_span;
                self.report_duplicate(name, first);
            }
        }
    }

    fn collect_module(
        &mut self,
        parent: DefId,
        module_item: &'tree ast::ModuleItem,
        item: &ast::Item,
    ) {
        let def = self.define_item(parent, DefKind::Module, &module_item.name, item);
        self.result.scopes.entry(def).or_default();

        match &module_item.items {
            Some(items) => self.collect_items(def, items),
            None => match self.external_modules.get(&module_item.name.span) {
                Some(source) => self.collect_source_module(def, *source),
                // The session reports modules it cannot load. In unit tests, which have no session, the module stays empty.
                None => {
                    self.missing_modules.insert(def);
                }
            },
        }
    }

    fn define_go_package(&mut self, module: DefId, go_import: &ast::GoImport, span: Span) {
        let (name, name_span) = match &go_import.alias {
            Some(alias) => (alias.name, alias.span),
            None => {
                let package = &go_import.package.value;
                let last = package.rsplit('/').next().unwrap_or(package);
                (self.symbols.intern(last), go_import.package.span)
            }
        };

        self.define(Definition {
            kind: DefKind::GoPackage,
            name,
            name_span,
            span,
            parent: Some(module),
        });
    }

    fn queue_imports(&mut self, module: DefId, use_item: &'tree ast::UseItem) {
        let path = &use_item.path;
        let (prefix, names) = match (&use_item.group, path.segments.split_last()) {
            (Some(group), _) => (path.segments.as_slice(), group.as_slice()),
            (None, Some((name, prefix))) => (prefix, std::slice::from_ref(name)),
            (None, None) => return,
        };

        self.imports.extend(names.iter().map(|name| Import {
            module,
            is_rooted: path.is_rooted,
            prefix,
            name,
        }));
    }

    pub(super) fn define(&mut self, data: Definition) -> DefId {
        let is_extension = data.kind == DefKind::Extension;
        let span = if is_extension {
            data.span
        } else {
            data.name_span
        };

        let def = self.result.defs.push(data);
        self.result.definitions.insert(span, def);

        // The segments of an extension's target have their own references.
        if !is_extension {
            self.record(self.result.defs[def].name_span, Resolution::Def(def));
        }

        def
    }

    /// Adds a name to the scope of a module and reports duplicates.
    fn bind(
        &mut self,
        module: DefId,
        namespace: Namespace,
        name: &ast::Ident,
        resolution: Resolution,
        is_import: bool,
    ) {
        // The name of a dependency cannot be redefined anywhere in the package.
        let package = self.result.package_root(module);
        if namespace == Namespace::Type
            && let Some(dependency) = self.result.packages.dependency(package, name.name)
            && ![Resolution::Def(dependency), Resolution::Err].contains(&resolution)
        {
            self.report_dependency_name(name);
            return;
        }

        let binding = Binding {
            resolution,
            span: name.span,
            is_import,
        };

        let scope = self.result.scopes.entry(module).or_default();
        match scope.bindings.get(&(namespace, name.name)) {
            // Importing the same item twice is harmless, for example from two files of one module. A failed import is already reported.
            Some(existing)
                if existing.resolution == resolution || resolution == Resolution::Err => {}
            Some(existing) if existing.resolution != Resolution::Err => {
                let previous = existing.span;
                self.report_duplicate(name, previous);
            }
            _ => {
                scope.bindings.insert((namespace, name.name), binding);
            }
        }
    }
}

// Step 2: imports

impl<'tree> SymbolTable<'tree> {
    /// Imports can depend on each other (`use X::{Y}; use Y::Z;`), so they are tried again until a round makes no progress.
    /// What is left then gets an error.
    pub(super) fn resolve_imports(&mut self) {
        let mut pending = std::mem::take(&mut self.imports);
        loop {
            let before = pending.len();
            pending.retain(|import| !self.resolve_import(import, false));
            if pending.len() == before {
                break;
            }
        }

        for import in &pending {
            self.resolve_import(import, true);
        }
    }

    /// Returns whether the import is done. If its first name is unknown, it is only done on the last try.
    fn resolve_import(&mut self, import: &Import<'tree>, is_last_try: bool) -> bool {
        let Import {
            module,
            is_rooted,
            prefix,
            name,
        } = *import;

        let first = prefix.first().unwrap_or(name);
        self.record_cursor(first.name, module, &[], &[]);

        // `use name;` imports from the current scope, so it can also refer to a value.
        let namespaces = if prefix.is_empty() {
            Namespace::BOTH.as_slice()
        } else {
            &[Namespace::Type]
        };

        let start = if is_rooted {
            self.result.package_root(module)
        } else {
            module
        };

        let found = namespaces.iter().find_map(|namespace| {
            self.lookup_in_module(start, *namespace, first.name, !is_rooted)
                .or_else(|| self.lookup_universal(module, *namespace, first.name))
        });

        let Some(found) = found else {
            if is_last_try {
                self.report_unknown(first, Namespace::Type, None, &[]);
                self.bind_failed_import(import);
            }

            return is_last_try;
        };

        let Some(owner_name) = prefix.last() else {
            self.record(first.span, found);
            self.bind(module, Namespace::Type, name, found, true);
            return true;
        };

        let owner = match self.resolve_segments(found, prefix, Namespace::Type, module) {
            Resolution::Def(def) if self.result.defs[def].kind == DefKind::Module => {
                (!self.missing_modules.contains(&def)).then_some(def)
            }
            Resolution::Err => None,
            other => {
                self.report_import_from(owner_name, other);
                None
            }
        };

        let Some(owner) = owner else {
            self.record(name.span, Resolution::Err);
            self.bind_failed_import(import);
            return true;
        };

        let mut is_found = false;
        for namespace in Namespace::BOTH {
            if let Some(resolution) = self.lookup_in_module(owner, namespace, name.name, false) {
                // A name can exist in both namespaces. Go-to-definition prefers the type.
                if !is_found {
                    self.record(name.span, resolution);
                    self.check_visible(name, resolution, module);
                }

                self.bind(module, namespace, name, resolution, true);
                is_found = true;
            }
        }

        if !is_found {
            let known = Namespace::BOTH.map(|namespace| self.known_names(owner, namespace, None));
            self.report_unknown(name, Namespace::Value, Some(owner), &known.concat());
            self.record(name.span, Resolution::Err);
            self.bind_failed_import(import);
        }

        true
    }

    /// Binds the name to an error, so its uses are not reported.
    fn bind_failed_import(&mut self, import: &Import<'tree>) {
        for namespace in Namespace::BOTH {
            self.bind(import.module, namespace, import.name, Resolution::Err, true);
        }
    }
}

// Lookups, used by imports and bodies

impl SymbolTable<'_> {
    pub(super) fn lookup_in_module(
        &self,
        module: DefId,
        namespace: Namespace,
        name: Symbol,
        include_imports: bool,
    ) -> Option<Resolution> {
        let binding = self
            .result
            .scopes
            .get(&module)?
            .bindings
            .get(&(namespace, name))?;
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

        if let Some(root) = self
            .result
            .packages
            .dependency(self.result.package_root(module), name)
        {
            return Some(Resolution::Def(root));
        }

        BuiltinType::from_symbol(name).map(Resolution::Builtin)
    }

    /// Resolves the segments after the first one and records every segment. `module` contains the path.
    pub(super) fn resolve_segments(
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

    /// Resolves `segment` in the result of the previous segment.
    fn resolve_member(
        &mut self,
        owner: Resolution,
        owner_name: &ast::Ident,
        segment: &ast::Ident,
        namespace: Namespace,
    ) -> Resolution {
        let owner_def = match owner {
            Resolution::Err => return Resolution::Err,
            Resolution::Builtin(_) | Resolution::SelfType(_) => {
                return Resolution::Associated;
            }
            Resolution::Local(_)
            | Resolution::Associated
            | Resolution::BuiltinFunction(_)
            | Resolution::SchemaFunction(..) => {
                self.report_wrong_kind(owner_name, owner, "a module or type");
                return Resolution::Err;
            }
            Resolution::Def(def) => def,
        };

        match self.result.defs[owner_def].kind {
            DefKind::Module => {
                if self.missing_modules.contains(&owner_def) {
                    return Resolution::Err;
                }

                if let Some(resolution) =
                    self.lookup_in_module(owner_def, namespace, segment.name, false)
                {
                    return resolution;
                }

                let other = namespace.other();
                if let Some(found) = self.lookup_in_module(owner_def, other, segment.name, false) {
                    self.report_wrong_kind(segment, found, namespace.expected());
                } else {
                    let known = self.known_names(owner_def, namespace, None);
                    self.report_unknown(segment, namespace, Some(owner_def), &known);
                }

                Resolution::Err
            }
            DefKind::Struct => {
                if let Some(method) = self.result.find_static_method(owner_def, segment.name) {
                    return Resolution::Def(method);
                }

                match SchemaFunction::from_symbol(segment.name) {
                    Some(function) if self.schemas.contains(&owner_def) => {
                        Resolution::SchemaFunction(owner_def, function)
                    }
                    _ => Resolution::Associated,
                }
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

    fn check_visible(&mut self, name: &ast::Ident, resolution: Resolution, module: DefId) {
        if let Resolution::Def(def) = resolution
            && !self.result.is_visible(def, module)
        {
            self.report_private(name, def);
        }
    }

    pub(super) fn record(&mut self, span: Span, resolution: Resolution) {
        self.result.references.push(Reference { span, resolution });
    }

    pub(super) fn new_local(&mut self, name: &ast::Ident) -> LocalId {
        let local = self.result.locals.push(Local {
            name: name.name,
            span: name.span,
        });

        self.record(name.span, Resolution::Local(local));
        local
    }

    /// Notes what is visible if `name` is the one at the cursor.
    pub(super) fn record_cursor(
        &mut self,
        name: Symbol,
        module: DefId,
        locals: &[(Symbol, LocalId)],
        types: &[(Symbol, Resolution)],
    ) {
        if is_at_cursor(name, self.symbols) {
            self.result.cursor = Some(CursorScope {
                module,
                locals: locals.iter().map(|(_, local)| *local).collect(),
                types: types.to_vec(),
            });
        }
    }
}
