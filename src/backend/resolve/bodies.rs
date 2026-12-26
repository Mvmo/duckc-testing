//! Step 3: signatures and bodies. Locals, generic parameters and `Self` are in lexical scopes on top of the module scope.
//! Names are looked up from the innermost scope outwards.

use super::modules::SymbolTable;
use super::{BuiltinType, DefId, DefKind, Definition, LocalId, Namespace, Resolution};
use crate::backend::inline_go;
use crate::frontend::ast;
use crate::frontend::visitor::{
    Visitor, walk_block, walk_expr, walk_markup, walk_pattern, walk_stmt, walk_type,
};
use crate::source::{Span, Symbol};

/// These std functions print a string as is, without filling in `{...}`.
const PRINTING_FUNCTIONS: [&str; 4] = [
    "std::io::print",
    "std::io::println",
    "std::io::eprintln",
    "std::error::panic",
];

pub(super) fn resolve_bodies(table: &mut SymbolTable<'_>) {
    for (module, item) in std::mem::take(&mut table.items) {
        let mut resolver = BodyResolver {
            table: &mut *table,
            module,
            locals: Vec::new(),
            type_scope: Vec::new(),
            members: Vec::new(),
        };

        resolver.resolve_item(item);
    }
}

struct BodyResolver<'table, 'tree> {
    table: &'table mut SymbolTable<'tree>,
    module: DefId,
    /// Visible locals, innermost last. Names can repeat, because shadowing is allowed.
    locals: Vec<(Symbol, LocalId)>,
    /// Generic parameters and `Self`, innermost last.
    type_scope: Vec<(Symbol, Resolution)>,
    /// The fields and methods of the enclosing struct, which need `self.`.
    members: Vec<Symbol>,
}

impl BodyResolver<'_, '_> {
    /// Runs `resolve` in a nested scope.
    fn in_scope(&mut self, resolve: impl FnOnce(&mut Self)) {
        let (locals, types) = (self.locals.len(), self.type_scope.len());
        resolve(self);
        self.locals.truncate(locals);
        self.type_scope.truncate(types);
    }

    fn def_at(&self, span: Span) -> DefId {
        match self.table.result.definitions.get(&span) {
            Some(def) => *def,
            None => bug!("no definition collected at {span:?}"),
        }
    }

    fn resolve_item(&mut self, item: &ast::Item) {
        match &item.kind {
            ast::ItemKind::TypeAlias(alias) => {
                let def = self.def_at(alias.name.span);
                self.declare_generics(def, &alias.generics);
                self.visit_type(&alias.type_expr);
            }
            ast::ItemKind::Struct(struct_item) => self.resolve_struct(struct_item),
            ast::ItemKind::Function(function) => {
                let def = self.def_at(function.name.span);
                self.resolve_function(def, function, false);
            }
            ast::ItemKind::Extend(extend) => {
                let def = self.def_at(extend.span);
                self.declare_generics(def, &extend.generics);
                self.visit_type(&extend.target);
                self.type_scope
                    .push((Symbol::SELF_TYPE, Resolution::SelfType(def)));
                self.resolve_methods(&extend.methods);
            }
            ast::ItemKind::Component(component) => {
                if let Some(props) = &component.props {
                    self.visit_type(&props.type_expr);
                }
            }
            ast::ItemKind::Test(test) => self.visit_block(&test.body),
            ast::ItemKind::Global(global) => {
                if let Some(type_expr) = &global.type_expr {
                    self.visit_type(type_expr);
                }

                self.visit_expr(&global.value);
            }
            ast::ItemKind::Use(_)
            | ast::ItemKind::GoImport(_)
            | ast::ItemKind::Module(_)
            | ast::ItemKind::Error => {}
        }
    }

    fn resolve_struct(&mut self, struct_item: &ast::StructItem) {
        let def = self.def_at(struct_item.name.span);
        self.type_scope
            .push((Symbol::SELF_TYPE, Resolution::Def(def)));
        self.declare_generics(def, &struct_item.generics);
        self.check_all_unique(struct_item.fields.iter().map(|field| &field.name));

        for field in &struct_item.fields {
            self.visit_type(&field.type_expr);
        }

        if let Some(methods) = &struct_item.methods {
            let fields = struct_item.fields.iter().map(|field| &field.name);
            let functions = methods.iter().map(|method| &method.function.name);
            self.members = fields.chain(functions).map(|member| member.name).collect();
            self.resolve_methods(methods);
        }
    }

