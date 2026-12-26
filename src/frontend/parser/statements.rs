//! Statements, blocks and the expressions made of them (`if`, `while`, `for`, `match`), with their patterns.

use super::errors::{Expected, SyntaxError};
use super::{BraceAfterName, Parser};
use crate::diagnostics::codes::UNTERMINATED;
use crate::frontend::ast::*;
use crate::frontend::lexer::{Token, TokenKind};

impl Parser<'_> {
    pub(super) fn parse_if(&mut self) -> IfExpr {
        self.advance();
        let condition = self.parse_condition(BraceAfterName::Block);
        let then_block = self.parse_block();

        let else_branch = self.eat(TokenKind::Else).map(|_| {
            let start = self.current.span;

            self.enter(start);
            let kind = if self.is_at(TokenKind::If) {
                ExprKind::If(Box::new(self.parse_if()))
            } else {
                ExprKind::Block(self.parse_block())
            };

            self.depth -= 1;

            Expr {
                kind,
                span: self.span_from(start),
            }
        });

        IfExpr {
            condition,
            then_block,
            else_branch,
        }
    }

    pub(super) fn parse_for(&mut self) -> ForExpr {
        self.advance();
        let binding = self.parse_binding();
        self.expect(TokenKind::In);
        let iterable = self.parse_condition(BraceAfterName::Block);
        let body = self.parse_block();
        ForExpr {
            binding,
            iterable,
            body,
        }
    }

    pub(super) fn parse_match(&mut self) -> MatchExpr {
        self.advance();
        let scrutinee = self.parse_condition(BraceAfterName::Arms);
        let arms = match self.expect(TokenKind::OpenBrace) {
            Some(_) => self.nested(Self::parse_match_arms),
            None => Vec::new(),
        };

        MatchExpr { scrutinee, arms }
    }

    /// The arms up to and including the `}`.
    fn parse_match_arms(&mut self) -> Vec<MatchArm> {
        let mut arms = Vec::new();
        while !self.is_at(TokenKind::CloseBrace) && !self.is_at(TokenKind::EndOfFile) {
            let before = self.current.span.start;
            let arm = self.parse_match_arm();
            let needs_comma = !arm.body.kind.is_block_like();
            arms.push(arm);

            if self.eat(TokenKind::Comma).is_none() {
                if needs_comma && !self.is_at(TokenKind::CloseBrace) {
                    self.report_expected(Expected::CommaOrCloseBrace);
                }

                if self.current.span.start == before {
                    self.advance();
                }
            }
        }

        self.expect(TokenKind::CloseBrace);
        arms
    }

    fn parse_match_arm(&mut self) -> MatchArm {
        let pattern = self.parse_pattern();
        let guard = self.eat(TokenKind::If).map(|_| self.parse_expr());

        self.expect(TokenKind::FatArrow);
        let body = self.parse_arm_body();
        MatchArm {
            span: pattern.span.cover(body.span),
            pattern,
            guard,
            body,
        }
    }

    /// No comma is needed after a block, so the next pattern may follow its `}`:
    /// `.tag(value) =>`, `-1 =>`, `(1, _) =>` and `&User =>` do not continue the body.
    fn parse_arm_body(&mut self) -> Expr {
        if !self.at_block_like_statement() {
            return self.parse_expr();
        }

        let atom = self.parse_atom();
        if self.at_next_arm() {
            return atom;
        }

        self.parse_rest_of_expr(atom)
    }

    fn at_next_arm(&mut self) -> bool {
        if !matches!(
            self.current.kind,
            TokenKind::Dot | TokenKind::Minus | TokenKind::OpenParen | TokenKind::Ampersand
        ) {
            return false;
        }

        let before = self.snapshot();
        self.parse_pattern();
        let is_arm = matches!(self.current.kind, TokenKind::FatArrow | TokenKind::If);
        self.restore(before);
        is_arm
    }

    pub(super) fn parse_block(&mut self) -> Block {
        let start = self.current.span;
        let mut statements = Vec::new();
        let mut tail = None;
        if self.expect(TokenKind::OpenBrace).is_none() {
            return Block {
                statements,
                tail,
                span: self.missing_span(),
            };
        }

        let outer = std::mem::replace(&mut self.brace_after_name, BraceAfterName::StructLiteral);
        let was_recovering = self.is_recovering;

        while !self.is_at(TokenKind::CloseBrace) && !self.is_at(TokenKind::EndOfFile) {
            if let Some(previous_tail) = tail.take() {
                // It was not the last expression, so its `;` is missing.
                statements.push(expression_statement(*previous_tail, None));
            }

            let before = self.current.span.start;
            let errors_before = self.error_count;
            self.is_recovering = false;

            if self.eat(TokenKind::Semicolon).is_some() {
                continue;
            }

            if matches!(self.current.kind, TokenKind::Let | TokenKind::Const) {
                statements.push(self.parse_let());

                if self.is_recovering {
                    self.skip_rest_of_statement();
                }

                continue;
            }

            let expr = if self.at_block_like_statement() {
                self.parse_block_like_statement()
            } else {
                self.parse_expr()
            };

            if let Some(semicolon) = self.eat(TokenKind::Semicolon) {
                statements.push(expression_statement(expr, Some(semicolon)));
            } else if self.is_at(TokenKind::CloseBrace) || expr.kind.is_block_like() {
                tail = Some(Box::new(expr));

                if self.is_recovering {
                    self.skip_rest_of_statement();
                }
            } else {
                if self.error_count == errors_before && !matches!(expr.kind, ExprKind::Error) {
                    let position = self.missing_span();
                    let found = self.current.kind;
                    self.report_error(SyntaxError::MissingSemicolon(found), position);
                }

                statements.push(expression_statement(expr, None));

                if self.current.span.start == before {
                    self.advance();
                }

                self.skip_rest_of_statement();
            }
        }

        self.brace_after_name = outer;

        if self.eat(TokenKind::CloseBrace).is_some() {
            self.is_recovering = was_recovering;
        } else {
            // Another unclosed bracket already swallowed the rest of the file.
            let last = self.diagnostics.last();
            self.is_recovering = last.is_some_and(|last| last.code == UNTERMINATED);
            self.report_expected(Expected::Token(TokenKind::CloseBrace));
        }

        Block {
            statements,
            tail,
            span: self.span_from(start),
        }
    }

    /// A block-like expression at the start of a statement ends at its `}`. A following `-x` or `*p = 1` is a new statement.
    fn at_block_like_statement(&self) -> bool {
        match self.current.kind {
            TokenKind::If | TokenKind::While | TokenKind::For | TokenKind::Match => true,
            TokenKind::OpenBrace => !self.at_duck_literal(),
            TokenKind::Go | TokenKind::Async | TokenKind::Defer => {
                self.peek(1).kind == TokenKind::OpenBrace
            }
            _ => false,
        }
    }

    /// Only `as` and `?`, which cannot start a statement, continue a block-like statement (`go { ... } as String`).
    /// A `.` starts a new expression, even on the same line, because `.none` is a tag.
    fn parse_block_like_statement(&mut self) -> Expr {
        let atom = self.parse_atom();
        if !matches!(self.current.kind, TokenKind::As | TokenKind::Question) {
            return atom;
        }

        self.parse_rest_of_expr(atom)
    }

    /// `name`, `(low, high)` or `{ name, age }`.
    fn parse_binding(&mut self) -> Binding {
        let start = self.current.span;

        let kind = match self.current.kind {
            TokenKind::OpenParen => {
                self.advance();
                self.enter(start);
                let mut elements = self.parse_list(TokenKind::CloseParen, Self::parse_binding);
                self.depth -= 1;

                // `(name)` is just `name`.
                if elements.len() == 1 {
                    return elements.remove(0);
                }

                BindingKind::Tuple(elements)
            }
            TokenKind::OpenBrace => {
                self.advance();
                BindingKind::Fields(self.parse_list(TokenKind::CloseBrace, Self::expect_identifier))
            }
            _ => BindingKind::Name(self.expect_identifier()),
        };

        Binding {
            kind,
            span: self.span_from(start),
        }
    }

    fn parse_let(&mut self) -> Stmt {
        let keyword = self.advance();
        let binding = self.parse_binding();
        let type_expr = self.eat(TokenKind::Colon).map(|_| self.parse_type());
        // Only a single name can get its value later.
        let has_value = match binding.kind {
            BindingKind::Name(_) => self.eat(TokenKind::Equals),
            _ => self.expect(TokenKind::Equals),
        };

        let value = has_value.map(|_| self.parse_expr());
        self.expect(TokenKind::Semicolon);

        Stmt {
            kind: StmtKind::Let(LetStmt {
                is_const: keyword.kind == TokenKind::Const,
                keyword: keyword.span,
                binding,
                type_expr,
                value,
            }),
            span: self.span_from(keyword.span),
        }
    }
}

