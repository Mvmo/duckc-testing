//! Turns source text into tokens on demand. Cloning a lexer is cheap, which is how the parser looks ahead and backtracks.
//!
//! The bodies of `go { ... }` and `tsx { ... }` and markup are not tokenized here. [`find_block_end`] skips the former.
//! The parser scans markup itself, because only it knows where markup can start.

use std::fmt;

use crate::source::{FileId, Span};

/// Has no text. The parser reads it from the source through the span, which keeps tokens `Copy` and the lexer free of allocations.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// Defines [`TokenKind`]. Keywords and punctuation are described by their text in backticks.
macro_rules! token_kinds {
    (
        others { $($(#[$doc:meta])* $other:ident $({ $field:ident: $field_type:ty })? = $description:literal,)* }
        keywords { $($keyword:ident = $keyword_text:literal,)* }
        punctuation { $($punctuation:ident = $punctuation_text:literal,)* }
    ) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum TokenKind {
            $($(#[$doc])* $other $({ $field: $field_type })?,)*
            $($keyword,)*
            $($punctuation,)*
        }

        impl TokenKind {
            pub fn keyword(text: &str) -> Option<TokenKind> {
                match text {
                    $($keyword_text => Some(TokenKind::$keyword),)*
                    _ => None,
                }
            }

            /// The token as shown in diagnostics: "expected `;`, found `}`".
            pub fn describe(self) -> &'static str {
                match self {
                    $(TokenKind::$other { .. } => $description,)*
                    $(TokenKind::$keyword => concat!("`", $keyword_text, "`"),)*
                    $(TokenKind::$punctuation => concat!("`", $punctuation_text, "`"),)*
                }
            }
        }
    };
}

token_kinds! {
    others {
        Identifier = "an identifier",
        Int = "an integer",
        Char { terminated: bool } = "a character literal",
        String { terminated: bool } = "a string",
        /// `f"..."` including its interpolations, which the parser splits.
        FormatString { terminated: bool } = "a format string",
        DocComment = "a doc comment",
        Unknown = "an unknown character",
        EndOfFile = "the end of the file",
    }
    keywords {
        As = "as",
        And = "and",
        Async = "async",
        Break = "break",
        Component = "component",
        Const = "const",
        Continue = "continue",
        Defer = "defer",
        Else = "else",
        Extend = "extend",
        Extern = "extern",
        False = "false",
        Fn = "fn",
        For = "for",
        Go = "go",
        If = "if",
        Impl = "impl",
        In = "in",
        KeyOf = "keyof",
        Let = "let",
        Match = "match",
        Module = "module",
        Private = "private",
        Or = "or",
        Return = "return",
        Schema = "schema",
        Static = "static",
        Struct = "struct",
        Test = "test",
        True = "true",
        Type = "type",
        TypeOf = "typeof",
        Use = "use",
        While = "while",
    }
    punctuation {
        OpenBrace = "{",
        CloseBrace = "}",
        OpenParen = "(",
        CloseParen = ")",
        OpenBracket = "[",
        CloseBracket = "]",
        Less = "<",
        Greater = ">",
        Comma = ",",
        Semicolon = ";",
        Colon = ":",
        ColonColon = "::",
        Dot = ".",
        ThinArrow = "->",
        FatArrow = "=>",
        Ampersand = "&",
        Pipe = "|",
        Caret = "^",
        Tilde = "~",
        Bang = "!",
        Question = "?",
        Equals = "=",
        EqualsEquals = "==",
        BangEquals = "!=",
        LessEquals = "<=",
        GreaterEquals = ">=",
        Plus = "+",
        Minus = "-",
        Star = "*",
        Slash = "/",
        Percent = "%",
        PlusEquals = "+=",
        MinusEquals = "-=",
        StarEquals = "*=",
        SlashEquals = "/=",
        PercentEquals = "%=",
        ShiftLeftEquals = "<<=",
        ShiftRightEquals = ">>=",
    }
}

impl fmt::Display for TokenKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.describe())
    }
}