    fn resolve_methods(&mut self, methods: &[ast::Method]) {
        for method in methods {
            let def = self.def_at(method.function.name.span);
            self.resolve_function(def, &method.function, method.static_keyword.is_none());
        }
    }

    fn resolve_function(&mut self, def: DefId, function: &ast::Function, has_self: bool) {
        self.in_scope(|this| {
            this.declare_generics(def, &function.generics);

            if has_self {
                // `self` has no declaration, so go-to-definition leads to the method name.
                let name = Symbol::SELF;
                let span = function.name.span;
                let local = this.table.result.locals.push(super::Local { name, span });
                this.locals.push((name, local));
                this.table.result.self_locals.insert(def, local);
                this.table.parameters.insert(local);
            }

            this.check_all_unique(function.params.iter().map(|param| &param.name));

            for param in &function.params {
                this.visit_type(&param.type_expr);
            }

            for param in &function.params {
                this.bind_parameter(&param.name);
            }

            if let Some(return_type) = &function.return_type {
                this.visit_type(return_type);
            }

            if let Some(body) = &function.body {
                this.visit_block(body);
            }
        });
    }

    /// Declares all generic parameters before resolving constraints, which can mention any of them.
    fn declare_generics(&mut self, owner: DefId, generics: &[ast::GenericParam]) {
        self.check_all_unique(generics.iter().map(|generic| &generic.name));

        for generic in generics {
            let def = self.table.define(Definition {
                kind: DefKind::GenericParam,
                name: generic.name.name,
                name_span: generic.name.span,
                span: generic.span,
                parent: Some(owner),
            });

            self.type_scope
                .push((generic.name.name, Resolution::Def(def)));
        }

        for generic in generics {
            if let Some(constraint) = &generic.constraint {
                self.visit_type(constraint);
            }
        }
    }

