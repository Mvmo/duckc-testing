//! Expressions, from the operators with the lowest precedence down to the simplest values.

use super::errors::{Expected, SyntaxError};
use super::{BraceAfterName, Parser};
use crate::diagnostics::Severity;
use crate::frontend::ast::*;
use crate::frontend::lexer::{Lexer, RawBlockKind, Token, TokenKind, escape_len};
use crate::source::{Span, Symbol};

#[derive(Clone, Copy, Debug)]
enum Infix {
    Binary(BinaryOperatorKind),
    Cast,
    Pipe,
}

impl Parser<'_> {
    pub(super) fn parse_expr(&mut self) -> Expr {
        let target = self.parse_binary(None);
        let binary = match self.current.kind {
            TokenKind::Equals => None,
            TokenKind::PlusEquals => Some(BinaryOperatorKind::Add),
            TokenKind::MinusEquals => Some(BinaryOperatorKind::Subtract),
            TokenKind::StarEquals => Some(BinaryOperatorKind::Multiply),
            TokenKind::SlashEquals => Some(BinaryOperatorKind::Divide),
            TokenKind::PercentEquals => Some(BinaryOperatorKind::Remainder),
            TokenKind::ShiftLeftEquals => Some(BinaryOperatorKind::ShiftLeft),
            TokenKind::ShiftRightEquals => Some(BinaryOperatorKind::ShiftRight),
            _ => return target,
        };

        let operator = AssignOperator {
            binary,
            span: self.advance().span,
        };

        self.enter(operator.span);
        let value = self.parse_expr();
        self.depth -= 1;

        Expr {
            span: target.span.cover(value.span),
            kind: ExprKind::Assign {
                operator,
                target: Box::new(target),
                value: Box::new(value),
            },
        }
    }

    /// Like `parse_expr`, but `name {` ends the expression instead of starting a struct literal, so that `{` can open the body.
    pub(super) fn parse_condition(&mut self, brace: BraceAfterName) -> Expr {
        let outer = std::mem::replace(&mut self.brace_after_name, brace);
        let mut condition = self.parse_expr();
        self.brace_after_name = outer;

        // The formatter restores the parentheses where they are needed.
        while let ExprKind::Parenthesized(inner) = condition.kind {
            condition = *inner;
        }

        condition
    }

    /// Allows struct literals again, inside brackets of a condition.
    pub(super) fn nested<T>(&mut self, parse: impl FnOnce(&mut Self) -> T) -> T {
        let outer = std::mem::replace(&mut self.brace_after_name, BraceAfterName::StructLiteral);
        let result = parse(self);
        self.brace_after_name = outer;
        result
    }

    /// Parses the operators that bind more tightly than `outer`, the one to the left. That makes operators left-associative.
    fn parse_binary(&mut self, outer: Option<Precedence>) -> Expr {
        let left = self.parse_prefix();
        self.parse_binary_rest(left, outer)
    }

    /// Continues after `atom` with calls, fields and operators.
    pub(super) fn parse_rest_of_expr(&mut self, atom: Expr) -> Expr {
        let left = self.parse_postfix(atom);
        self.parse_binary_rest(left, None)
    }

    fn parse_binary_rest(&mut self, mut left: Expr, outer: Option<Precedence>) -> Expr {
        let outer_depth = self.depth;
        while let Some((infix, token_count)) = self.current_infix() {
            let precedence = match infix {
                Infix::Binary(kind) => kind.precedence(),
                Infix::Cast | Infix::Pipe => Precedence::Pipe,
            };

            if Some(precedence) <= outer {
                break;
            }

            let operator_start = self.current.span;
            self.enter(operator_start);

            for _ in 0..token_count {
                self.advance();
            }

            let operator_span = self.span_from(operator_start);

            left = match infix {
                Infix::Cast => {
                    // `|` and `&` after the type are operators, so a union needs parentheses.
                    let is_in_outer_cast = std::mem::replace(&mut self.is_in_cast, true);
                    let type_expr = self.parse_reference_type();
                    self.is_in_cast = is_in_outer_cast;

                    Expr {
                        span: left.span.cover(type_expr.span),
                        kind: ExprKind::Cast {
                            value: Box::new(left),
                            type_expr,
                        },
                    }
                }
                Infix::Pipe => {
                    let mut call = self.parse_prefix();

                    // In `a -> f()?`, the `?` belongs to the result of the pipe.
                    let mut try_spans = Vec::new();
                    while let ExprKind::Try(inner) = call.kind {
                        try_spans.push(call.span);
                        call = *inner;
                    }

                    if !matches!(call.kind, ExprKind::Call { .. } | ExprKind::Error) {
                        self.report_error(SyntaxError::CallAfterPipe, call.span);
                    }

                    let start = left.span;
                    let mut pipe = Expr {
                        span: start.cover(call.span),
                        kind: ExprKind::Pipe {
                            value: Box::new(left),
                            call: Box::new(call),
                        },
                    };

                    for try_span in try_spans.into_iter().rev() {
                        pipe = Expr {
                            span: start.cover(try_span),
                            kind: ExprKind::Try(Box::new(pipe)),
                        };
                    }

                    pipe
                }
                Infix::Binary(kind) => {
                    let right = self.parse_binary(Some(precedence));
                    Expr {
                        span: left.span.cover(right.span),
                        kind: ExprKind::Binary {
                            operator: BinaryOperator {
                                kind,
                                span: operator_span,
                            },
                            left: Box::new(left),
                            right: Box::new(right),
                        },
                    }
                }
            };
        }

        self.depth = outer_depth;
        left
    }

    /// Whether the same token follows directly, as in `<<`, `>>` and `..`, which are two tokens each.
    fn is_doubled(&self) -> bool {
        let next = self.peek(1);
        next.kind == self.current.kind && next.span.start == self.current.span.end
    }

    /// The infix operator at the current token with its token count.
    fn current_infix(&self) -> Option<(Infix, usize)> {
        use BinaryOperatorKind as Operator;

        let operator = match self.current.kind {
            TokenKind::As => return Some((Infix::Cast, 1)),
            TokenKind::ThinArrow => return Some((Infix::Pipe, 1)),
            TokenKind::Or => Operator::Or,
            TokenKind::And => Operator::And,
            TokenKind::EqualsEquals => Operator::Equal,
            TokenKind::BangEquals => Operator::NotEqual,
            TokenKind::Less if self.is_doubled() => Operator::ShiftLeft,
            TokenKind::Less => Operator::Less,
            TokenKind::LessEquals => Operator::LessEqual,
            TokenKind::Greater if self.is_doubled() => Operator::ShiftRight,
            TokenKind::Greater => Operator::Greater,
            TokenKind::GreaterEquals => Operator::GreaterEqual,
            TokenKind::Dot if self.is_doubled() => Operator::Range,
            TokenKind::Plus => Operator::Add,
            TokenKind::Minus => Operator::Subtract,
            TokenKind::Star => Operator::Multiply,
            TokenKind::Slash => Operator::Divide,
            TokenKind::Percent => Operator::Remainder,
            TokenKind::Ampersand => Operator::BitAnd,
            TokenKind::Pipe => Operator::BitOr,
            TokenKind::Caret => Operator::BitXor,
            _ => return None,
        };

        let is_doubled = matches!(
            operator,
            Operator::ShiftLeft | Operator::ShiftRight | Operator::Range
        );

        Some((Infix::Binary(operator), if is_doubled { 2 } else { 1 }))
    }

    pub(super) fn parse_prefix(&mut self) -> Expr {
        let kind = match self.current.kind {
            TokenKind::Bang => UnaryOperatorKind::Not,
            TokenKind::Minus => UnaryOperatorKind::Negate,
            TokenKind::Tilde => UnaryOperatorKind::BitNot,
            TokenKind::Star => UnaryOperatorKind::Deref,
            TokenKind::Ampersand => UnaryOperatorKind::Reference,
            _ => {
                let atom = self.parse_atom();
                return self.parse_postfix(atom);
            }
        };

        let operator = UnaryOperator {
            kind,
            span: self.advance().span,
        };

        self.enter(operator.span);
        let operand = self.parse_prefix();
        self.depth -= 1;

        Expr {
            span: operator.span.cover(operand.span),
            kind: ExprKind::Unary {
                operator,
                operand: Box::new(operand),
            },
        }
    }

    fn parse_postfix(&mut self, mut expr: Expr) -> Expr {
        let outer_depth = self.depth;
        loop {
            let start = expr.span;
            self.enter(self.current.span);

            let kind = match self.current.kind {
                TokenKind::OpenParen => {
                    let arguments = self.parse_arguments();

                    // `(name)(value)` is `name(value)`. Around a lambda, the parentheses are needed.
                    if let ExprKind::Path(path) = &expr.without_parentheses().kind {
                        expr = Expr {
                            span: path.span,
                            kind: ExprKind::Path(path.clone()),
                        };
                    }

                    ExprKind::Call {
                        callee: Box::new(expr),
                        type_arguments: Vec::new(),
                        arguments,
                    }
                }
                TokenKind::OpenBracket => {
                    self.advance();
                    let index = self.nested(Self::parse_expr);
                    self.expect(TokenKind::CloseBracket);

                    ExprKind::Index {
                        target: Box::new(expr),
                        index: Box::new(index),
                    }
                }
                TokenKind::Dot if !self.is_doubled() => {
                    self.advance();

                    let field = if self.is_at(TokenKind::Int) {
                        let token = self.advance();
                        self.ident_from(token)
                    } else {
                        self.expect_word(Expected::FieldName)
                    };

                    ExprKind::Field {
                        target: Box::new(expr),
                        field,
                    }
                }
                TokenKind::Question => {
                    self.advance();
                    ExprKind::Try(Box::new(expr))
                }
                TokenKind::Less
                    if matches!(expr.kind, ExprKind::Path(_) | ExprKind::Field { .. }) =>
                {
                    match self.try_generic_suffix(expr) {
                        Ok(kind) => kind,
                        Err(unchanged) => {
                            expr = unchanged;
                            break;
                        }
                    }
                }
                _ => break,
            };

            expr = Expr {
                kind,
                span: self.span_from(start),
            };
        }

        self.depth = outer_depth;
        expr
    }

    /// `name<T>(...)` or `Name<T> { ... }`. Returns the expression unchanged if `<` is a comparison.
    fn try_generic_suffix(&mut self, expr: Expr) -> Result<ExprKind, Expr> {
        let snapshot = self.snapshot();

        let Some(type_arguments) = self.try_parse_type_arguments() else {
            return Err(expr);
        };

        if self.is_at(TokenKind::OpenParen) {
            let arguments = self.parse_arguments();
            return Ok(ExprKind::Call {
                callee: Box::new(expr),
                type_arguments,
                arguments,
            });
        }

        if let ExprKind::Path(path) = &expr.kind
            && self.at_struct_literal_body()
        {
            let fields = self.parse_field_inits();
            return Ok(ExprKind::Struct {
                path: path.clone(),
                type_arguments,
                fields,
            });
        }

        self.restore(snapshot);
        Err(expr)
    }

    fn parse_arguments(&mut self) -> Vec<Expr> {
        self.advance();
        self.nested(|parser| parser.parse_list(TokenKind::CloseParen, Self::parse_expr))
    }

    pub(super) fn parse_atom(&mut self) -> Expr {
        if self.is_at(TokenKind::Int) {
            return self.parse_number();
        }

        let start = self.current.span;
        self.enter(start);

        let kind = match self.current.kind {
            TokenKind::True | TokenKind::False => {
                ExprKind::Bool(self.advance().kind == TokenKind::True)
            }
            TokenKind::Char { .. } => {
                let token = self.advance();
                ExprKind::Char(self.char_value(token))
            }
            TokenKind::String { .. } => {
                let token = self.advance();
                ExprKind::String(self.string_value(token))
            }
            TokenKind::FormatString { .. } => {
                let token = self.advance();
                ExprKind::FormatString(self.format_string_parts(token))
            }
            TokenKind::Identifier | TokenKind::ColonColon => self.parse_path_or_struct_literal(),
            TokenKind::Dot => {
                self.advance();
                let name = self.expect_word(Expected::TagName);
                let payload = self.parse_tag_payload(
                    &name,
                    |parser| parser.nested(Self::parse_expr),
                    |elements, span| Expr {
                        kind: ExprKind::Tuple(elements),
                        span,
                    },
                );

                ExprKind::Tag { name, payload }
            }
            TokenKind::OpenParen => self.nested(|parser| {
                parser.parse_parenthesized_or_tuple(
                    Self::parse_expr,
                    ExprKind::Parenthesized,
                    ExprKind::Tuple,
                )
            }),
            TokenKind::OpenBracket => {
                self.advance();

                ExprKind::Array(
                    self.nested(|parser| {
                        parser.parse_list(TokenKind::CloseBracket, Self::parse_expr)
                    }),
                )
            }
            TokenKind::OpenBrace if self.at_duck_literal() => {
                ExprKind::Duck(self.parse_field_inits())
            }
            TokenKind::OpenBrace => ExprKind::Block(self.parse_block()),
            TokenKind::Fn => ExprKind::Lambda(Box::new(self.parse_lambda())),
            TokenKind::If => ExprKind::If(Box::new(self.parse_if())),
            TokenKind::While => {
                self.advance();
                let condition = self.parse_condition(BraceAfterName::Block);
                let body = self.parse_block();
                ExprKind::While {
                    condition: Box::new(condition),
                    body,
                }
            }
            TokenKind::For => ExprKind::For(Box::new(self.parse_for())),
            TokenKind::Match => ExprKind::Match(Box::new(self.parse_match())),
            TokenKind::Return => {
                self.advance();
                let has_value = !self.at_closing_token() && !self.is_at(TokenKind::FatArrow);
                let value = has_value.then(|| Box::new(self.parse_expr()));
                ExprKind::Return(value)
            }
            TokenKind::Break => {
                self.advance();
                ExprKind::Break
            }
            TokenKind::Continue => {
                self.advance();
                ExprKind::Continue
            }
            TokenKind::Defer => {
                self.advance();
                ExprKind::Defer(Box::new(self.parse_deferred_call()))
            }
            TokenKind::Async => {
                self.advance();
                ExprKind::Async(Box::new(self.parse_deferred_call()))
            }
            TokenKind::Go => {
                self.advance();
                ExprKind::GoBlock(self.parse_raw_block(RawBlockKind::Go))
            }
            // No prefix operator starts with `<`, so this is markup.
            TokenKind::Less => ExprKind::Markup(Box::new(self.parse_markup())),
            _ => {
                self.report_expected(Expected::Expression);

                if !self.at_closing_token() {
                    self.advance();
                }

                ExprKind::Error
            }
        };

        self.depth -= 1;

        Expr {
            kind,
            span: self.span_from(start),
        }
    }

    pub(super) fn at_closing_token(&self) -> bool {
        matches!(
            self.current.kind,
            TokenKind::CloseBrace
                | TokenKind::CloseParen
                | TokenKind::CloseBracket
                | TokenKind::Semicolon
                | TokenKind::Comma
                | TokenKind::EndOfFile
        )
    }

    /// `1`, or `1.5`, which is three adjacent tokens.
    fn parse_number(&mut self) -> Expr {
        let integer = self.advance();
        let dot = self.current;
        let fraction = self.peek(1);
        let is_float = dot.kind == TokenKind::Dot
            && dot.span.start == integer.span.end
            && fraction.kind == TokenKind::Int
            && fraction.span.start == dot.span.end;
        if !is_float {
            return Expr {
                kind: ExprKind::Int(self.int_value(integer)),
                span: integer.span,
            };
        }

        self.advance();
        self.advance();
        let span = integer.span.cover(fraction.span);
        let value = self.lexer.source[span.byte_range()]
            .replace('_', "")
            .parse::<f64>()
            .unwrap_or_else(|_| {
                self.report_error(SyntaxError::InvalidNumber, span);

                0.0
            });

        Expr {
            kind: ExprKind::Float(value),
            span,
        }
    }

    fn parse_path_or_struct_literal(&mut self) -> ExprKind {
        let path = self.parse_path();
        let needs_parentheses = self.brace_after_name == BraceAfterName::Block
            && self.is_at(TokenKind::OpenBrace)
            && self.at_duck_literal()
            && self.is_struct_literal_in_head();
        if needs_parentheses || self.at_struct_literal_body() {
            let fields = self.parse_field_inits();

            if needs_parentheses {
                self.report_bare_struct_literal(self.span_from(path.span));
            }

            return ExprKind::Struct {
                path,
                type_arguments: Vec::new(),
                fields,
            };
        }

        ExprKind::Path(path)
    }

    /// Whether `{ field: ... }` in the head of an `if`, `while` or `for` is a struct literal.
    /// It is one if the rest of the head or the block follows.
    /// Otherwise it is the block, as in `if flag { name: 0 }`, which completion produces (`lsp::query::completion`).
    fn is_struct_literal_in_head(&self) -> bool {
        let mut lexer = self.lexer.clone();
        let mut depth = 1;
        while depth > 0 {
            match lexer.next_token().kind {
                TokenKind::OpenBrace => depth += 1,
                TokenKind::CloseBrace => depth -= 1,
                TokenKind::EndOfFile => return false,
                _ => {}
            }
        }

        let next = std::iter::repeat_with(|| lexer.next_token())
            .find(|token| token.kind != TokenKind::DocComment)
            .map_or(TokenKind::EndOfFile, |token| token.kind);
        !matches!(
            next,
            TokenKind::CloseBrace | TokenKind::Semicolon | TokenKind::EndOfFile
        )
    }

    /// `Name {}` or `Name { field: ... }`.
    fn at_struct_literal_body(&self) -> bool {
        if self.brace_after_name != BraceAfterName::StructLiteral
            || !self.is_at(TokenKind::OpenBrace)
        {
            return false;
        }

        let next = self.peek(1);
        if next.kind == TokenKind::CloseBrace {
            return true;
        }

        self.is_word(next)
            && matches!(
                self.peek(2).kind,
                TokenKind::Colon | TokenKind::Comma | TokenKind::CloseBrace
            )
    }

    /// `{ name: ...` or `{ name, ...`. `{ name }` is a block.
    pub(super) fn at_duck_literal(&self) -> bool {
        self.is_word(self.peek(1))
            && matches!(self.peek(2).kind, TokenKind::Colon | TokenKind::Comma)
    }

    /// `{ name: value, ... }` of struct and duck literals.
    /// `{ name }` is short for `{ name: name }`; the value gets the span of the name.
    fn parse_field_inits(&mut self) -> Vec<FieldInit> {
        self.advance();

        self.nested(|parser| {
            parser.parse_list(TokenKind::CloseBrace, |parser| {
                let is_keyword = !parser.is_at(TokenKind::Identifier);
                let name = parser.expect_word(Expected::FieldName);
                let value = if parser.eat(TokenKind::Colon).is_some() {
                    parser.parse_expr()
                } else {
                    if is_keyword && name.name != Symbol::EMPTY {
                        let keyword = parser.symbols.text(name.name).to_string();
                        parser.report_error(SyntaxError::KeywordWithoutValue(keyword), name.span);
                    }

                    Expr {
                        span: name.span,
                        kind: ExprKind::Path(Path::of_name(&name)),
                    }
                };

                FieldInit {
                    span: parser.span_from(name.span),
                    name,
                    value,
                }
            })
        })
    }

    /// The operand of `async` or `defer`. A block ends it, so `.wait()` in `async { ... }.wait()` is called on the channel.
    fn parse_deferred_call(&mut self) -> Expr {
        if self.is_at(TokenKind::OpenBrace) && !self.at_duck_literal() {
            let block = self.parse_block();
            return Expr {
                span: block.span,
                kind: ExprKind::Block(block),
            };
        }

        self.parse_expr()
    }

    /// Comma-separated elements up to and including `closing`.
    pub(super) fn parse_list<T>(
        &mut self,
        closing: TokenKind,
        mut parse_element: impl FnMut(&mut Self) -> T,
    ) -> Vec<T> {
        let mut elements = Vec::new();
        while !self.is_at(closing) && !self.is_at(TokenKind::EndOfFile) {
            elements.push(parse_element(self));

            if closing == TokenKind::Greater {
                self.split_greater();
            }

            if self.eat(TokenKind::Comma).is_none() {
                break;
            }
        }

        self.expect(closing);
        elements
    }

    /// `(value)` directly after a tag name. `(first, second)` is a tuple payload (ADR 0014), which `tuple` builds.
    pub(super) fn parse_tag_payload<T>(
        &mut self,
        name: &Ident,
        mut parse: impl FnMut(&mut Self) -> T,
        tuple: impl FnOnce(Vec<T>, Span) -> T,
    ) -> Option<Box<T>> {
        if !self.is_at(TokenKind::OpenParen) || self.current.span.start != name.span.end {
            return None;
        }

        // The last three tokens are the name, its dot and the token before the tag.
        let is_after_block =
            self.consumed[2].is_some_and(|token| token.kind == TokenKind::CloseBrace);
        let start = self.advance().span;
        if self.eat(TokenKind::CloseParen).is_some() {
            self.report_empty_payload(name, self.span_from(start), is_after_block);
            return None;
        }

        let first = parse(self);
        if self.eat(TokenKind::Comma).is_none() || self.is_at(TokenKind::CloseParen) {
            self.expect(TokenKind::CloseParen);
            return Some(Box::new(first));
        }

        let mut elements = vec![first];
        elements.extend(self.parse_list(TokenKind::CloseParen, parse));
        Some(Box::new(tuple(elements, self.span_from(start))))
    }

    /// `(a)` is `a` in parentheses. `()`, `(a,)` and `(a, b)` are tuples.
    pub(super) fn parse_parenthesized_or_tuple<T, K>(
        &mut self,
        mut parse: impl FnMut(&mut Self) -> T,
        parenthesized: impl FnOnce(Box<T>) -> K,
        tuple: impl FnOnce(Vec<T>) -> K,
    ) -> K {
        self.advance();

        if self.eat(TokenKind::CloseParen).is_some() {
            return tuple(Vec::new());
        }

        let first = parse(self);
        if self.eat(TokenKind::CloseParen).is_some() {
            return parenthesized(Box::new(first));
        }

        let mut elements = vec![first];
        if self.eat(TokenKind::Comma).is_some() {
            elements.extend(self.parse_list(TokenKind::CloseParen, parse));
        } else {
            self.expect(TokenKind::CloseParen);
        }

        tuple(elements)
    }

    fn parse_lambda(&mut self) -> Lambda {
        self.advance();
        let mut params = Vec::new();
        if self.expect(TokenKind::OpenParen).is_some() {
            params = self.parse_list(TokenKind::CloseParen, |parser| {
                let name = parser.expect_identifier();
                let type_expr = parser.eat(TokenKind::Colon).map(|_| parser.parse_type());
                LambdaParam {
                    span: parser.span_from(name.span),
                    name,
                    type_expr,
                }
            });
        }

        let return_type = self.eat(TokenKind::ThinArrow).map(|_| self.parse_type());
        let body = self.nested(Self::parse_block);
        Lambda {
            params,
            return_type,
            body,
        }
    }
}