#[derive(Clone, Debug)]
pub struct Lexer<'src> {
    pub source: &'src str,
    pub file: FileId,
    pub position: usize,
    pub end: usize,
}

impl<'src> Lexer<'src> {
    pub fn new(source: &'src str, file: FileId) -> Self {
        Self::with_range(source, file, 0, source.len())
    }

    /// A lexer for `source[start..end]`. Spans stay relative to the whole file.
    pub fn with_range(source: &'src str, file: FileId, start: usize, end: usize) -> Self {
        Self {
            source,
            file,
            position: start,
            end,
        }
    }

    pub fn set_position(&mut self, position: usize) {
        self.position = position.min(self.end);
    }

    pub fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.file, offset(start), offset(end))
    }

    pub fn next_token(&mut self) -> Token {
        self.skip_whitespace_and_comments();
        let start = self.position;
        let kind = self.lex_token_kind();
        Token {
            kind,
            span: self.span(start, self.position),
        }
    }

    /// The offset after the matching `}` before `limit`. Lexes the tokens in between, so strings can contain braces.
    pub fn find_closing_brace(&self, open_brace: usize, limit: usize) -> Option<usize> {
        let mut probe = Self::with_range(self.source, self.file, open_brace, limit);
        probe.skip_interpolation().then_some(probe.position)
    }

    fn find_line_end(&self) -> usize {
        self.source[self.position..self.end]
            .find('\n')
            .map_or(self.end, |found| self.position + found)
    }

    fn peek_char(&self) -> Option<char> {
        self.source[self.position..self.end].chars().next()
    }

    fn peek_byte_at(&self, distance: usize) -> Option<u8> {
        let index = self.position + distance;
        (index < self.end).then(|| self.source.as_bytes()[index])
    }

    fn skip_whitespace_and_comments(&mut self) {
        loop {
            match self.peek_char() {
                Some(character) if character.is_whitespace() => {
                    self.position += character.len_utf8();
                }
                Some('/') if self.peek_byte_at(1) == Some(b'/') && !self.at_doc_comment() => {
                    self.position = self.find_line_end();
                }
                _ => return,
            }
        }
    }

    /// `////` is a separator line, not a doc comment.
    fn at_doc_comment(&self) -> bool {
        self.source[self.position..self.end].starts_with("///")
            && self.peek_byte_at(3) != Some(b'/')
    }

    fn lex_token_kind(&mut self) -> TokenKind {
        let Some(character) = self.peek_char() else {
            return TokenKind::EndOfFile;
        };

        if character == '/' && self.at_doc_comment() {
            self.position = self.find_line_end();
            return TokenKind::DocComment;
        }

        if character == 'f' && self.peek_byte_at(1) == Some(b'"') {
            self.position += 2;
            return TokenKind::FormatString {
                terminated: self.skip_format_string_rest(),
            };
        }

        if character.is_ascii_alphabetic() || character == '_' {
            let start = self.position;
            self.skip_bytes_while(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
            let word = &self.source[start..self.position];
            return TokenKind::keyword(word).unwrap_or(TokenKind::Identifier);
        }

        // Includes letters (`0xff`, `1_000`), so that `12ab` is one invalid number.
        if character.is_ascii_digit() {
            self.skip_bytes_while(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
            return TokenKind::Int;
        }

        match character {
            '"' => {
                self.position += 1;

                TokenKind::String {
                    terminated: self.skip_quoted_rest(b'"', true),
                }
            }
            '\'' => {
                self.position += 1;

                TokenKind::Char {
                    terminated: self.skip_quoted_rest(b'\'', false),
                }
            }
            _ => self.lex_punctuation(character),
        }
    }

    fn skip_bytes_while(&mut self, belongs: impl Fn(u8) -> bool) {
        while self.peek_byte_at(0).is_some_and(&belongs) {
            self.position += 1;
        }
    }

    /// Skips the rest of a literal after its opening quote. Returns whether it was closed.
    /// Character literals end at a line break, so a stray `'` does not swallow the rest of the file.
    fn skip_quoted_rest(&mut self, quote: u8, allow_newlines: bool) -> bool {
        while let Some(byte) = self.peek_byte_at(0) {
            match byte {
                b'\\' => self.skip_escape(),
                b'\n' if !allow_newlines => return false,
                _ if byte == quote => {
                    self.position += 1;
                    return true;
                }
                _ => self.position += 1,
            }
        }

        false
    }

    fn skip_escape(&mut self) {
        self.position += escape_len(&self.source[self.position..self.end]);
    }

    /// Skips the rest of a format string after its opening quote. Returns whether it was closed.
    fn skip_format_string_rest(&mut self) -> bool {
        let line_end = self.find_line_end();
        while let Some(byte) = self.peek_byte_at(0) {
            match byte {
                b'\\' => self.skip_escape(),
                b'"' => {
                    self.position += 1;
                    return true;
                }
                b'{' if !self.skip_interpolation() => break,
                b'{' => {}
                _ => self.position += 1,
            }
        }

        // Usually a `}` or `"` is missing on this line. Stopping here avoids an error on every following line.
        self.position = line_end;
        false
    }

    /// Skips `{ ... }` token by token, so nested strings can contain braces and quotes.
    fn skip_interpolation(&mut self) -> bool {
        self.position += 1;
        let mut depth = 1usize;
        loop {
            let token = self.next_token();
            match token.kind {
                TokenKind::OpenBrace => depth += 1,
                TokenKind::CloseBrace => {
                    depth -= 1;
                    if depth == 0 {
                        return true;
                    }
                }
                TokenKind::EndOfFile => return false,
                _ => {}
            }
        }
    }

    fn lex_punctuation(&mut self, character: char) -> TokenKind {
        let next = self.peek_byte_at(1);
        let after_next = self.peek_byte_at(2);
        let (kind, length) = match (character, next, after_next) {
            ('<', Some(b'<'), Some(b'=')) => (TokenKind::ShiftLeftEquals, 3),
            ('>', Some(b'>'), Some(b'=')) => (TokenKind::ShiftRightEquals, 3),
            (':', Some(b':'), _) => (TokenKind::ColonColon, 2),
            ('-', Some(b'>'), _) => (TokenKind::ThinArrow, 2),
            ('=', Some(b'>'), _) => (TokenKind::FatArrow, 2),
            ('=', Some(b'='), _) => (TokenKind::EqualsEquals, 2),
            ('!', Some(b'='), _) => (TokenKind::BangEquals, 2),
            ('<', Some(b'='), _) => (TokenKind::LessEquals, 2),
            ('>', Some(b'='), _) => (TokenKind::GreaterEquals, 2),
            ('+', Some(b'='), _) => (TokenKind::PlusEquals, 2),
            ('-', Some(b'='), _) => (TokenKind::MinusEquals, 2),
            ('*', Some(b'='), _) => (TokenKind::StarEquals, 2),
            ('/', Some(b'='), _) => (TokenKind::SlashEquals, 2),
            ('%', Some(b'='), _) => (TokenKind::PercentEquals, 2),
            ('{', ..) => (TokenKind::OpenBrace, 1),
            ('}', ..) => (TokenKind::CloseBrace, 1),
            ('(', ..) => (TokenKind::OpenParen, 1),
            (')', ..) => (TokenKind::CloseParen, 1),
            ('[', ..) => (TokenKind::OpenBracket, 1),
            (']', ..) => (TokenKind::CloseBracket, 1),
            ('<', ..) => (TokenKind::Less, 1),
            ('>', ..) => (TokenKind::Greater, 1),
            (',', ..) => (TokenKind::Comma, 1),
            (';', ..) => (TokenKind::Semicolon, 1),
            (':', ..) => (TokenKind::Colon, 1),
            ('.', ..) => (TokenKind::Dot, 1),
            ('&', ..) => (TokenKind::Ampersand, 1),
            ('|', ..) => (TokenKind::Pipe, 1),
            ('^', ..) => (TokenKind::Caret, 1),
            ('~', ..) => (TokenKind::Tilde, 1),
            ('!', ..) => (TokenKind::Bang, 1),
            ('?', ..) => (TokenKind::Question, 1),
            ('=', ..) => (TokenKind::Equals, 1),
            ('+', ..) => (TokenKind::Plus, 1),
            ('-', ..) => (TokenKind::Minus, 1),
            ('*', ..) => (TokenKind::Star, 1),
            ('/', ..) => (TokenKind::Slash, 1),
            ('%', ..) => (TokenKind::Percent, 1),
            _ => (TokenKind::Unknown, character.len_utf8()),
        };

        self.position += length;
        kind
    }
}

/// The source map rejects files over `u32::MAX` bytes.
fn offset(position: usize) -> u32 {
    u32::try_from(position)
        .unwrap_or_else(|_| bug!("offset {position} exceeds the source size limit"))
}

/// The length of the escape sequence at the start of `rest`, such as `\n` or `\u{1f986}`.
/// The braces do not start an interpolation.
pub fn escape_len(rest: &str) -> usize {
    let Some(number) = rest.strip_prefix("\\u{") else {
        return rest.chars().take(2).map(char::len_utf8).sum();
    };

    let digits = number.bytes().take_while(u8::is_ascii_hexdigit).count();
    let has_end = number[digits..].starts_with('}');
    "\\u{".len() + digits + usize::from(has_end)
}

// The end of `go { ... }` and `tsx { ... }`, whose content is not Duck

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RawBlockKind {
    Go,
    /// TypeScript with JSX.
    Tsx,
}

/// What surrounds the current position in a `tsx` block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TsxContext<'src> {
    /// In `{ ... }` or `${ ... }`.
    Code,
    /// In a text with backticks.
    Template,
    /// In `<name ... >`, after the name.
    Tag(&'src str),
    /// Between `<name>` and `</name>`. A fragment has an empty name.
    Children(&'src str),
}

/// Words that an expression can follow, unlike the name of a value.
const WORDS_BEFORE_EXPRESSION: [&str; 16] = [
    "return",
    "typeof",
    "instanceof",
    "in",
    "of",
    "new",
    "delete",
    "void",
    "throw",
    "case",
    "do",
    "else",
    "yield",
    "await",
    "default",
    "extends",
];

/// The offset after the `}` that matches the `{` at `open_brace`, if it comes before `limit`.
pub fn find_block_end(
    source: &str,
    open_brace: usize,
    limit: usize,
    kind: RawBlockKind,
) -> Option<usize> {
    let source = &source[..limit];
    match kind {
        RawBlockKind::Go => find_go_end(source, open_brace),
        // Code that the scanner misreads mostly has balanced braces.
        RawBlockKind::Tsx => {
            find_tsx_end(source, open_brace).or_else(|| find_balanced_end(source, open_brace))
        }
    }
}

/// Braces in strings, runes and comments do not count.
fn find_go_end(source: &str, open_brace: usize) -> Option<usize> {
    let mut depth = 0_usize;
    let mut position = open_brace;
    loop {
        if let Some(after) = skip_comment(source, position) {
            position = after;
            continue;
        }

        match *source.as_bytes().get(position)? {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(position + 1);
                }
            }
            b'"' | b'\'' => {
                position = skip_quoted(source, position);
                continue;
            }
            b'`' => position += 1 + source[position + 1..].find('`')?,
            _ => {}
        }

        position += 1;
    }
}