    /// Reports duplicate names in a list of parameters, fields or generics. `_` binds nothing, so it can be repeated.
    fn check_all_unique<'name>(&mut self, names: impl Iterator<Item = &'name ast::Ident>) {
        let mut seen: Vec<&ast::Ident> = Vec::new();
        for name in names.filter(|name| name.name != Symbol::UNDERSCORE) {
            match seen.iter().find(|previous| previous.name == name.name) {
                Some(previous) => {
                    self.table.report_duplicate(name, previous.span);
                }
                None => seen.push(name),
            }
        }
    }

    /// Binds the names of `let`, `const` or `for`. `_` binds nothing.
    fn bind(&mut self, binding: &ast::Binding) {
        if binding.as_name().is_none() {
            self.check_all_unique(binding.names().into_iter());
        }

        self.bind_parts(binding);
    }

    /// A destructured value gets an unnamed local at the span of its binding, from which later phases read the parts.
    fn bind_parts(&mut self, binding: &ast::Binding) {
        match &binding.kind {
            ast::BindingKind::Name(name) => {
                if name.name != Symbol::UNDERSCORE {
                    self.bind_local(name);
                }

                return;
            }
            ast::BindingKind::Tuple(elements) => {
                for element in elements {
                    self.bind_parts(element);
                }
            }
            ast::BindingKind::Fields(fields) => {
                for field in fields {
                    self.bind_local(field);
                }
            }
        }

        let whole = ast::Ident {
            name: Symbol::WHOLE,
            span: binding.span,
        };

        self.table.new_local(&whole);
    }

    fn bind_local(&mut self, name: &ast::Ident) -> LocalId {
        let local = self.table.new_local(name);
        self.locals.push((name.name, local));
        local
    }

    /// `_` cannot be read, but later phases need its type.
    fn bind_parameter(&mut self, name: &ast::Ident) {
        let local = if name.name == Symbol::UNDERSCORE {
            self.table.new_local(name)
        } else {
            self.bind_local(name)
        };

        self.table.parameters.insert(local);
    }

    /// A local whose name is reserved in Go is called `name_` in the generated code (ADR 0005).
    /// `name` in inline Go refers to something else then.
    fn resolve_inline_go(&mut self, go_code: &ast::RawText) {
        let mut unreachable = None;
        for (name, local) in &self.locals {
            let name = self.table.symbols.text(*name);
            if inline_go::mentions_variable(&go_code.text, name) {
                self.table.result.used_in_go.insert(*local);
                if inline_go::is_reserved(name) {
                    unreachable = Some(*local);
                }
            }
        }

        if let Some(local) = unreachable {
            self.table.warn_unreachable_in_go(local, go_code.span);
        }
    }

    /// Looks up a name in all scopes without reporting errors. For `::name`, that is only the root of the package.
    fn lookup(&self, namespace: Namespace, name: Symbol, is_rooted: bool) -> Option<Resolution> {
        if is_rooted {
            let root = self.table.result.package_root(self.module);
            return self.table.lookup_in_module(root, namespace, name, false);
        }

        let lexical = match namespace {
            Namespace::Value => {
                let mut locals = self.locals.iter().rev();
                let local = locals.find(|(local_name, _)| *local_name == name);
                local.map(|(_, local)| Resolution::Local(*local))
            }
            Namespace::Type => {
                let mut types = self.type_scope.iter().rev();
                let found = types.find(|(type_name, _)| *type_name == name);
                found.map(|(_, resolution)| *resolution)
            }
        };

        lexical
            .or_else(|| {
                self.table
                    .lookup_in_module(self.module, namespace, name, true)
            })
            .or_else(|| self.table.lookup_universal(self.module, namespace, name))
    }

    fn resolve_path(&mut self, path: &ast::Path, namespace: Namespace) -> Resolution {
        let Some(first) = path.segments.first() else {
            return Resolution::Err;
        };

        self.table
            .record_cursor(first.name, self.module, &self.locals, &self.type_scope);

        let (first_namespace, expected) = match path.segments.len() {
            1 => (namespace, namespace.expected()),
            _ => (Namespace::Type, "a module or type"),
        };

        let first_resolution = match self.lookup(first_namespace, first.name, path.is_rooted) {
            Some(resolution) => resolution,
            None => {
                self.report_unknown_name(first, first_namespace, expected, path.is_rooted);
                Resolution::Err
            }
        };

        let resolution =
            self.table
                .resolve_segments(first_resolution, &path.segments, namespace, self.module);
        // Modules and types share a namespace.
        let is_type = match resolution {
            Resolution::Def(def) => self.table.result.defs[def].kind != DefKind::Module,
            Resolution::Associated => false,
            _ => true,
        };

        if namespace == Namespace::Type
            && !is_type
            && let Some(last) = path.segments.last()
        {
            self.table
                .report_wrong_kind(last, resolution, namespace.expected());
        }

        resolution
    }

    fn report_unknown_name(
        &mut self,
        name: &ast::Ident,
        namespace: Namespace,
        expected: &str,
        is_rooted: bool,
    ) {
        match self.lookup(namespace.other(), name.name, is_rooted) {
            Some(found) => self.table.report_wrong_kind(name, found, expected),
            None if is_rooted => {
                let root = self.table.result.package_root(self.module);
                let known = self.table.known_names(root, namespace, Some(self.module));
                self.table
                    .report_unknown(name, namespace, Some(root), &known);
            }
            None if namespace == Namespace::Value
                && self.members.contains(&name.name)
                && self.locals.iter().any(|(local, _)| *local == Symbol::SELF) =>
            {
                self.table.report_without_self(name);
            }
            None => {
                let mut known = self
                    .table
                    .known_names(self.module, namespace, Some(self.module));
                match namespace {
                    Namespace::Value => {
                        known.extend(self.locals.iter().map(|(local, _)| *local));
                    }
                    Namespace::Type => {
                        known.extend(BuiltinType::ALL.map(BuiltinType::symbol));
                    }
                }

                self.table.report_unknown(name, namespace, None, &known);
            }
        }
    }

    /// Whether the call is `println("{name}")`, which prints the braces.
    fn prints_braces(&self, callee: &ast::Expr, arguments: &[ast::Expr]) -> bool {
        let ast::ExprKind::Path(path) = &callee.kind else {
            return false;
        };

        let [argument] = arguments else {
            return false;
        };

        let ast::ExprKind::String(text) = &argument.kind else {
            return false;
        };

        if !self.has_local_in_braces(text) {
            return false;
        }

        // The last segment of the callee is already resolved.
        let last = path.segments.last().map(|segment| segment.span);
        let mut references = self.table.result.references.iter().rev();
        let function = references.find(|reference| Some(reference.span) == last);
        function.is_some_and(|function| match function.resolution {
            Resolution::Def(def) => {
                let path = self.table.result.def_path(def, self.table.symbols);
                PRINTING_FUNCTIONS.contains(&path.as_str())
            }
            _ => false,
        })
    }

    /// Whether `text` contains `{name}` or `{name.field}` for a visible local.
    fn has_local_in_braces(&self, text: &str) -> bool {
        text.split('{').skip(1).any(|part| {
            let inner = part.split_once('}').map_or("", |(inner, _)| inner);
            let first = inner.split('.').next().unwrap_or(inner);
            self.locals
                .iter()
                .any(|(local, _)| self.table.symbols.text(*local) == first)
        })
    }

    fn resolve_lambda(&mut self, lambda: &ast::Lambda) {
        self.in_scope(|this| {
            this.check_all_unique(lambda.params.iter().map(|param| &param.name));

            for param in &lambda.params {
                if let Some(type_expr) = &param.type_expr {
                    this.visit_type(type_expr);
                }
            }

            for param in &lambda.params {
                this.bind_parameter(&param.name);
            }

            if let Some(return_type) = &lambda.return_type {
                this.visit_type(return_type);
            }

            this.visit_block(&lambda.body);
        });
    }

    /// Resolves the pattern of an arm. Its names have to be unique.
    fn resolve_arm_pattern(&mut self, pattern: &ast::Pattern) {
        let locals_before = self.locals.len();
        let problems_before = self.table.diagnostics.len();
        self.visit_pattern(pattern);

        if self.table.diagnostics.len() == problems_before {
            let bound = self.locals[locals_before..].iter();
            let bound = bound.map(|(name, local)| ast::Ident {
                name: *name,
                span: self.table.result.locals[*local].span,
            });

            let bound: Vec<ast::Ident> = bound.collect();
            self.check_all_unique(bound.iter());
        }
    }
}