// Values of literal tokens: escapes, integer ranges and the interpolations of format strings

impl<'src> Parser<'src> {
    /// `255`, `1_000`, `0xff` or `0b1010`.
    fn int_value(&mut self, token: Token) -> u64 {
        let text = self.text(token);
        let (digits, radix) = match text.get(..2) {
            Some("0x") => (&text[2..], 16),
            Some("0b") => (&text[2..], 2),
            Some("0o") => (&text[2..], 8),
            _ => (text, 10),
        };

        let is_well_placed =
            !digits.starts_with('_') && !digits.ends_with('_') && !digits.contains("__");
        let cleaned = digits.replace('_', "");
        let all_digits = !cleaned.is_empty() && cleaned.chars().all(|digit| digit.is_digit(radix));
        if !is_well_placed || !all_digits {
            self.report_error(SyntaxError::InvalidInteger, token.span);

            return 0;
        }

        u64::from_str_radix(&cleaned, radix).unwrap_or_else(|_| {
            self.report_error(SyntaxError::IntegerTooLarge, token.span);

            0
        })
    }

    pub(super) fn string_value(&mut self, token: Token) -> String {
        let terminated = matches!(token.kind, TokenKind::String { terminated: true });
        let (content, start) = self.literal_content(token, 1, terminated, "string");
        self.unescape(content, start)
    }