/// Braces in strings, comments, regular expressions and the text between tags do not count.
/// Returns `None` if a tag is not closed.
fn find_tsx_end(source: &str, open_brace: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut contexts = vec![TsxContext::Code];
    // Whether a value ends before the current position, so that `/` divides and `<` compares.
    let mut is_after_value = false;
    let mut position = open_brace + 1;
    while let Some(&context) = contexts.last() {
        let byte = *bytes.get(position)?;
        if !source.is_char_boundary(position) {
            position += 1;
            continue;
        }

        if byte == b'{' && context != TsxContext::Template {
            contexts.push(TsxContext::Code);
            is_after_value = false;
            position += 1;
            continue;
        }

        let rest = &source[position..];
        match context {
            TsxContext::Template => match byte {
                b'\\' => position += 2,
                b'`' => {
                    contexts.pop();
                    is_after_value = true;
                    position += 1;
                }
                b'$' if rest.starts_with("${") => {
                    contexts.push(TsxContext::Code);
                    is_after_value = false;
                    position += 2;
                }
                _ => position += 1,
            },
            TsxContext::Children(name) => match byte {
                b'<' if rest.starts_with("</") => {
                    let closing_name = tag_name(&rest[2..]);
                    if closing_name != name {
                        return None;
                    }

                    contexts.pop();
                    is_after_value = true;
                    position += rest.find('>')? + 1;
                }
                b'<' => {
                    let (opened, len) = tsx_tag_start(rest)?;
                    contexts.push(opened);
                    position += len;
                }
                _ => position += 1,
            },
            TsxContext::Tag(name) => match byte {
                b'"' | b'\'' => {
                    position += 2 + source[position + 1..].find(char::from(byte))?;
                }
                b'/' if rest.starts_with("/>") => {
                    contexts.pop();
                    is_after_value = true;
                    position += 2;
                }
                b'/' => position = skip_comment(source, position)?,
                b'>' => {
                    contexts.pop();
                    contexts.push(TsxContext::Children(name));
                    position += 1;
                }
                _ => position += 1,
            },
            TsxContext::Code => match byte {
                b'}' => {
                    contexts.pop();
                    is_after_value = true;
                    position += 1;
                }
                b'"' | b'\'' => {
                    position = skip_quoted(source, position);
                    is_after_value = true;
                }
                b'`' => {
                    contexts.push(TsxContext::Template);
                    position += 1;
                }
                b'/' => {
                    if let Some(after) = skip_comment(source, position) {
                        position = after;
                    } else if let Some(len) = regex_len(rest).filter(|_| !is_after_value) {
                        position += len;
                        is_after_value = true;
                    } else {
                        position += 1;
                        is_after_value = false;
                    }
                }
                b'<' => match tsx_tag_start(rest).filter(|_| !is_after_value) {
                    Some((opened, len)) => {
                        contexts.push(opened);
                        position += len;
                    }
                    None => {
                        position += 1;
                        is_after_value = false;
                    }
                },
                _ if is_word_byte(byte) => {
                    let word_len = rest.bytes().take_while(|byte| is_word_byte(*byte)).count();
                    let is_property = position > 0 && bytes[position - 1] == b'.';
                    is_after_value =
                        is_property || !WORDS_BEFORE_EXPRESSION.contains(&&rest[..word_len]);
                    position += word_len;
                }
                _ => {
                    if !byte.is_ascii_whitespace() {
                        is_after_value = matches!(byte, b')' | b']');
                    }

                    position += 1;
                }
            },
        }
    }

    Some(position)
}

