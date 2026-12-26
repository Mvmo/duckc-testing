//! Everything the parser reports.

use std::fmt;

use super::{MAX_DEPTH, Parser};
use crate::diagnostics::{Diagnostic, DiagnosticCode, Edit, Fix, Label, Severity, codes};
use crate::frontend::ast::Ident;
use crate::frontend::lexer::{Token, TokenKind};
use crate::source::Span;

/// What the parser expected, for its messages.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Expected {
    Token(TokenKind),
    Expression,
    Type,
    TagName,
    FieldName,
    Item,
    Method,
    Text,
    /// A contextual keyword such as `tsx`.
    Word(&'static str),
    CommaOrCloseBrace,
}

impl fmt::Display for Expected {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Expected::Token(kind) => kind.describe(),
            Expected::Expression => "an expression",
            Expected::Type => "a type",
            Expected::TagName => "a tag name",
            Expected::FieldName => "a field name",
            Expected::Item => "an item (`fn`, `struct`, `type`, `use`, ...)",
            Expected::Method => "a method (`fn`)",
            Expected::Text => "a string",
            Expected::Word(word) => return write!(formatter, "`{word}`"),
            Expected::CommaOrCloseBrace => "`,` or `}`",
        };

        formatter.write_str(text)
    }
}

/// A mistake that needs no more than a message at its place.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum SyntaxError {
    TooDeep,
    Unterminated(&'static str),
    UnterminatedTag,
    InvalidNumber,
    InvalidInteger,
    IntegerTooLarge,
    InvalidUnicodeEscape,
    NoSuchCharacter(String),
    UnknownEscape(char),
    EmptyInterpolation,
    /// `{ match, ... }`
    KeywordWithoutValue(String),
    CallAfterPipe,
    FloatPattern,
    NumberAfterMinus,
    PrivateWithoutName,
    ParameterAfterDefault,
    DefaultNotLiteral,
    MissingSemicolon(TokenKind),
    NameAfterRoot,
    AttributeName,
    EndOfClosingTag,
}

impl SyntaxError {
    fn describe(&self) -> (DiagnosticCode, String) {
        use SyntaxError::*;

        let (code, message) = match self {
            Unterminated(what) => {
                return (codes::UNTERMINATED, format!("this {what} is never closed"));
            }
            UnterminatedTag => (codes::UNTERMINATED, "this tag is never closed with `>`"),
            TooDeep => {
                let message = format!("this code is nested more than {MAX_DEPTH} levels deep");
                return (codes::NESTED_TOO_DEEPLY, message);
            }

            InvalidNumber => (
                codes::INVALID_LITERAL,
                "this is not a number; write digits, with `_` only between them",
            ),
            InvalidInteger => (
                codes::INVALID_LITERAL,
                "this is not a number; write digits, `0x...`, `0b...` or `0o...`, with `_` only between digits",
            ),
            IntegerTooLarge => (
                codes::INVALID_LITERAL,
                "this integer does not fit into 64 bits",
            ),
            InvalidUnicodeEscape => (
                codes::INVALID_LITERAL,
                "`\\u` needs the number of a character in braces, e.g. `\\u{1f986}`",
            ),
            NoSuchCharacter(digits) => {
                let message = format!("no character has the hexadecimal number `{digits}`");
                return (codes::INVALID_LITERAL, message);
            }
            UnknownEscape(escaped) => {
                let message = format!("unknown escape sequence `\\{escaped}`");
                return (codes::INVALID_LITERAL, message);
            }
            FloatPattern => (
                codes::INVALID_LITERAL,
                "a pattern cannot be a `Float`; compare in a guard: `value if value < 0.5 => ...`",
            ),
            DefaultNotLiteral => (
                codes::INVALID_LITERAL,
                "a default value must be a literal: a number, text, character, `true`, `false` or a tag without payload",
            ),

            EmptyInterpolation => (
                codes::UNEXPECTED_TOKEN,
                "expected an expression inside `{}`",
            ),
            KeywordWithoutValue(keyword) => {
                let message = format!(
                    "`{keyword}` needs a value: no variable can have this name, because it is a keyword"
                );
                return (codes::UNEXPECTED_TOKEN, message);
            }
            CallAfterPipe => (
                codes::UNEXPECTED_TOKEN,
                "expected a function call after `->`",
            ),
            NumberAfterMinus => (codes::UNEXPECTED_TOKEN, "expected a number after `-`"),
            PrivateWithoutName => (
                codes::UNEXPECTED_TOKEN,
                "only definitions with a name can be `private`; remove it here",
            ),
            ParameterAfterDefault => (
                codes::UNEXPECTED_TOKEN,
                "a parameter without a default value cannot follow one with a default value",
            ),
            MissingSemicolon(found) => {
                let found = found.describe();
                let message = format!("expected `;` after this expression, found {found}");
                return (codes::UNEXPECTED_TOKEN, message);
            }
            NameAfterRoot => (codes::UNEXPECTED_TOKEN, "expected a name after `::`"),
            AttributeName => (codes::UNEXPECTED_TOKEN, "expected an attribute name"),
            EndOfClosingTag => (
                codes::UNEXPECTED_TOKEN,
                "expected `>` after the closing tag",
            ),
        };

        (code, message.to_string())
    }
}