    fn char_value(&mut self, token: Token) -> char {
        let terminated = matches!(token.kind, TokenKind::Char { terminated: true });
        let (content, content_start) =
            self.literal_content(token, 1, terminated, "character literal");
        let value = self.unescape(content, content_start);
        let mut characters = value.chars();
        if let (Some(character), None) = (characters.next(), characters.next()) {
            return character;
        }

        if terminated {
            self.report_long_character(token.span, content, value.chars().count());
        }

        '\0'
    }

    /// The text between the quotes and its offset. Reports an unterminated literal.
    fn literal_content(
        &mut self,
        token: Token,
        prefix_length: usize,
        terminated: bool,
        what: &'static str,
    ) -> (&'src str, usize) {
        let start = token.span.start as usize + prefix_length;
        let end = token.span.end as usize - usize::from(terminated);

        if !terminated {
            let opening = self.span(token.span.start as usize, start);
            self.report_error(SyntaxError::Unterminated(what), opening);
        }

        (&self.lexer.source[start..end.max(start)], start)
    }

    /// Resolves escapes in `raw`, which starts at byte `raw_start` of the file.
    fn unescape(&mut self, raw: &str, raw_start: usize) -> String {
        let mut value = String::with_capacity(raw.len());
        let mut characters = raw.char_indices();
        while let Some((index, character)) = characters.next() {
            if character != '\\' {
                value.push(character);
                continue;
            }

            let Some((_, escaped)) = characters.next() else {
                break;
            };

            let resolved = match escaped {
                '0' => '\0',
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                '\\' | '"' | '\'' | '{' | '}' => escaped,
                'u' => {
                    let start = raw_start + index;
                    let number = raw[index + 2..]
                        .strip_prefix('{')
                        .and_then(|rest| rest.split_once('}'))
                        .filter(|(digits, _)| !digits.is_empty());
                    let Some((digits, _)) = number else {
                        self.report_error(
                            SyntaxError::InvalidUnicodeEscape,
                            self.span(start, start + 2),
                        );

                        continue;
                    };

                    let len = "\\u{}".len() + digits.len();
                    while characters.offset() < index + len && characters.next().is_some() {}

                    let is_hexadecimal = digits.bytes().all(|digit| digit.is_ascii_hexdigit());
                    let code = u32::from_str_radix(digits, 16).ok();
                    match code.filter(|_| is_hexadecimal).and_then(char::from_u32) {
                        Some(character) => character,
                        None => {
                            self.report_error(
                                SyntaxError::NoSuchCharacter(digits.to_string()),
                                self.span(start, start + len),
                            );

                            char::REPLACEMENT_CHARACTER
                        }
                    }
                }
                _ => {
                    let start = raw_start + index;
                    let span = self.span(start, start + 1 + escaped.len_utf8());
                    self.report_error(SyntaxError::UnknownEscape(escaped), span);

                    escaped
                }
            };

            value.push(resolved);
        }

        value
    }

