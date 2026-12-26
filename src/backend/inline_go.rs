//! Text searches in inline Go (`go { ... }`, ADR 0005), which is not parsed. Literals and comments are ignored.

use std::borrow::Cow;

/// Go keywords, and the predeclared names and methods that the generated code uses.
/// Others (`min`, `copy`, ...) can be shadowed by Duck locals.
const GO_RESERVED_NAMES: &[&str] = &[
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "fallthrough",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "map",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "type",
    "var",
    "any",
    "append",
    "bool",
    "byte",
    "error",
    "false",
    "float64",
    "int",
    "len",
    "make",
    "new",
    "nil",
    "panic",
    "rune",
    "string",
    "true",
    "uint",
    "duckrt",
    "slices",
    "DuckEq",
    "DuckHash",
    "DuckOrd",
    "DuckString",
];

/// Whether a local called `name` is renamed in Go, so inline Go cannot use it.
/// Its new name ends in `_`. Such names are renamed too, so `type` and `type_` stay different.
pub(crate) fn is_reserved(name: &str) -> bool {
    let stem = name.trim_end_matches('_');
    let mut generated = ["tmp__", "param__"].iter();
    GO_RESERVED_NAMES.contains(&stem) || generated.any(|prefix| stem.starts_with(prefix))
}

/// Whether Go code uses `name` as a variable.
/// Reserved names do not count in `len(...)`, `map[...]` and `value.(type)`, where they have their Go meaning.
pub(crate) fn mentions_variable(go_code: &str, name: &str) -> bool {
    let code = without_literals(go_code);
    code.match_indices(name).any(|(start, _)| {
        let before = code[..start].chars().next_back();
        let after = code[start + name.len()..].chars().next();
        before.is_none_or(|before| !is_identifier(before) && before != '.')
            && after.is_none_or(|after| !is_identifier(after) && after != '(' && after != '[')
            && !code[..start].ends_with(".(")
    })
}

/// The first identifier that looks like a generated name (`Tag__none`, `St_Point`, `Fn_main`, `Duck_x_y`, `Gl_count`, `Json_3`).
pub(crate) fn find_generated_name(go_code: &str) -> Option<String> {
    const GENERATED_NAME_PREFIXES: [&str; 6] = ["Tag__", "St_", "Fn_", "Duck_", "Gl_", "Json_"];

    without_literals(go_code)
        .split(|character: char| !is_identifier(character))
        .find(|word| {
            GENERATED_NAME_PREFIXES
                .iter()
                .any(|prefix| word.len() > prefix.len() && word.starts_with(prefix))
        })
        .map(str::to_string)
}

/// Whether Go code assigns to a place rooted at `(*self)`.
pub(crate) fn assigns_to_self(go_code: &str) -> bool {
    const DEREFERENCED_SELF: &str = "(*self)";
    let go_code = without_literals(go_code);
    let bytes = go_code.as_bytes();
    let mut search_from = 0;
    while let Some(found) = go_code[search_from..].find(DEREFERENCED_SELF) {
        let start = search_from + found;
        search_from = start + DEREFERENCED_SELF.len();

        // An assignment has to start with `(*self)`.
        let before = go_code[..start].trim_end_matches([' ', '\t']);
        if !(before.is_empty() || before.ends_with(['\n', ';', '{', '}'])) {
            continue;
        }

        // Skip `.field` and `[index]`.
        let mut position = search_from;
        let mut depth = 0usize;
        while position < bytes.len() {
            match bytes[position] {
                b'[' => depth += 1,
                b']' => depth = depth.saturating_sub(1),
                b'.' | b'_' => {}
                byte if byte.is_ascii_alphanumeric() => {}
                _ if depth > 0 => {}
                _ => break,
            }

            position += 1;
        }

        let rest = go_code[position..].trim_start_matches([' ', '\t']);
        let operator_end = rest.find('=').filter(|index| {
            rest[..*index]
                .chars()
                .all(|character| "+-*/%&|^<>".contains(character))
                && *index <= 2
        });

        if let Some(index) = operator_end
            && !rest[index + 1..].starts_with('=')
            && !matches!(&rest[..index], "<" | ">" | "!")
        {
            return true;
        }
    }

    false
}

/// Replaces `$`, to which inline Go assigns its value, with the variable that receives it.
pub(crate) fn replace_result_marker(text: &str, variable: &str) -> String {
    segments(text)
        .map(|segment| match segment.kind {
            SegmentKind::Code => Cow::Owned(segment.text.replace('$', variable)),
            SegmentKind::Literal | SegmentKind::Comment => Cow::Borrowed(segment.text),
        })
        .collect()
}

pub(crate) fn has_result_marker(text: &str) -> bool {
    replace_result_marker(text, "") != text
}

/// Whether inline Go uses `package.`.
pub(crate) fn mentions_package(text: &str, package: &str) -> bool {
    let needle = format!("{package}.");
    let code = without_literals(text);
    code.match_indices(&needle).any(|(start, _)| {
        let before = code[..start].chars().next_back();
        before.is_none_or(|before| !is_identifier(before) && before != '.')
    })
}