/// Only handles nodes that affect names and scopes. Everything else uses the default traversal.
impl Visitor for BodyResolver<'_, '_> {
    fn visit_type(&mut self, type_expr: &ast::TypeExpr) {
        match &type_expr.kind {
            ast::TypeExprKind::Path { path, .. } => {
                self.resolve_path(path, Namespace::Type);
            }
            ast::TypeExprKind::Duck { fields, .. } => {
                self.check_all_unique(fields.iter().map(|field| &field.name));
            }
            ast::TypeExprKind::TypeOf(name) => {
                self.resolve_path(&ast::Path::of_name(name), Namespace::Value);
            }
            _ => {}
        }

        walk_type(self, type_expr);
    }

    fn visit_block(&mut self, block: &ast::Block) {
        self.in_scope(|this| walk_block(this, block));
    }

    fn visit_stmt(&mut self, stmt: &ast::Stmt) {
        walk_stmt(self, stmt);

        // Bind the name last: in `let x = x + 1`, the right `x` is the outer one.
        if let ast::StmtKind::Let(let_stmt) = &stmt.kind {
            self.bind(&let_stmt.binding);
        }
    }

    fn visit_expr(&mut self, expr: &ast::Expr) {
        match &expr.kind {
            ast::ExprKind::GoBlock(go_code) => self.resolve_inline_go(go_code),
            ast::ExprKind::Path(path) => {
                self.resolve_path(path, Namespace::Value);
            }
            ast::ExprKind::Duck(fields) => {
                self.check_all_unique(fields.iter().map(|field| &field.name));
                walk_expr(self, expr);
            }
            ast::ExprKind::Struct { path, fields, .. } => {
                self.resolve_path(path, Namespace::Type);
                self.check_all_unique(fields.iter().map(|field| &field.name));
                walk_expr(self, expr);
            }
            ast::ExprKind::Call {
                callee, arguments, ..
            } => {
                walk_expr(self, expr);

                if self.prints_braces(callee, arguments) {
                    self.table.warn_braces_in_printed(arguments[0].span);
                }
            }
            ast::ExprKind::Lambda(lambda) => self.resolve_lambda(lambda),
            ast::ExprKind::For(for_expr) => {
                self.visit_expr(&for_expr.iterable);
                self.in_scope(|this| {
                    match for_expr.binding.as_name() {
                        // The loop needs a local for each element, even for `_`.
                        Some(name) => {
                            this.bind_local(name);
                        }
                        None => this.bind(&for_expr.binding),
                    }

                    this.visit_block(&for_expr.body);
                });
            }
            ast::ExprKind::Match(match_expr) => {
                self.visit_expr(&match_expr.scrutinee);

                for arm in &match_expr.arms {
                    self.in_scope(|this| {
                        this.resolve_arm_pattern(&arm.pattern);

                        if let Some(guard) = &arm.guard {
                            this.visit_expr(guard);
                        }

                        this.visit_expr(&arm.body);
                    });
                }
            }
            // Field names depend on the type of the target, so the type checker resolves them.
            _ => walk_expr(self, expr),
        }
    }