    fn format_string_parts(&mut self, token: Token) -> Vec<FormatPart> {
        let terminated = matches!(token.kind, TokenKind::FormatString { terminated: true });
        let (content, content_start) = self.literal_content(token, 2, terminated, "format string");
        let diagnostics_before = self.diagnostics.len();
        let content_end = content_start + content.len();
        let mut parts = Vec::new();
        let mut text_start = content_start;
        let mut position = content_start;
        while position < content_end {
            match self.lexer.source.as_bytes()[position] {
                b'\\' => position += escape_len(&self.lexer.source[position..content_end]),
                b'{' => {
                    self.push_format_text(&mut parts, text_start, position);
                    let (expr, after) = self.parse_interpolation(position, content_end);
                    parts.push(FormatPart::Expr(expr));
                    position = after;
                    text_start = after;
                }
                _ => position += 1,
            }
        }

        self.push_format_text(
            &mut parts,
            text_start,
            content_end.min(position.max(text_start)),
        );

        if !terminated {
            // The literal is already reported, so errors inside its interpolations are noise.
            self.diagnostics.truncate(diagnostics_before);
        }

        parts
    }

    fn push_format_text(&mut self, parts: &mut Vec<FormatPart>, start: usize, end: usize) {
        if start >= end {
            return;
        }

        let raw = &self.lexer.source[start..end];
        let text = self.unescape(raw, start);
        parts.push(FormatPart::Text {
            text,
            span: self.span(start, end),
        });
    }

