//! Step 3: signatures and bodies. Locals, generic parameters and `Self` are in lexical scopes on top of the module scope.
//! Names are looked up from the innermost scope outwards.

use super::symbol_table::{ItemWork, SymbolTable, expected_for, other_namespace};
use super::{BuiltinType, DefId, DefKind, Definition, LocalId, Namespace, Resolution};
use crate::backend::inline_go;
use crate::diagnostics::{Diagnostic, Edit, Fix, Label, codes};
use crate::frontend::ast;
use crate::frontend::ast::visit::{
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

pub(super) fn resolve_bodies(tables: &mut SymbolTable<'_>) {
    let work = std::mem::take(&mut tables.items);
    for ItemWork { module, item } in work {
        let mut resolver = BodyResolver {
            tables: &mut *tables,
            module,
            locals: Vec::new(),
            type_scope: Vec::new(),
            members: Vec::new(),
        };

        resolver.item(item);
    }
}

struct BodyResolver<'tables, 'tree> {
    tables: &'tables mut SymbolTable<'tree>,
    module: DefId,
    /// Visible locals, innermost last. Names can repeat, because shadowing is allowed.
    locals: Vec<(Symbol, LocalId)>,
    /// Generic parameters and `Self`, innermost last.
    type_scope: Vec<(Symbol, Resolution)>,
    /// The fields and methods of the enclosing struct, which need `self.`.
    members: Vec<Symbol>,
}

/// The lengths of the scopes, to restore them when a nested scope ends.
#[derive(Clone, Copy)]
struct ScopeMark {
    locals: usize,
    types: usize,
}

impl BodyResolver<'_, '_> {
    fn enter(&self) -> ScopeMark {
        ScopeMark {
            locals: self.locals.len(),
            types: self.type_scope.len(),
        }
    }

    fn leave(&mut self, mark: ScopeMark) {
        self.locals.truncate(mark.locals);
        self.type_scope.truncate(mark.types);
    }

    fn def_at(&self, span: Span) -> DefId {
        match self.tables.definitions.get(&span) {
            Some(def) => *def,
            None => bug!("no definition collected at {span:?}"),
        }
    }

    fn item(&mut self, item: &ast::Item) {
        match &item.kind {
            ast::ItemKind::TypeAlias(alias) => {
                let def = self.def_at(alias.name.span);
                self.generics(def, &alias.generics);
                self.visit_type(&alias.type_expr);
            }
            ast::ItemKind::Struct(struct_item) => self.struct_item(struct_item),
            ast::ItemKind::Function(function) => {
                let def = self.def_at(function.name.span);
                self.function(def, function, false);
            }
            ast::ItemKind::Extend(extend) => {
                let def = self.def_at(extend.span);
                self.generics(def, &extend.generics);
                self.visit_type(&extend.target);
                self.type_scope
                    .push((Symbol::SELF_TYPE, Resolution::SelfType(def)));
                self.methods(&extend.methods);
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

    fn struct_item(&mut self, struct_item: &ast::StructItem) {
        let def = self.def_at(struct_item.name.span);
        self.type_scope
            .push((Symbol::SELF_TYPE, Resolution::Def(def)));
        self.generics(def, &struct_item.generics);
        self.check_all_unique(struct_item.fields.iter().map(|field| &field.name));

        for field in &struct_item.fields {
            self.visit_type(&field.type_expr);
        }

        if let Some(methods) = &struct_item.methods {
            let fields = struct_item.fields.iter().map(|field| &field.name);
            let functions = methods.iter().map(|method| &method.function.name);
            self.members = fields.chain(functions).map(|member| member.name).collect();
            self.methods(methods);
        }
    }

    fn methods(&mut self, methods: &[ast::Method]) {
        for method in methods {
            let def = self.def_at(method.function.name.span);
            self.function(def, &method.function, method.static_keyword.is_none());
        }
    }

    fn function(&mut self, def: DefId, function: &ast::Function, has_self: bool) {
        let mark = self.enter();
        self.generics(def, &function.generics);

        if has_self {
            // `self` has no declaration, so go-to-definition leads to the method name.
            let name = Symbol::SELF;
            let local = self.tables.locals.push(super::Local {
                name,
                span: function.name.span,
            });

            self.locals.push((name, local));
            self.tables.self_locals.insert(def, local);
            self.tables.parameters.insert(local);
        }

        self.check_all_unique(function.params.iter().map(|param| &param.name));

        for param in &function.params {
            self.visit_type(&param.type_expr);
        }

        for param in &function.params {
            let local = self.bind_local(&param.name);
            self.tables.parameters.insert(local);
        }

        if let Some(return_type) = &function.return_type {
            self.visit_type(return_type);
        }

        if let Some(body) = &function.body {
            self.visit_block(body);
        }

        self.leave(mark);
    }

    /// Declares all generic parameters before resolving constraints, which can mention any of them.
    fn generics(&mut self, owner: DefId, generics: &[ast::GenericParam]) {
        self.check_all_unique(generics.iter().map(|generic| &generic.name));

        for generic in generics {
            let def = self.tables.new_def(Definition {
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

    /// Reports duplicate names in a list of parameters, fields or generics.
    fn check_all_unique<'name>(&mut self, names: impl Iterator<Item = &'name ast::Ident>) {
        let mut seen: Vec<&ast::Ident> = Vec::new();
        for name in names {
            match seen.iter().find(|previous| previous.name == name.name) {
                Some(previous) => {
                    self.tables
                        .report_duplicate(name.name, name.span, previous.span);
                }
                None => seen.push(name),
            }
        }
    }

    /// Binds the names of `let`, `const` or `for`. `_` binds nothing.
    fn bind(&mut self, binding: &ast::Binding) {
        if binding.as_name().is_none() {
            let names = binding.names().into_iter();
            self.check_all_unique(names.filter(|name| name.name != Symbol::UNDERSCORE));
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

        self.tables.new_local(&whole);
    }

    fn bind_local(&mut self, name: &ast::Ident) -> LocalId {
        let local = self.tables.new_local(name);
        self.locals.push((name.name, local));
        local
    }

    /// A local whose name is reserved in Go is called `name_` in the generated code, so `name` in inline Go refers to something else (ADR
    /// 0005).
    fn warn_unreachable_locals(&mut self, go_code: &ast::RawText) {
        for (name, local) in &self.locals {
            if inline_go::mentions_variable(&go_code.text, self.tables.text(*name)) {
                self.tables.used_in_go.insert(*local);
            }
        }

        let tables = &*self.tables;
        let mut locals = self
            .locals
            .iter()
            .rev()
            .map(|(name, local)| (tables.text(*name), local));
        let found = locals.find(|(name, _)| {
            inline_go::is_reserved(name) && inline_go::mentions_variable(&go_code.text, name)
        });

        let Some((name, local)) = found.map(|(name, local)| (name.to_string(), *local)) else {
            return;
        };

        let declaration = self.tables.locals[local].span;
        self.tables.diagnostics.push(
            Diagnostic::warning(
                codes::UNREACHABLE_LOCAL_IN_GO,
                format!("`{name}` in inline Go does not mean the variable `{name}`"),
                Label::new(go_code.span, format!("Go reserves `{name}`")),
            )
            .with_secondary(declaration, "this variable has another name in Go")
            .with_help("rename the variable to use it in inline Go"),
        );
    }

    /// Looks up a name in all scopes without reporting errors.
    fn lookup(&self, namespace: Namespace, name: Symbol) -> Option<Resolution> {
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
                self.tables
                    .lookup_in_module(self.module, namespace, name, true)
            })
            .or_else(|| self.tables.lookup_universal(self.module, namespace, name))
    }

    fn path(&mut self, path: &ast::Path, namespace: Namespace) -> Resolution {
        let Some(first) = path.segments.first() else {
            return Resolution::Err;
        };

        self.tables
            .record_cursor(first.name, self.module, &self.locals, &self.type_scope);

        let first_namespace = if path.segments.len() == 1 {
            namespace
        } else {
            Namespace::Type
        };

        let found = if path.is_rooted {
            let root = self.tables.package_root(self.module);
            self.tables
                .lookup_in_module(root, first_namespace, first.name, false)
        } else {
            self.lookup(first_namespace, first.name)
        };

        let first_resolution = match found {
            Some(resolution) => resolution,
            None => {
                let expected = if path.segments.len() == 1 {
                    expected_for(namespace)
                } else {
                    "a module or type"
                };

                self.report_missing(first, first_namespace, expected, path.is_rooted);
                Resolution::Err
            }
        };

        self.tables
            .resolve_rest(first_resolution, &path.segments, namespace, self.module)
    }

    fn report_missing(
        &mut self,
        name: &ast::Ident,
        namespace: Namespace,
        expected: &str,
        is_rooted: bool,
    ) {
        let other = other_namespace(namespace);
        let found_elsewhere = if is_rooted {
            let root = self.tables.package_root(self.module);
            self.tables.lookup_in_module(root, other, name.name, false)
        } else {
            self.lookup(other, name.name)
        };

        match found_elsewhere {
            Some(found) => self.tables.report_wrong_kind(name, found, expected),
            None if is_rooted => {
                let root = self.tables.package_root(self.module);
                let known = self.tables.names_in(root, namespace, Some(self.module));
                self.tables
                    .report_unknown(name, namespace, Some(root), &known);
            }
            None if namespace == Namespace::Value
                && self.members.contains(&name.name)
                && self.locals.iter().any(|(local, _)| *local == Symbol::SELF) =>
            {
                self.tables.report_without_self(name);
            }
            None => {
                let mut known = self
                    .tables
                    .names_in(self.module, namespace, Some(self.module));
                match namespace {
                    Namespace::Value => {
                        known.extend(self.locals.iter().map(|(local, _)| *local));
                    }
                    Namespace::Type => {
                        known.extend(BuiltinType::ALL.map(BuiltinType::symbol));
                    }
                }

                self.tables.report_unknown(name, namespace, None, &known);
            }
        }
    }

    /// Warns about `className`, and about `href="/users/{id}"`, which is not interpolated.
    fn check_attribute(&mut self, attribute: &ast::MarkupAttribute, is_html: bool) {
        let name = &attribute.name;
        let meant = match self.tables.text(name.name) {
            "className" => Some("class"),
            "htmlFor" => Some("for"),
            _ => None,
        };

        if let Some(meant) = meant.filter(|_| is_html) {
            let diagnostic = Diagnostic::warning(
                codes::LITERAL_ATTRIBUTE,
                format!("HTML has no attribute `{}`", self.tables.text(name.name)),
                Label::new(name.span, "the browser ignores it"),
            );

            self.tables
                .diagnostics
                .push(diagnostic.with_correction(name.span, meant));
        }

        let Some(ast::MarkupAttributeValue::Text(text)) = &attribute.value else {
            return;
        };

        if self.has_local_in_braces(&text.value) {
            self.tables.diagnostics.push(
                Diagnostic::warning(
                    codes::LITERAL_ATTRIBUTE,
                    "nothing is filled in between quotes",
                    Label::new(text.span, "the braces are part of the text"),
                )
                .with_help(format!("write `{{f\"{}\"}}`", text.value)),
            );
        }
    }

    /// Warns about `println("{name}")`, which prints the braces.
    fn check_printed(&mut self, callee: &ast::Expr, arguments: &[ast::Expr]) {
        let ast::ExprKind::Path(path) = &callee.kind else {
            return;
        };

        if let [argument] = arguments
            && let ast::ExprKind::String(text) = &argument.kind
            && self.has_local_in_braces(text)
            && self.is_printing_function(path)
        {
            self.tables.diagnostics.push(
                Diagnostic::warning(
                    codes::LITERAL_BRACES,
                    "the braces are part of the text",
                    Label::new(argument.span, "nothing is filled in"),
                )
                .with_help("only a format string takes values: `f\"... {value} ...\"`")
                .with_fix(Fix::new(
                    "Make it a format string",
                    Edit::insert_before(argument.span, "f"),
                )),
            );
        }
    }

    /// Whether `path` refers to one of `PRINTING_FUNCTIONS`. It must already be resolved.
    fn is_printing_function(&self, path: &ast::Path) -> bool {
        let last = path.segments.last().map(|segment| segment.span);
        let mut references = self.tables.references.iter().rev();
        let found = references.find(|reference| Some(reference.span) == last);
        let Some(Resolution::Def(def)) = found.map(|reference| reference.resolution) else {
            return false;
        };

        let path = super::def_path(&self.tables.defs, def, self.tables.symbols);
        PRINTING_FUNCTIONS.contains(&path.as_str())
    }

    /// Whether `text` contains `{name}` or `{name.field}` for a visible local.
    fn has_local_in_braces(&self, text: &str) -> bool {
        text.split('{').skip(1).any(|part| {
            let inner = part.split_once('}').map_or("", |(inner, _)| inner);
            let first = inner.split('.').next().unwrap_or(inner);
            self.locals
                .iter()
                .any(|(local, _)| self.tables.text(*local) == first)
        })
    }

    fn lambda(&mut self, lambda: &ast::Lambda) {
        let mark = self.enter();
        self.check_all_unique(lambda.params.iter().map(|param| &param.name));

        for param in &lambda.params {
            if let Some(type_expr) = &param.type_expr {
                self.visit_type(type_expr);
            }
        }

        for param in &lambda.params {
            let local = self.bind_local(&param.name);
            self.tables.parameters.insert(local);
        }

        if let Some(return_type) = &lambda.return_type {
            self.visit_type(return_type);
        }

        self.visit_block(&lambda.body);
        self.leave(mark);
    }

    /// Resolves the pattern of an arm. Its names have to be unique.
    fn arm_pattern(&mut self, pattern: &ast::Pattern) {
        let before = self.locals.len();
        let problems_before = self.tables.diagnostics.len();
        self.visit_pattern(pattern);

        if self.tables.diagnostics.len() > problems_before {
            return;
        }

        let bound = &self.locals[before..];
        let duplicate = bound.iter().enumerate().find_map(|(index, (name, local))| {
            let mut earlier = bound[..index].iter();
            let (_, previous) = earlier.find(|(other, _)| other == name)?;
            Some((*name, *local, *previous))
        });

        if let Some((name, local, previous)) = duplicate {
            let span = self.tables.locals[local].span;
            let previous = self.tables.locals[previous].span;
            self.tables.report_duplicate(name, span, previous);
        }
    }

    /// A name bound by one alternative would have no value in the others.
    fn check_alternative(&mut self, locals_before: usize) {
        if let Some((name, local)) = self.locals.get(locals_before) {
            let span = self.tables.locals[*local].span;
            let name = self.tables.text(*name).to_string();
            self.tables.diagnostics.push(
                Diagnostic::error(
                    codes::NAME_IN_ALTERNATIVES,
                    format!("`{name}` would not have a value in every alternative"),
                    Label::new(span, "a pattern with `|` cannot bind names"),
                )
                .with_help("write `_`, or an arm for each alternative"),
            );
        }
    }
}

/// Only handles nodes that affect names and scopes. Everything else uses the default traversal.
impl Visitor for BodyResolver<'_, '_> {
    fn visit_type(&mut self, type_expr: &ast::TypeExpr) {
        match &type_expr.kind {
            ast::TypeExprKind::Path { path, .. } => {
                self.path(path, Namespace::Type);
            }
            ast::TypeExprKind::Duck { fields, .. } => {
                self.check_all_unique(fields.iter().map(|field| &field.name));
            }
            ast::TypeExprKind::TypeOf(name) => {
                self.path(&ast::Path::of_name(name), Namespace::Value);
            }
            _ => {}
        }

        walk_type(self, type_expr);
    }

    fn visit_block(&mut self, block: &ast::Block) {
        let mark = self.enter();
        walk_block(self, block);
        self.leave(mark);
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
            ast::ExprKind::GoBlock(go_code) => self.warn_unreachable_locals(go_code),
            ast::ExprKind::Path(path) => {
                self.path(path, Namespace::Value);
            }
            ast::ExprKind::Duck(fields) => {
                self.check_all_unique(fields.iter().map(|field| &field.name));
                walk_expr(self, expr);
            }
            ast::ExprKind::Struct { path, fields, .. } => {
                self.path(path, Namespace::Type);
                self.check_all_unique(fields.iter().map(|field| &field.name));
                walk_expr(self, expr);
            }
            ast::ExprKind::Call {
                callee, arguments, ..
            } => {
                walk_expr(self, expr);
                self.check_printed(callee, arguments);
            }
            ast::ExprKind::Lambda(lambda) => self.lambda(lambda),
            ast::ExprKind::For(for_expr) => {
                self.visit_expr(&for_expr.iterable);
                let mark = self.enter();

                match for_expr.binding.as_name() {
                    // The loop needs a local for each element, even for `_`.
                    Some(name) => {
                        self.bind_local(name);
                    }
                    None => self.bind(&for_expr.binding),
                }

                self.visit_block(&for_expr.body);
                self.leave(mark);
            }
            ast::ExprKind::Match(match_expr) => {
                self.visit_expr(&match_expr.scrutinee);

                for arm in &match_expr.arms {
                    let mark = self.enter();
                    self.arm_pattern(&arm.pattern);

                    if let Some(guard) = &arm.guard {
                        self.visit_expr(guard);
                    }

                    self.visit_expr(&arm.body);
                    self.leave(mark);
                }
            }
            // Field names depend on the type of the target, so the type checker resolves them.
            _ => walk_expr(self, expr),
        }
    }

    /// A path or a tag that starts with an uppercase letter refers to a function or component (ADR 0006).
    fn visit_markup(&mut self, node: &ast::MarkupNode) {
        if let ast::MarkupNode::Element(element) = node
            && let Some(opening) = ast::Path::of_tag(&element.name, self.tables.symbols)
        {
            let resolution = self.path(&opening, Namespace::Value);
            let closing = element.closing_name.as_ref();
            // Unknown names and mismatched closing tags are already reported.
            if let Some(closing) = closing.filter(|closing| closing.name == element.name.name)
                && resolution != Resolution::Err
                && let Some(closing) = ast::Path::of_tag(closing, self.tables.symbols)
            {
                self.path(&closing, Namespace::Value);
            }
        }

        if let ast::MarkupNode::Element(element) = node {
            let is_html = ast::Path::of_tag(&element.name, self.tables.symbols).is_none();
            for attribute in &element.attributes {
                self.check_attribute(attribute, is_html);
            }
        }

        walk_markup(self, node);
    }

    fn visit_pattern(&mut self, pattern: &ast::Pattern) {
        match &pattern.kind {
            // In a payload, the name of a type is a type test (`.some(String)`). Any other name binds the payload (`.some(user)`).
            ast::PatternKind::Name(name) => match self.lookup(Namespace::Type, name.name) {
                Some(resolution) => self.tables.record(name.span, resolution),
                None => {
                    self.bind_local(name);
                }
            },
            ast::PatternKind::Alternatives(alternatives) => {
                for alternative in alternatives {
                    let before = self.locals.len();
                    self.visit_pattern(alternative);
                    self.check_alternative(before);
                }
            }
            _ => walk_pattern(self, pattern),
        }

        if let ast::PatternKind::TypedBinding { name, .. } = &pattern.kind {
            self.bind_local(name);
        }
    }
}