fn find_balanced_end(source: &str, open_brace: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for (offset, byte) in source[open_brace..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => {}
        }

        if depth == 0 {
            return Some(open_brace + offset + 1);
        }
    }

    None
}

/// The context after `<name` or `<>` at the start of `rest`, and its length.
/// `<T,>` and `<T extends ...>` are type parameters.
fn tsx_tag_start(rest: &str) -> Option<(TsxContext<'_>, usize)> {
    let after_bracket = &rest[1..];
    if after_bracket.starts_with('>') {
        return Some((TsxContext::Children(""), 2));
    }

    let name = tag_name(after_bracket);
    let after_name = after_bracket[name.len()..].trim_start();
    let is_tag = name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
        && !after_name.starts_with(',')
        && !after_name.starts_with("extends ");
    is_tag.then_some((TsxContext::Tag(name), 1 + name.len()))
}

/// `name`, `ui.Button`, `svg:path` or `my-element` at the start of `rest`.
fn tag_name(rest: &str) -> &str {
    let len = rest
        .bytes()
        .take_while(|byte| is_word_byte(*byte) || matches!(byte, b'.' | b':' | b'-'))
        .count();
    &rest[..len]
}

/// The length of the regular expression at the start of `rest`, which ends on the same line.
fn regex_len(rest: &str) -> Option<usize> {
    let mut is_in_class = false;
    let mut is_escaped = false;
    for (offset, byte) in rest.bytes().enumerate().skip(1) {
        match byte {
            b'\n' => return None,
            _ if is_escaped => is_escaped = false,
            b'\\' => is_escaped = true,
            b'[' => is_in_class = true,
            b']' => is_in_class = false,
            b'/' if !is_in_class => return Some(offset + 1),
            _ => {}
        }
    }

    None
}