    /// Parses `{ expr }`, whose `{` is at `open`, in a format string or in markup that ends at `limit`.
    /// Returns the expression and the offset after the `}`.
    pub(super) fn parse_interpolation(&mut self, open: usize, limit: usize) -> (Expr, usize) {
        let lexer = Lexer::with_range(self.lexer.source, self.lexer.file, open + 1, limit);
        let mut inner = Parser::new(lexer, &mut *self.symbols);
        inner.depth = self.depth;
        inner.open_elements = std::mem::take(&mut self.open_elements);

        let expr = if inner.is_at(TokenKind::CloseBrace) {
            let span = inner.span(open + 1, inner.current.span.start as usize);
            inner.report_error(SyntaxError::EmptyInterpolation, span);

            Expr {
                kind: ExprKind::Error,
                span,
            }
        } else {
            inner.parse_expr()
        };

        if !inner.is_at(TokenKind::CloseBrace) {
            inner.report_expected(Expected::Token(TokenKind::CloseBrace));
        }

        let close = inner.is_at(TokenKind::CloseBrace).then_some(inner.current);
        let is_too_deep = inner.is_too_deep;
        let mut diagnostics = inner.diagnostics;
        self.open_elements = inner.open_elements;

        let after = match close {
            Some(close) => close.span.end as usize,
            None if is_too_deep => limit,
            None => {
                // The parser got lost, so only its first error is reliable.
                let first_error = diagnostics
                    .iter()
                    .position(|diagnostic| diagnostic.severity == Severity::Error);
                diagnostics.truncate(first_error.map_or(0, |index| index + 1));

                let after = self.lexer.find_closing_brace(open, limit);
                if after.is_none() {
                    diagnostics.clear();
                    let span = self.span(open, open + 1);
                    self.report_error(SyntaxError::Unterminated("`{`"), span);
                }

                after.unwrap_or(limit)
            }
        };

        for diagnostic in diagnostics {
            self.report(diagnostic);
        }

        if is_too_deep {
            self.give_up();
        }

        (expr, after)
    }
}
