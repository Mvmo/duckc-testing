//! Step 1: creates a `DefId` per item, fills the module scopes, and queues imports and bodies.

use crate::collections::FxHashMap;

use super::symbol_table::{ImportRequest, ItemWork, SymbolTable};
use super::{DefId, DefKind, Definition};
use crate::diagnostics::{Diagnostic, Label, codes};
use crate::frontend::ast;
use crate::frontend::source_tree::{SourceModuleId, SourcePackageId, SourceTree};
use crate::source::{Span, Symbol, Symbols};

pub(super) fn collect<'tree>(
    tree: &'tree SourceTree<'tree>,
    symbols: &'tree mut Symbols,
) -> SymbolTable<'tree> {
    let mut collector = Collector {
        tables: SymbolTable::new(tree, symbols),
        external_modules: tree
            .modules
            .iter_enumerated()
            .filter_map(|(module, source)| Some((source.declaration?, module)))
            .collect(),
    };

    // Create all roots first, because definitions must not conflict with the names of dependencies.
    let roots: FxHashMap<SourcePackageId, DefId> = tree
        .packages
        .iter_enumerated()
        .map(|(id, package)| (id, collector.package_root(package.root)))
        .collect();
    for (id, package) in tree.packages.iter_enumerated() {
        let dependencies = package
            .dependencies
            .iter()
            .map(|(name, dependency)| (*name, roots[dependency]))
            .collect();
        collector
            .tables
            .packages
            .dependencies
            .insert(roots[&id], dependencies);
    }

    for (id, package) in tree.packages.iter_enumerated() {
        collector.collect_source_module(roots[&id], package.root);
    }

    collector.tables
}

struct Collector<'tree> {
    tables: SymbolTable<'tree>,
    /// Modules loaded from files, by the span of the name in `module name;`.
    external_modules: FxHashMap<Span, SourceModuleId>,
}

impl<'tree> Collector<'tree> {
    fn package_root(&mut self, module: SourceModuleId) -> DefId {
        let source = &self.tables.tree.modules[module];
        let name = source.name;
        let file_start = source
            .files
            .first()
            .map(|file| Span::empty_at(file.span.file, 0));
        let Some(span) = file_start else {
            bug!("package `{}` has no files", self.tables.text(name));
        };

        self.tables.new_def(Definition {
            kind: DefKind::Module,
            name,
            name_span: span,
            span,
            parent: None,
        })
    }

    fn collect_source_module(&mut self, def: DefId, module: SourceModuleId) {
        let source = &self.tables.tree.modules[module];
        if source.is_missing {
            self.tables.missing_modules.insert(def);
        }

        self.tables.scopes.entry(def).or_default();
        let package = self.tables.package_root(def);
        for file in &source.files {
            self.tables.packages.by_file.insert(file.span.file, package);
            self.collect_items(def, &file.items);
        }
    }

    fn collect_items(&mut self, module: DefId, items: &'tree [ast::Item]) {
        for item in items {
            self.collect_item(module, item);
        }
    }

    fn collect_item(&mut self, module: DefId, item: &'tree ast::Item) {
        let needs_body = match &item.kind {
            ast::ItemKind::Use(use_item) => {
                self.queue_imports(module, use_item);
                false
            }
            ast::ItemKind::GoImport(go_import) => {
                self.go_package(module, go_import, item.span);
                false
            }
            ast::ItemKind::TypeAlias(alias) => {
                self.item_def(module, DefKind::TypeAlias, &alias.name, item.span);
                true
            }
            ast::ItemKind::Struct(struct_item) => {
                let def = self.item_def(module, DefKind::Struct, &struct_item.name, item.span);
                if struct_item.is_schema {
                    self.tables.schemas.insert(def);
                }

                // A static and an instance method can share a name (`Result::ok(v)` and `result.ok()`), because the call syntax differs.
                let mut instance_methods: Vec<&ast::Ident> = Vec::new();
                for method in struct_item.methods.iter().flatten() {
                    let method_def = self.method_def(def, method);
                    let name = &method.function.name;
                    let previous = if method.static_keyword.is_some() {
                        let key = (def, name.name);
                        let previous = self.tables.methods.get(&key).copied();
                        if previous.is_none() {
                            self.tables.methods.insert(key, method_def);
                        }

                        previous.map(|previous| self.tables.defs[previous].name_span)
                    } else {
                        let previous = instance_methods
                            .iter()
                            .find(|previous| previous.name == name.name)
                            .map(|previous| previous.span);
                        instance_methods.push(name);
                        previous
                    };

                    if let Some(previous_span) = previous {
                        self.tables
                            .report_duplicate(name.name, name.span, previous_span);
                    }
                }

                true
            }
            ast::ItemKind::Function(function) => {
                self.item_def(module, DefKind::Function, &function.name, item.span);
                true
            }
            ast::ItemKind::Extend(extend) => {
                let def = self.tables.new_def(Definition {
                    kind: DefKind::Extension,
                    name: Symbol::EMPTY,
                    name_span: extend.target.span,
                    span: extend.span,
                    parent: Some(module),
                });

                for method in &extend.methods {
                    self.method_def(def, method);
                }

                true
            }
            ast::ItemKind::Component(component) => {
                self.item_def(module, DefKind::Component, &component.name, item.span);
                true
            }
            ast::ItemKind::Test(test) => {
                let name = self.tables.symbols.intern(&test.name.value);
                self.tables.new_def(Definition {
                    kind: DefKind::Test,
                    name,
                    name_span: test.name.span,
                    span: item.span,
                    parent: Some(module),
                });

                true
            }
            ast::ItemKind::Global(global) => {
                let kind = DefKind::Global {
                    is_const: global.is_const,
                };

                self.item_def(module, kind, &global.name, item.span);

                if !global.is_const {
                    self.warn_global_let(&global.name);
                }

                true
            }
            ast::ItemKind::Module(module_item) => {
                self.module(module, module_item, item.span);
                false
            }
            ast::ItemKind::Error => false,
        };

        if item.private.is_some()
            && let Some(name) = item_name(&item.kind)
            && let Some(def) = self.tables.definitions.get(&name.span)
        {
            self.tables.private.insert(*def);
        }

        if needs_body {
            self.tables.items.push(ItemWork { module, item });
        }
    }