    /// A path or a tag that starts with an uppercase letter refers to a function or component (ADR 0006).
    fn visit_markup(&mut self, node: &ast::MarkupNode) {
        if let ast::MarkupNode::Element(element) = node {
            let opening = ast::Path::of_tag(&element.name, self.table.symbols);
            if let Some(opening) = &opening {
                let resolution = self.resolve_path(opening, Namespace::Value);
                let closing = element.closing_name.as_ref();
                // Unknown names and mismatched closing tags are already reported.
                if let Some(closing) = closing.filter(|closing| closing.name == element.name.name)
                    && resolution != Resolution::Err
                    && let Some(closing) = ast::Path::of_tag(closing, self.table.symbols)
                {
                    self.resolve_path(&closing, Namespace::Value);
                }
            }

            for (index, attribute) in element.attributes.iter().enumerate() {
                let name = &attribute.name;
                let mut earlier = element.attributes[..index].iter();
                if let Some(first) = earlier.find(|earlier| earlier.name.name == name.name) {
                    self.table.report_duplicate(name, first.name.span);
                }

                if opening.is_none() {
                    self.table.warn_attribute_of_react(name);
                }

                // `href="/users/{id}"` is not interpolated.
                if let Some(ast::MarkupAttributeValue::Text(text)) = &attribute.value
                    && self.has_local_in_braces(&text.value)
                {
                    self.table.warn_braces_in_attribute(text);
                }
            }
        }

        walk_markup(self, node);
    }

    fn visit_pattern(&mut self, pattern: &ast::Pattern) {
        match &pattern.kind {
            // In a payload, the name of a type is a type test (`.some(String)`).
            // Any other name binds the payload (`.some(user)`), even if a module is called like it.
            ast::PatternKind::Name(name) => {
                let is_module = |found: &Resolution| matches!(found, Resolution::Def(def) if self.table.result.defs[*def].kind == DefKind::Module);

                let found = self.lookup(Namespace::Type, name.name, false);
                match found.filter(|found| !is_module(found)) {
                    Some(found) => self.table.record(name.span, found),
                    None => {
                        self.bind_local(name);
                    }
                }
            }
            ast::PatternKind::Alternatives(alternatives) => {
                for alternative in alternatives {
                    let before = self.locals.len();
                    self.visit_pattern(alternative);

                    // A name bound by one alternative would have no value in the others.
                    if let Some((_, local)) = self.locals.get(before) {
                        self.table.report_name_in_alternative(*local);
                    }
                }
            }
            _ => walk_pattern(self, pattern),
        }

        if let ast::PatternKind::TypedBinding { name, .. } = &pattern.kind {
            self.bind_local(name);
        }
    }
}