impl Parser<'_> {
    /// Reports an error that speculative parsing counts.
    pub(super) fn report(&mut self, diagnostic: Diagnostic) {
        if diagnostic.severity == Severity::Error {
            self.error_count += 1;
        }

        self.report_recovered(diagnostic);
    }

    /// Reports a problem that does not affect the parse, such as a tag with empty parentheses.
    /// Speculative parsing does not count it as an error.
    fn report_recovered(&mut self, diagnostic: Diagnostic) {
        let offset = diagnostic.primary.span.start;
        if self.last_error_offset == Some(offset) || self.is_too_deep {
            return;
        }

        self.last_error_offset = Some(offset);
        self.diagnostics.push(diagnostic);
    }

    pub(super) fn report_expected(&mut self, expected: Expected) {
        if std::mem::replace(&mut self.is_recovering, true) {
            self.error_count += 1;
            return;
        }

        let found = self.current;
        let message = format!("expected {expected}, found {}", found.kind.describe());

        let label = if found.kind == TokenKind::EndOfFile {
            Label::new(found.span, format!("expected {expected}"))
        } else {
            Label::new(found.span, "unexpected here")
        };

        self.report(Diagnostic::error(codes::UNEXPECTED_TOKEN, message, label));
    }

    pub(super) fn report_error(&mut self, error: SyntaxError, span: Span) {
        let (code, message) = error.describe();
        let label = Label::new(span, message.clone());
        self.report(Diagnostic::error(code, message, label));
    }

    /// Doc comments that no definition has taken.
    pub(super) fn warn_stray_docs(&mut self, docs: &[Token]) {
        let Some(first) = docs.first() else {
            return;
        };

        let first_slashes = docs.iter().map(|doc| {
            let start = doc.span.start as usize;
            Edit::remove(self.span(start, start + 1))
        });

        let fix = Fix {
            title: "Write it as a comment".to_string(),
            edits: first_slashes.collect(),
        };

        self.report(
            Diagnostic::warning(
                codes::STRAY_DOC_COMMENT,
                "this doc comment documents nothing",
                Label::new(first.span, "no definition or field follows"),
            )
            .with_fix(fix),
        );
    }

    /// `'abc'`, whose `content` has `length` characters.
    pub(super) fn report_long_character(&mut self, span: Span, content: &str, length: usize) {
        let text = format!("\"{}\"", content.replace('"', "\\\""));
        self.report(
            Diagnostic::error(
                codes::INVALID_LITERAL,
                "a character literal must contain exactly one character",
                Label::new(span, format!("this has {length}")),
            )
            .with_help("a text is written in `\"`")
            .with_fix(Fix::new("Write it as a text", Edit::replace(span, text))),
        );
    }

    /// `for item in List { items } { ... }`: the first `{` would open the block.
    pub(super) fn report_bare_struct_literal(&mut self, literal: Span) {
        let mut fix = Fix::new("Put it into parentheses", Edit::insert_before(literal, "("));
        let end = Span::empty_at(literal.file, literal.end);
        fix.edits.push(Edit::insert_before(end, ")"));

        self.report_recovered(
            Diagnostic::error(
                codes::UNEXPECTED_TOKEN,
                "a struct literal in front of a block needs parentheses",
                Label::new(literal, "write `(...)` around it"),
            )
            .with_fix(fix),
        );
    }

    /// `.done()` with nothing in `parens`. After a block it was meant as a method call.
    pub(super) fn report_empty_payload(
        &mut self,
        name: &Ident,
        parens: Span,
        is_after_block: bool,
    ) {
        let label = Label::new(parens, "no value in here");

        let message = format!(
            "the tag `.{}` has parentheses without a value",
            self.symbols.text(name.name)
        );

        let mut diagnostic = Diagnostic::error(codes::UNEXPECTED_TOKEN, message, label);
        diagnostic = if is_after_block {
            diagnostic.with_help(format!(
                "to call a method on the block before it, put that into parentheses: `({{ ... }}).{}()`",
                self.symbols.text(name.name)
            ))
        } else {
            let title = "Remove the parentheses";
            diagnostic.with_fix(Fix::new(title, Edit::remove(parens)))
        };

        self.report_recovered(diagnostic);
    }

    /// `</b>` after `<a>`. `opening` is empty for a fragment.
    pub(super) fn report_wrong_closing_tag(&mut self, opening: &Ident, closing: &Ident, tag: Span) {
        let expected = match self.symbols.text(opening.name) {
            "" => "</>".to_owned(),
            name => format!("</{name}>"),
        };

        let found = self.symbols.text(closing.name);
        self.report(
            Diagnostic::error(
                codes::MISMATCHED_CLOSING_TAG,
                format!("expected `{expected}`, found `</{found}>`"),
                Label::new(tag, format!("expected `{expected}`")),
            )
            .with_secondary(opening.span, "opened here"),
        );
    }

    /// `class=f"..."` instead of `class={f"..."}`.
    pub(super) fn report_format_string_attribute(&mut self, span: Span) {
        let written = &self.lexer.source[span.byte_range()];
        self.report(
            Diagnostic::error(
                codes::UNEXPECTED_TOKEN,
                "an attribute with a format string needs braces",
                Label::new(span, "read as a plain text"),
            )
            .with_correction(span, &format!("{{{written}}}")),
        );
    }
}
