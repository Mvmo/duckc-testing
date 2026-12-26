use std::borrow::Cow;

use super::{BuiltinType, DefKind, Resolution, Resolutions, resolve_names};
use crate::collections::TypedIndex;
use crate::diagnostics::Diagnostic;
use crate::frontend::{SourceModule, SourceTree};
use crate::source::{FileId, Span, Symbol, Symbols};

const STD_SOURCE: &str = "
module io {
    fn println(text: String) {}
}

fn assert(condition: Bool) {}
";

/// The user's file is file 0, the minimal std above is file 1.
fn resolve(source: &str) -> (Resolutions, Vec<Diagnostic>) {
    let (resolutions, diagnostics, _) = resolve_with_symbols(source);
    (resolutions, diagnostics)
}

fn resolve_with_symbols(source: &str) -> (Resolutions, Vec<Diagnostic>, Symbols) {
    let mut symbols = Symbols::default();
    let user = crate::frontend::parser::parse_module(source, FileId::from_index(0), &mut symbols);
    assert!(user.diagnostics.is_empty(), "{:?}", user.diagnostics);
    let std =
        crate::frontend::parser::parse_module(STD_SOURCE, FileId::from_index(1), &mut symbols);
    let mut tree = SourceTree::new(module(Symbol::EMPTY, vec![Cow::Owned(user.module)]));
    let std = tree.add_package(module(Symbol::STD, vec![Cow::Owned(std.module)]));
    tree.add_dependency(tree.program, Symbol::STD, std);
    let (resolutions, mut diagnostics) = resolve_names(&tree, &mut symbols);
    diagnostics.retain(|diagnostic| !diagnostic.code.is_lint);
    (resolutions, diagnostics, symbols)
}

fn module(
    name: Symbol,
    files: Vec<Cow<'static, crate::frontend::ast::Module>>,
) -> SourceModule<'static> {
    SourceModule {
        name,
        declaration: None,
        files,
        is_missing: false,
    }
}

fn resolve_clean(source: &str) -> Resolutions {
    let (resolutions, diagnostics) = resolve(source);
    let messages: Vec<&str> = diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    assert!(messages.is_empty(), "unexpected diagnostics: {messages:?}");
    resolutions
}

/// The byte offset of the `occurrence`-th (zero-based) `needle`.
fn offset(source: &str, needle: &str, occurrence: usize) -> u32 {
    let Some((position, _)) = source.match_indices(needle).nth(occurrence) else {
        panic!("`{needle}` does not occur {} times", occurrence + 1);
    };

    u32::try_from(position).unwrap_or(u32::MAX)
}

/// The declaration of the name at `offset`.
fn definition_at(resolutions: &Resolutions, offset: u32) -> Option<Span> {
    let file = FileId::from_index(0);
    match resolutions.reference_at(file, offset)?.resolution {
        Resolution::Def(def) | Resolution::SelfType(def) => Some(resolutions.defs[def].name_span),
        Resolution::Local(local) => Some(resolutions.locals[local].span),
        _ => None,
    }
}

/// Checks that go-to-definition leads from the `from`-th to the `target`-th occurrence of `name`.
fn assert_definition(source: &str, name: &str, from: usize, target: usize) {
    let resolutions = resolve_clean(source);
    let found = definition_at(&resolutions, offset(source, name, from) + 1);
    let expected = offset(source, name, target);
    assert_eq!(
        found.map(|span| span.start),
        Some(expected),
        "go-to-definition of `{name}` #{from}"
    );
}

fn codes(diagnostics: &[Diagnostic]) -> Vec<String> {
    diagnostics
        .iter()
        .map(|diagnostic| diagnostic.code.to_string())
        .collect()
}

#[test]
fn locals_resolve_to_their_binding_and_shadowing_uses_the_outer_value() {
    let source = "fn main() { let total = 1; let total = total + 1; total; }";
    // The `total` in `total + 1` is the first binding; the last use is the second one.
    assert_definition(source, "total", 2, 0);
    assert_definition(source, "total", 3, 1);
}

#[test]
fn parameters_lambdas_loops_and_match_arms_bind_locals() {
    let source = "
fn run(items: Int[]) {
    for item in items { item; }
    const twice = fn(value: Int) -> Int { value * 2 };
    match items {
        list: Int[] => list,
        rest => rest,
    };
}";
    assert_definition(source, "items", 1, 0);

    // Occurrences of `item`: items, item (binding), items, item (use), items.
    assert_definition(source, "item", 3, 1);
    assert_definition(source, "value", 1, 0);
    assert_definition(source, "list", 1, 0);
    assert_definition(source, "rest", 1, 0);
}

#[test]
fn items_are_visible_before_their_definition() {
    let source = "fn main() { helper(); } fn helper() {}";
    assert_definition(source, "helper", 0, 1);
}

#[test]
fn imports_lead_to_the_original_definition() {
    let source = "use std::io::println; fn main() { println(\"x\"); }";
    let (resolutions, diagnostics, symbols) = resolve_with_symbols(source);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let call = offset(source, "println", 1);
    let reference = resolutions.reference_at(FileId::from_index(0), call);
    let Some(Resolution::Def(def)) = reference.map(|reference| reference.resolution) else {
        panic!("println is not resolved: {reference:?}");
    };

    assert_eq!(resolutions.def_path(def, &symbols), "std::io::println");
    assert_eq!(resolutions.defs[def].name_span.file, FileId::from_index(1));
}

#[test]
fn every_path_segment_is_resolved() {
    let source = "fn main() { std::io::println(\"x\"); }";
    let resolutions = resolve_clean(source);
    let io_offset = offset(source, "io", 0);
    let span = Span::new(FileId::from_index(0), io_offset, io_offset + 2);
    let Some(Resolution::Def(module)) = resolutions.resolution_at(span) else {
        panic!("`io` is not resolved");
    };

    assert_eq!(resolutions.defs[module].kind, DefKind::Module);
}