/// The offset after the comment at `position`, or `None` if there is none.
fn skip_comment(source: &str, position: usize) -> Option<usize> {
    let rest = source.get(position..)?;
    let end = if rest.starts_with("//") {
        rest.find('\n')
    } else {
        let comment = rest.strip_prefix("/*")?;
        comment.find("*/").map(|found| found + 4)
    };

    Some(end.map_or(source.len(), |end| position + end))
}

/// The offset after the string at `open`, which ends at its line at the latest.
fn skip_quoted(source: &str, open: usize) -> usize {
    let bytes = source.as_bytes();
    let mut position = open + 1;
    while let Some(&byte) = bytes.get(position) {
        match byte {
            b'\\' => position += 2,
            b'\n' => return position,
            _ if byte == bytes[open] => return position + 1,
            _ => position += 1,
        }
    }

    source.len()
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || !byte.is_ascii()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collections::TypedIndex;

    fn tokens(source: &str) -> impl Iterator<Item = Token> {
        let mut lexer = Lexer::new(source, FileId::from_index(0));
        std::iter::repeat_with(move || lexer.next_token())
            .take_while(|token| token.kind != TokenKind::EndOfFile)
    }

    fn kinds(source: &str) -> Vec<TokenKind> {
        tokens(source).map(|token| token.kind).collect()
    }

    fn texts(source: &str) -> Vec<&str> {
        let texts = tokens(source).map(|token| &source[token.span.byte_range()]);
        texts.collect()
    }

    #[test]
    fn keywords_identifiers_and_mut_is_an_identifier() {
        assert_eq!(
            kinds("fn mut let_x struct"),
            [
                TokenKind::Fn,
                TokenKind::Identifier,
                TokenKind::Identifier,
                TokenKind::Struct
            ]
        );
    }

    #[test]
    fn compound_punctuation_uses_longest_match() {
        assert_eq!(
            texts("a<<=b>>=c::d->e=>f==g!=h<=i>=j"),
            [
                "a", "<<=", "b", ">>=", "c", "::", "d", "->", "e", "=>", "f", "==", "g", "!=", "h",
                "<=", "i", ">=", "j"
            ]
        );
    }

    #[test]
    fn double_ampersand_and_shifts_are_single_character_tokens() {
        assert_eq!(
            texts("&&S a<<b Opt<Opt<Int>>"),
            [
                "&", "&", "S", "a", "<", "<", "b", "Opt", "<", "Opt", "<", "Int", ">", ">"
            ]
        );
    }

    #[test]
    fn comments_are_skipped_and_doc_comments_kept() {
        assert_eq!(
            texts("// note\n/// docs\n//// line\nfn"),
            ["/// docs", "fn"]
        );
    }

    #[test]
    fn floats_are_lexed_as_int_dot_int() {
        assert_eq!(texts("1.5 t.0.1"), ["1", ".", "5", "t", ".", "0", ".", "1"]);
    }

    #[test]
    fn strings_and_chars_with_escapes() {
        assert_eq!(texts(r#""a\"b" '\'' 'x'"#), [r#""a\"b""#, r"'\''", "'x'"]);
        assert_eq!(kinds("\"open"), [TokenKind::String { terminated: false }]);
    }

    #[test]
    fn format_string_contains_its_interpolations() {
        assert_eq!(
            texts(r#"f"a {b("}")} {f"{c}"}" x"#),
            [r#"f"a {b("}")} {f"{c}"}""#, "x"]
        );

        assert_eq!(
            kinds("f\"{x"),
            [TokenKind::FormatString { terminated: false }]
        );

        assert_eq!(texts("f\"{x\");\n}"), ["f\"{x\");", "}"]);
    }

    #[test]
    fn unknown_characters_are_tokens() {
        assert_eq!(kinds("ä#"), [TokenKind::Unknown, TokenKind::Unknown]);
    }

    /// Checks that the block ends right before `after`.
    #[track_caller]
    fn check(kind: RawBlockKind, content: &str) {
        let source = format!("{{{content}}} after }}");
        let end = find_block_end(&source, 0, source.len(), kind);
        assert_eq!(end.map(|end| &source[end..]), Some(" after }"), "{content}");
    }

    #[test]
    fn go_braces_in_strings_and_comments_do_not_count() {
        check(
            RawBlockKind::Go,
            "s := \"}\"; r := '}'; q := '\\''; t := `}`; // }\n /* } */ if x { y() } ",
        );
    }

    #[test]
    fn tsx_braces_in_strings_and_comments_do_not_count() {
        for content in [
            r#"const open = "{";"#,
            r"const close = '}';",
            r#"const quote = "\"}";"#,
            "// don't {\nreturn 1;",
            "/* } */ return 1;",
            "const text = `} ${{ a: `}` }.a} {`;",
            r"const brace = /[}/]\/}/.test(text);",
            "return total / count + rest / 2;",
        ] {
            check(RawBlockKind::Tsx, content);
        }
    }

    #[test]
    fn tsx_text_between_tags_can_have_quotes() {
        for content in [
            "return <p>Don't {name}</p>;",
            r#"return <p title="}">5" // not a comment {name}</p>;"#,
            "return <><br/>it's {list.map(item => <li key={item}>{'}'} isn't</li>)}</>;",
            "return <p title='ü'>Don’t {`ä${name}\\ö`} größer</p>; // ß",
            "return ready ? <a href={`/${id}`}>don't</a> : <ui.Card /* } */ />;",
        ] {
            check(RawBlockKind::Tsx, content);
        }
    }

    #[test]
    fn tsx_angle_brackets_are_not_always_tags() {
        for content in [
            r#"const [text] = useState<string>("}");"#,
            r#"const first = <T,>(list: T[]) => list[0] ?? "}";"#,
            r#"for (let index = 0; index < count; index++) { log("}"); }"#,
            "type Mapper = <T>(value: T) => { value: T };",
        ] {
            check(RawBlockKind::Tsx, content);
        }
    }

    #[test]
    fn unclosed_blocks_have_no_end() {
        for (kind, source) in [
            (RawBlockKind::Go, "{ s := \"}"),
            (RawBlockKind::Go, "{ `}"),
            (RawBlockKind::Go, "{ \"\\"),
            (RawBlockKind::Tsx, "{ return <p>{name}</p>; "),
            (RawBlockKind::Tsx, "{ \"\\"),
            (RawBlockKind::Tsx, "{ `\\"),
        ] {
            assert_eq!(
                find_block_end(source, 0, source.len(), kind),
                None,
                "{source}"
            );
        }
    }
}