/// Replaces literals with `""` and comments with a space.
fn without_literals(go_code: &str) -> String {
    segments(go_code)
        .map(|segment| match segment.kind {
            SegmentKind::Code => segment.text,
            SegmentKind::Literal => "\"\"",
            SegmentKind::Comment => " ",
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SegmentKind {
    Code,
    /// A string or rune, including its quotes.
    Literal,
    Comment,
}

struct Segment<'text> {
    kind: SegmentKind,
    text: &'text str,
}

/// Splits Go code into code, literals and comments. The parts add up to the whole text.
fn segments(go_code: &str) -> impl Iterator<Item = Segment<'_>> {
    let mut rest = go_code;
    std::iter::from_fn(move || {
        let first = rest.chars().next()?;
        let (kind, length) = if rest.starts_with("//") {
            (SegmentKind::Comment, rest.find('\n'))
        } else if let Some(comment) = rest.strip_prefix("/*") {
            let end = comment.find("*/").map(|found| 2 + found + 2);
            (SegmentKind::Comment, end)
        } else if matches!(first, '"' | '\'' | '`') {
            (SegmentKind::Literal, literal_end(rest, first))
        } else {
            let starts_other = |(index, character): &(usize, char)| {
                matches!(character, '"' | '\'' | '`')
                    || rest[*index..].starts_with("//")
                    || rest[*index..].starts_with("/*")
            };

            let end = rest.char_indices().find(starts_other);
            (SegmentKind::Code, end.map(|(index, _)| index))
        };

        let (text, after) = rest.split_at(length.unwrap_or(rest.len()));
        rest = after;
        Some(Segment { kind, text })
    })
}

/// The end of the literal at the start of `text`. Only raw strings span several lines, and only they have no escapes.
fn literal_end(text: &str, quote: char) -> Option<usize> {
    let mut characters = text.char_indices().skip(1);
    while let Some((index, character)) = characters.next() {
        match character {
            '\\' if quote != '`' => {
                characters.next();
            }
            '\n' if quote != '`' => return Some(index),
            _ if character == quote => return Some(index + 1),
            _ => {}
        }
    }

    None
}

fn is_identifier(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_names_are_found_where_they_stand_for_a_variable() {
        assert!(mentions_variable("fmt.Println(map)", "map"));
        assert!(mentions_variable("$ = len + 1", "len"));
        assert!(!mentions_variable("$ = len(items)", "len"));
        assert!(!mentions_variable("items := map[string]int{}", "map"));

        assert!(!mentions_variable(
            "fmt.Println(\"a \\\" map\") // map",
            "map"
        ));

        assert!(!mentions_variable("value.map = mapped", "map"));
        assert!(!mentions_variable("switch value.(type) {}", "type"));
    }

    #[test]
    fn go_assignments_to_the_receiver_are_found() {
        assert!(assigns_to_self("(*self).elems = append((*self).elems, x)"));
        assert!(assigns_to_self("if ok {\n\t(*self).count += 1\n}"));
        assert!(assigns_to_self("    (*self).elems[index] = value"));
        assert!(assigns_to_self("(*self).items[i[0]].name = n"));
        assert!(!assigns_to_self("(*self).inner.Lock()"));
        assert!(!assigns_to_self("$ = (*self).elems[index]"));
        assert!(!assigns_to_self("if (*self).count == 1 { }"));
        assert!(!assigns_to_self("(*(*self).state).value = changed"));
        assert!(!assigns_to_self("ok := (*self).count <= 2"));
    }

    #[test]
    fn finds_package_uses_in_inline_go() {
        assert!(mentions_package("res = strconv.Itoa(x)", "strconv"));
        assert!(!mentions_package("res = mystrconv.Itoa(x)", "strconv"));
        assert!(!mentions_package("value.fmt.x", "fmt"));
        assert!(!mentions_package("fmt := 1", "fmt"));
    }

    #[test]
    fn literals_and_comments_are_no_code() {
        for text in [
            "// Fn_main and fmt.Println\n",
            "/* Fn_main\nfmt.Println */",
            "\"Fn_main fmt.Println\"",
            "`Fn_main\nfmt.Println`",
        ] {
            assert_eq!(find_generated_name(text), None, "{text}");
            assert!(!mentions_package(text, "fmt"), "{text}");
        }

        assert_eq!(find_generated_name("/* ü */ Fn_main()").unwrap(), "Fn_main");
        assert!(mentions_package("x := 'ü' // it's\nfmt.Println()", "fmt"));
        assert!(!mentions_variable("/* map */", "map"));
        assert!(!assigns_to_self("_ = 1 /*\n(*self).count = 1 */"));
        assert!(assigns_to_self("/* now */ (*self).count = 1"));
    }

    #[test]
    fn a_quote_in_a_comment_starts_no_literal() {
        for text in ["// don't\n$ = 1", "/* don't */ $ = 1", "x := '\\''; $ = 1"] {
            let replaced = replace_result_marker(text, "result");
            assert_eq!(replaced, text.replace('$', "result"));
        }

        assert_eq!(
            replace_result_marker("// $\n$ = 1", "result"),
            "// $\nresult = 1"
        );
    }

    #[test]
    fn inline_go_results_go_to_the_receiving_variable() {
        assert_eq!(
            replace_result_marker("$ = strings.Split(self, sep)", "tmp__1"),
            "tmp__1 = strings.Split(self, sep)"
        );

        assert_eq!(
            replace_result_marker(r#"$ = "costs $5" + `$`"#, "result"),
            r#"result = "costs $5" + `$`"#
        );
    }
}