    /// A global `let` can be changed concurrently, for example by the requests of a web server.
    fn warn_global_let(&mut self, name: &ast::Ident) {
        self.tables.diagnostics.push(
            Diagnostic::warning(
                codes::GLOBAL_VARIABLE,
                format!(
                    "the global variable `{}` is shared by everything that runs at once",
                    self.tables.text(name.name)
                ),
                Label::new(name.span, "changed without a lock"),
            )
            .with_help("keep it in a `std::sync::Mutex`: `const name: Mutex<T> = Mutex::new(...);`, or make it a `const`"),
        );
    }

    fn item_def(&mut self, module: DefId, kind: DefKind, name: &ast::Ident, span: Span) -> DefId {
        let def = self.tables.new_def(Definition {
            kind,
            name: name.name,
            name_span: name.span,
            span,
            parent: Some(module),
        });

        if let Some(namespace) = kind.namespace() {
            self.tables.define(module, namespace, def);
        }

        def
    }

    fn method_def(&mut self, owner: DefId, method: &ast::Method) -> DefId {
        let def = self.tables.new_def(Definition {
            kind: DefKind::Method {
                is_static: method.static_keyword.is_some(),
            },
            name: method.function.name.name,
            name_span: method.function.name.span,
            span: method.span,
            parent: Some(owner),
        });

        if method.private.is_some() {
            self.tables.private.insert(def);
        }

        def
    }

    fn module(&mut self, parent: DefId, module_item: &'tree ast::ModuleItem, span: Span) {
        let def = self.item_def(parent, DefKind::Module, &module_item.name, span);
        self.tables.scopes.entry(def).or_default();

        match &module_item.items {
            Some(items) => self.collect_items(def, items),
            None => match self.external_modules.get(&module_item.name.span) {
                Some(source) => self.collect_source_module(def, *source),
                // The session reports modules it cannot load. In unit tests, which have no session, the module stays empty.
                None => {
                    self.tables.missing_modules.insert(def);
                }
            },
        }
    }

    fn go_package(&mut self, module: DefId, go_import: &ast::GoImport, span: Span) {
        let (name, name_span) = match &go_import.alias {
            Some(alias) => (alias.name, alias.span),
            None => {
                let package = &go_import.package.value;
                let last = package.rsplit('/').next().unwrap_or(package);
                (self.tables.symbols.intern(last), go_import.package.span)
            }
        };

        self.tables.new_def(Definition {
            kind: DefKind::GoPackage,
            name,
            name_span,
            span,
            parent: Some(module),
        });
    }

    fn queue_imports(&mut self, module: DefId, use_item: &'tree ast::UseItem) {
        let segments = &use_item.path.segments;
        let is_rooted = use_item.path.is_rooted;
        match &use_item.group {
            Some(group) => {
                for name in group {
                    self.tables.imports.push(ImportRequest {
                        module,
                        is_rooted,
                        prefix: segments.iter().collect(),
                        name,
                    });
                }
            }
            None => {
                if let Some((name, prefix)) = segments.split_last() {
                    self.tables.imports.push(ImportRequest {
                        module,
                        is_rooted,
                        prefix: prefix.iter().collect(),
                        name,
                    });
                }
            }
        }
    }
}

/// The name of an item that `private` can apply to.
fn item_name(kind: &ast::ItemKind) -> Option<&ast::Ident> {
    match kind {
        ast::ItemKind::TypeAlias(alias) => Some(&alias.name),
        ast::ItemKind::Struct(struct_item) => Some(&struct_item.name),
        ast::ItemKind::Function(function) => Some(&function.name),
        ast::ItemKind::Component(component) => Some(&component.name),
        ast::ItemKind::Global(global) => Some(&global.name),
        ast::ItemKind::Module(module) => Some(&module.name),
        ast::ItemKind::Use(_)
        | ast::ItemKind::GoImport(_)
        | ast::ItemKind::Extend(_)
        | ast::ItemKind::Test(_)
        | ast::ItemKind::Error => None,
    }
}