#[test]
fn imports_may_build_on_other_imports() {
    let source = "
use Y::{deep};
use X::{Y};
module X { module Y { fn deep() {} } }
fn main() { deep(); Y::deep(); }";
    assert_definition(source, "deep", 2, 1);
    assert_definition(source, "deep", 3, 1);
}

#[test]
fn rooted_paths_start_at_the_package_root() {
    let source = "fn helper() {} module inner { fn call() { ::helper(); } }";
    assert_definition(source, "helper", 1, 0);
}

#[test]
fn static_methods_resolve_through_their_struct() {
    let source = "
struct Point { x: Int } impl {
    static fn origin() -> Self { Point { x: 0 } }
    fn origin() -> Int { self.x }
}
fn main() { Point::origin(); }";
    assert_definition(source, "origin", 2, 0);
    assert_definition(source, "Point", 2, 0);

    // `Self` also refers to the struct.
    let resolutions = resolve_clean(source);
    let target = definition_at(&resolutions, offset(source, "Self", 0));
    assert_eq!(
        target.map(|span| span.start),
        Some(offset(source, "Point", 0))
    );
}

#[test]
fn self_in_methods_leads_to_the_method() {
    let source = "struct Point { x: Int } impl { fn get() -> Int { self.x } }";
    let resolutions = resolve_clean(source);
    let target = definition_at(&resolutions, offset(source, "self", 0));
    assert_eq!(
        target.map(|span| span.start),
        Some(offset(source, "get", 0))
    );
}

#[test]
fn generic_parameters_are_scoped_to_their_item() {
    let source = "fn first<T>(items: T[]) -> T { items[0] } struct Box<T> { value: T }";
    assert_definition(source, "T", 1, 0);
    assert_definition(source, "T", 2, 0);
    assert_definition(source, "T", 4, 3);
}

#[test]
fn names_in_tag_payload_patterns_bind_unless_they_are_types() {
    let source = "
fn main() {
    const value: .some(String) | .none = .none;
    match value {
        .some(String) => 1,
        .some(text) => 2,
        .none => 3,
    };
}";
    let resolutions = resolve_clean(source);
    let string = offset(source, "String", 1);
    let span = Span::new(FileId::from_index(0), string, string + 6);
    assert_eq!(
        resolutions.resolution_at(span),
        Some(Resolution::Builtin(BuiltinType::String))
    );

    let text = offset(source, "text", 0);
    let text_span = Span::new(FileId::from_index(0), text, text + 4);
    assert!(matches!(
        resolutions.resolution_at(text_span),
        Some(Resolution::Local(_))
    ));
}

#[test]
fn methods_from_extensions_are_left_to_the_type_checker() {
    let source = "struct Point { x: Int } fn main() { Point::from_extension(); Int::parse(); }";
    let resolutions = resolve_clean(source);
    let call = offset(source, "from_extension", 0);
    let span = Span::new(FileId::from_index(0), call, call + 14);
    assert_eq!(
        resolutions.resolution_at(span),
        Some(Resolution::Associated)
    );
}

#[test]
fn several_errors_are_reported_per_file() {
    let source = "
fn main() {
    missing_one();
    let value: MissingType = missing_two;
    std::io::absent();
}
fn main() {}";
    let (_, diagnostics) = resolve(source);
    assert_eq!(
        codes(&diagnostics),
        ["E0401", "E0401", "E0401", "E0401", "E0402"]
    );
}

#[test]
fn failed_imports_are_reported_once() {
    let source = "use std::io::absent; fn main() { absent(); absent(); }";
    let (_, diagnostics) = resolve(source);
    assert_eq!(codes(&diagnostics), ["E0401"]);
}

#[test]
fn unknown_names_suggest_an_import() {
    let source = "fn main() { println(\"x\"); }";
    let (_, diagnostics) = resolve(source);
    let help = diagnostics
        .first()
        .and_then(|diagnostic| diagnostic.help.clone());
    assert_eq!(
        help.as_deref(),
        Some("a definition with this name exists; import it with `use std::io::println;`")
    );
}

#[test]
fn missing_modules_do_not_cause_follow_up_errors() {
    // `module absent;` has no files here. Uses of it must not cause errors.
    let source = "module absent; use absent::thing; fn main() { absent::other(); thing(); }";
    let (_, diagnostics) = resolve(source);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn references_are_sorted_and_do_not_overlap() {
    let source = "use std::io::println; fn main() { let text = \"x\"; println(text); }";
    let resolutions = resolve_clean(source);
    for pair in resolutions.references.windows(2) {
        let (left, right) = (pair[0].span, pair[1].span);
        assert!(
            (left.file.index(), left.end) <= (right.file.index(), right.start),
            "{left:?} overlaps {right:?}"
        );
    }
}

#[test]
fn a_module_cannot_hide_the_standard_library() {
    let (_, diagnostics) = resolve("module std {} fn main() { std::io::println(\"a\"); }");
    assert_eq!(codes(&diagnostics), ["E0402"]);

    assert_eq!(
        diagnostics[0].message,
        "`std` is already the name of the standard library"
    );
}

#[test]
fn imports_from_the_wrong_module_name_the_right_one() {
    for (path, expected) in [
        ("inner::println", "there is `std::io::println`"),
        ("std::io::Html", "`Html` can be used without a `use`"),
    ] {
        let (_, diagnostics) = resolve(&format!("use {path}; module inner {{}} fn main() {{}}"));
        let help = diagnostics.iter().find_map(|found| found.help.as_deref());
        assert_eq!(help, Some(expected));
    }
}