fn expression_statement(expr: Expr, semicolon: Option<Token>) -> Stmt {
    Stmt {
        span: semicolon.map_or(expr.span, |semicolon| expr.span.cover(semicolon.span)),
        kind: StmtKind::Expr {
            expr,
            has_semicolon: semicolon.is_some(),
        },
    }
}

// Patterns

impl Parser<'_> {
    fn parse_pattern(&mut self) -> Pattern {
        let first = self.parse_single_pattern();
        if !self.is_at(TokenKind::Pipe) {
            return first;
        }

        let start = first.span;
        let mut alternatives = vec![first];
        while self.eat(TokenKind::Pipe).is_some() {
            alternatives.push(self.parse_single_pattern());
        }

        Pattern {
            kind: PatternKind::Alternatives(alternatives),
            span: self.span_from(start),
        }
    }

    fn parse_single_pattern(&mut self) -> Pattern {
        let start = self.current.span;
        self.enter(start);

        let kind = match self.current.kind {
            _ if self.at_identifier("_") => {
                self.advance();
                PatternKind::Wildcard
            }
            TokenKind::Identifier if self.peek(1).kind == TokenKind::Colon => {
                let name = self.expect_identifier();
                self.advance();

                PatternKind::TypedBinding {
                    name,
                    type_expr: self.parse_type(),
                }
            }
            TokenKind::Dot => {
                self.advance();
                let name = self.expect_word(Expected::TagName);
                let payload =
                    self.parse_tag_payload(&name, Self::parse_pattern, |elements, span| Pattern {
                        kind: PatternKind::Tuple(elements),
                        span,
                    });

                PatternKind::Tag { name, payload }
            }
            TokenKind::OpenParen if self.at_tuple_pattern() => {
                self.advance();
                PatternKind::Tuple(self.parse_list(TokenKind::CloseParen, Self::parse_pattern))
            }
            TokenKind::Int
            | TokenKind::Minus
            | TokenKind::True
            | TokenKind::False
            | TokenKind::Char { .. }
            | TokenKind::String { .. } => PatternKind::Literal(Box::new(self.parse_literal())),
            TokenKind::Identifier if self.at_single_name() => {
                PatternKind::Name(self.expect_identifier())
            }
            // A `|` separates patterns here, so `Int[] | 5` works like `5 | Int[]`.
            _ => PatternKind::Type(self.parse_intersection_type()),
        };

        self.depth -= 1;

        Pattern {
            kind,
            span: self.span_from(start),
        }
    }

    /// A single name, such as `user` in `.some(user)`. Name resolution decides whether it binds the value or names a type.
    fn at_single_name(&self) -> bool {
        !self.at_identifier("_")
            && matches!(
                self.peek(1).kind,
                TokenKind::CloseParen
                    | TokenKind::Comma
                    | TokenKind::Pipe
                    | TokenKind::FatArrow
                    | TokenKind::If
            )
    }

    /// A number, string, character or boolean. `Float` literals are reported, because comparing them for equality is rarely intended.
    /// Does not parse a full expression:
    /// `at_next_arm` tries a pattern in the middle of an arm body, so nested matches would be parsed twice per level.
    fn parse_literal(&mut self) -> Expr {
        let minus = self.eat(TokenKind::Minus);
        let start = minus.map_or(self.current.span, |minus| minus.span);

        let value = match self.current.kind {
            TokenKind::Int
            | TokenKind::True
            | TokenKind::False
            | TokenKind::Char { .. }
            | TokenKind::String { .. } => self.parse_atom(),
            TokenKind::Identifier => {
                let path = self.parse_path();
                Expr {
                    span: path.span,
                    kind: ExprKind::Path(path),
                }
            }
            _ => Expr {
                span: start,
                kind: ExprKind::Error,
            },
        };

        let literal = match minus {
            Some(minus) => Expr {
                span: minus.span.cover(value.span),
                kind: ExprKind::Unary {
                    operator: UnaryOperator {
                        kind: UnaryOperatorKind::Negate,
                        span: minus.span,
                    },
                    operand: Box::new(value),
                },
            },
            None => value,
        };

        let number = match &literal.kind {
            ExprKind::Unary { operand, .. } => &operand.kind,
            kind => kind,
        };

        match number {
            ExprKind::Float(_) => self.report_error(SyntaxError::FloatPattern, literal.span),
            ExprKind::Int(_) => {}
            _ if minus.is_some() => self.report_error(SyntaxError::NumberAfterMinus, literal.span),
            _ => {}
        }

        literal
    }

    /// `(Int, String)` is a tuple. `(Map<String, Int>)` and `(Int, String)[]` are types.
    fn at_tuple_pattern(&self) -> bool {
        let mut lexer = self.lexer.clone();
        let mut token = self.current;
        let mut depth = 0_usize;
        let mut has_comma = false;
        loop {
            match token.kind {
                TokenKind::OpenParen
                | TokenKind::OpenBracket
                | TokenKind::OpenBrace
                | TokenKind::Less => depth += 1,
                TokenKind::CloseParen
                | TokenKind::CloseBracket
                | TokenKind::CloseBrace
                | TokenKind::Greater => {
                    depth -= 1;
                    if depth == 0 {
                        return has_comma && lexer.next_token().kind != TokenKind::OpenBracket;
                    }
                }
                TokenKind::Comma if depth == 1 => has_comma = true,
                TokenKind::FatArrow
                | TokenKind::If
                | TokenKind::Semicolon
                | TokenKind::EndOfFile => return has_comma,
                _ => {}
            }

            token = lexer.next_token();
        }
    }
}
