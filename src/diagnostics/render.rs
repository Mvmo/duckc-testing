//! Renders diagnostics as text for terminals and snapshot files.

use super::{Diagnostic, Label, Severity};
use crate::source::{FileId, SourceFile, SourceMap};

#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    pub colors: bool,
}

/// The full report with source excerpts.
pub fn render_report(
    diagnostics: &[Diagnostic],
    source_map: &SourceMap,
    options: RenderOptions,
) -> String {
    let mut output = String::new();
    for (index, diagnostic) in diagnostics.iter().enumerate() {
        // A missing `use` or a `const` that should be `let` is reported at every use. The terminal only shows the first.
        let is_same = |other: &&Diagnostic| {
            other.is_shown_once
                && other.secondary.iter().eq(&diagnostic.secondary)
                && other.message == diagnostic.message
                && other.help == diagnostic.help
                && other.primary.span.file == diagnostic.primary.span.file
        };

        if diagnostics[..index].iter().any(|other| is_same(&other)) {
            continue;
        }

        let mut diagnostic = diagnostic.clone();
        let repeated = diagnostics[index + 1..].iter().filter(is_same).count();
        if repeated > 0 {
            let place = if repeated == 1 { "place" } else { "places" };
            let note = format!("the same at {repeated} more {place} in this file");
            diagnostic.notes.push(note);
        }

        write_report(&mut output, &diagnostic, source_map, options);
    }

    output
}

/// One line per diagnostic: `path:line:column: error[E0201]: message`.
pub fn render_short(diagnostic: &Diagnostic, source_map: &SourceMap) -> String {
    format!(
        "{}: {}[{}]: {}",
        source_map.describe_start(diagnostic.primary.span),
        severity_word(diagnostic.severity),
        diagnostic.code,
        diagnostic.message
    )
}

pub fn severity_word(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
    }
}

fn write_report(
    output: &mut String,
    diagnostic: &Diagnostic,
    source_map: &SourceMap,
    options: RenderOptions,
) {
    let (kind, color) = match diagnostic.severity {
        Severity::Error => ("Error", Color::Red),
        Severity::Warning => ("Warning", Color::Yellow),
    };

    let head = options.paint(color, &format!("[{}] {kind}:", diagnostic.code));
    output.push_str(&format!("{head} {}\n", diagnostic.message));
    let margin = write_excerpts(output, diagnostic, source_map, options);
    let bar = options.paint(Color::Gray, &format!("{} │", " ".repeat(margin)));
    let notes = diagnostic.notes.iter().map(|note| ("Note", note));
    let help = diagnostic.help.iter().map(|help| ("Help", help));
    for (title, text) in notes.chain(help) {
        output.push_str(&format!("{bar}\n"));

        for (index, line) in text.lines().enumerate() {
            let title = if index == 0 {
                options.paint(Color::Blue, &format!("{title}:"))
            } else {
                " ".repeat(title.len() + 1)
            };

            output.push_str(&format!("{bar} {title} {line}\n"));
        }
    }

    let end = options.paint(Color::Gray, &format!("{}╯", "─".repeat(margin + 1)));
    output.push_str(&format!("{end}\n"));
}

// The code with its labels

const TAB_REPLACEMENT: &str = "    ";

#[derive(Clone, Copy, Debug)]
enum Color {
    Red,
    Yellow,
    Blue,
    Gray,
}

impl RenderOptions {
    fn paint(self, color: Color, text: &str) -> String {
        if !self.colors {
            return text.to_string();
        }

        let code = match color {
            Color::Red => "31",
            Color::Yellow => "33",
            Color::Blue => "34",
            Color::Gray => "90",
        };

        format!("\u{1b}[{code}m{text}\u{1b}[0m")
    }
}

/// A label on one line, in terminal columns. A multi-line label marks the rest of its first line.
struct Mark<'diagnostic> {
    start: usize,
    end: usize,
    message: &'diagnostic str,
    color: Color,
}

impl Mark<'_> {
    /// The column of the connector to the message.
    fn middle(&self) -> usize {
        (self.start + self.end - 1) / 2
    }
}

struct MarkedLine<'diagnostic> {
    /// Zero-based.
    number: u32,
    marks: Vec<Mark<'diagnostic>>,
}

/// Returns the width of the line number gutter.
fn write_excerpts(
    output: &mut String,
    diagnostic: &Diagnostic,
    source_map: &SourceMap,
    options: RenderOptions,
) -> usize {
    // The first label in each file, starting with the primary one.
    let mut first_labels: Vec<&Label> = Vec::new();
    for label in std::iter::once(&diagnostic.primary).chain(&diagnostic.secondary) {
        let is_same_file = |first: &&Label| first.span.file == label.span.file;
        if !first_labels.iter().any(is_same_file) {
            first_labels.push(label);
        }
    }

    let excerpts: Vec<_> = first_labels
        .into_iter()
        .map(|first| {
            let source = source_map.file(first.span.file);
            let lines = marked_lines(diagnostic, first.span.file, source);
            (first, source, lines)
        })
        .collect();
    let numbers = excerpts.iter().flat_map(|(_, _, lines)| lines);
    let highest = numbers.map(|line| line.number + 1).max().unwrap_or(1);
    let margin = highest.to_string().len() + 1;
    let gray = |text: &str| options.paint(Color::Gray, text);
    let indent = " ".repeat(margin);
    for (index, (first, source, lines)) in excerpts.iter().enumerate() {
        let corner = if index == 0 { "╭" } else { "├" };
        output.push_str(&format!(
            "{indent} {} {} {}\n",
            gray(&format!("{corner}─[")),
            source_map.describe_start(first.span),
            gray("]")
        ));

        output.push_str(&format!("{indent} {}\n", gray("│")));
        let mut previous = None;
        for line in lines {
            if previous.is_some_and(|previous| previous + 1 < line.number) {
                output.push_str(&format!("{indent} {}\n", gray("┆")));
            }

            previous = Some(line.number);
            let text = line_text(source, line.number).replace('\t', TAB_REPLACEMENT);
            let number = gray(&format!("{:>margin$} │", line.number + 1));
            output.push_str(format!("{number} {text}").trim_end());
            output.push('\n');

            for row in mark_rows(&line.marks, options) {
                output.push_str(&format!("{indent} {} {row}\n", gray("·")));
            }
        }
    }

    margin
}

fn marked_lines<'diagnostic>(
    diagnostic: &'diagnostic Diagnostic,
    file: FileId,
    source: &SourceFile,
) -> Vec<MarkedLine<'diagnostic>> {
    let primary = std::iter::once((&diagnostic.primary, Color::Red));
    let secondary = diagnostic
        .secondary
        .iter()
        .map(|label| (label, Color::Blue));
    let mut lines: Vec<MarkedLine<'_>> = Vec::new();
    for (label, color) in primary.chain(secondary) {
        if label.span.file != file {
            continue;
        }

        let start = source.line_index.line_column(label.span.start);
        let end = source.line_index.line_column(label.span.end);
        let text = line_text(source, start.line);
        let last = if end.line == start.line {
            end.column as usize
        } else {
            text.len()
        };

        let first = (start.column as usize).min(text.len());
        let before = width(&text[..first]);
        let marked = width(&text[first..last.clamp(first, text.len())]);
        let mark = Mark {
            start: before,
            end: before + marked.max(1),
            message: &label.message,
            color,
        };

        match lines.iter_mut().find(|line| line.number == start.line) {
            Some(line) => line.marks.push(mark),
            None => lines.push(MarkedLine {
                number: start.line,
                marks: vec![mark],
            }),
        }
    }

    lines.sort_by_key(|line| line.number);

    for line in &mut lines {
        line.marks.sort_by_key(|mark| (mark.middle(), mark.start));
    }

    lines
}

fn line_text(source: &SourceFile, line: u32) -> &str {
    source.text.lines().nth(line as usize).unwrap_or("")
}

/// The rows below a source line: the underlines, then one row per message, rightmost first.
fn mark_rows(marks: &[Mark<'_>], options: RenderOptions) -> Vec<String> {
    let mut underline = Row::default();
    let mut longest_first: Vec<&Mark<'_>> = marks.iter().collect();
    longest_first.sort_by_key(|mark| std::cmp::Reverse(mark.end - mark.start));

    for mark in longest_first {
        for column in mark.start..mark.end {
            underline.put(column, '─', mark.color);
        }
    }

    for mark in marks.iter().filter(|mark| !mark.message.is_empty()) {
        underline.put(mark.middle(), '┬', mark.color);
    }

    let mut rows = vec![underline.text(options)];
    for (index, mark) in marks.iter().enumerate().rev() {
        for (line, message) in mark.message.lines().enumerate() {
            let mut row = Row::default();
            for open in &marks[..index] {
                if !open.message.is_empty() {
                    row.put(open.middle(), '│', open.color);
                }
            }

            let is_first = line == 0;
            row.put(mark.middle(), if is_first { '╰' } else { ' ' }, mark.color);

            row.put(
                mark.middle() + 1,
                if is_first { '─' } else { ' ' },
                mark.color,
            );

            rows.push(format!("{} {message}", row.text(options)));
        }
    }

    rows
}

/// One terminal line that is assembled piece by piece.
#[derive(Default)]
struct Row {
    cells: Vec<Option<(char, Color)>>,
}

impl Row {
    fn put(&mut self, column: usize, symbol: char, color: Color) {
        if self.cells.len() <= column {
            self.cells.resize(column + 1, None);
        }

        self.cells[column] = Some((symbol, color));
    }

    fn text(&self, options: RenderOptions) -> String {
        self.cells
            .iter()
            .map(|cell| match cell {
                Some((symbol, color)) => options.paint(*color, &symbol.to_string()),
                None => " ".to_string(),
            })
            .collect()
    }
}

/// The number of terminal columns of `text`.
fn width(text: &str) -> usize {
    text.chars()
        .map(|character| match u32::from(character) {
            0x09 => TAB_REPLACEMENT.len(),
            // Combining characters, which take no column.
            0x300..=0x36f | 0x200b..=0x200f | 0xfe00..=0xfe0f => 0,
            // East Asian wide characters and most emoji.
            0x1100..=0x115f
            | 0x2e80..=0xa4cf
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe30..=0xfe6f
            | 0xff00..=0xff60
            | 0x1f300..=0x1f64f
            | 0x1f680..=0x1f6ff
            | 0x1f900..=0x1f9ff
            | 0x20000..=0x3fffd => 2,
            _ => 1,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::codes;
    use crate::source::Span;

    fn sample() -> (SourceMap, Diagnostic) {
        let mut source_map = SourceMap::new();
        let file = source_map
            .add_file(
                "main.duck",
                "fn main() {\n    let count: Int = \"three\";\n}\n",
            )
            .unwrap();
        let diagnostic = Diagnostic::error(
            codes::MISMATCHED_TYPES,
            "mismatched types",
            Label::new(Span::new(file, 33, 40), "this is a String"),
        )
        .with_secondary(Span::new(file, 27, 30), "expected because of this")
        .with_help("use `parse_int` to convert the text");
        (source_map, diagnostic)
    }

    #[test]
    fn an_unknown_name_is_shown_once() {
        let (source_map, sample) = sample();
        let file = sample.primary.span.file;
        let unknown = |start| {
            let label = Label::new(Span::new(file, start, start + 2), "not found");
            Diagnostic::error(codes::UNKNOWN_NAME, "cannot find `it`", label)
        };

        let diagnostics = [unknown(0), sample, unknown(16), unknown(20)];
        let report = render_report(&diagnostics, &source_map, RenderOptions { colors: false });
        assert_eq!(report.matches("cannot find `it`").count(), 1, "{report}");

        assert!(
            report.contains("the same at 2 more places in this file"),
            "{report}"
        );
    }

    #[test]
    fn only_what_is_marked_is_shown_once() {
        let (source_map, mut sample) = sample();
        let options = RenderOptions { colors: false };
        let count = |diagnostic: &Diagnostic| {
            let twice = [diagnostic.clone(), diagnostic.clone()];
            let report = render_report(&twice, &source_map, options);
            report.matches("Error: mismatched types").count()
        };

        assert_eq!(count(&sample), 2);
        sample.is_shown_once = true;
        assert_eq!(count(&sample), 1);
    }

    #[test]
    fn short_form_has_one_based_position_and_code() {
        let (source_map, diagnostic) = sample();

        assert_eq!(
            render_short(&diagnostic, &source_map),
            "main.duck:2:22: error[E0201]: mismatched types"
        );
    }

    #[test]
    fn report_without_colors_contains_all_parts() {
        let (source_map, diagnostic) = sample();

        let report = render_report(&[diagnostic], &source_map, RenderOptions { colors: false });

        assert!(
            report.contains("[E0201] Error: mismatched types"),
            "{report}"
        );

        assert!(report.contains("main.duck:2:22"), "{report}");
        assert!(report.contains("this is a String"), "{report}");
        assert!(report.contains("expected because of this"), "{report}");

        assert!(
            report.contains("Help: use `parse_int` to convert the text"),
            "{report}"
        );

        assert!(
            !report.contains('\u{1b}'),
            "no escape codes expected: {report:?}"
        );
    }

    #[test]
    fn labels_on_one_line_hang_below_each_other() {
        let mut source_map = SourceMap::new();
        let text = "fn main() {\n\tlet größe: Int = \"drei\";\n\n\n}\n";
        let file = source_map.add_file("main.duck", text).unwrap();
        let place = |part: &str| {
            let start = text.find(part).unwrap();
            Span::new(file, start as u32, (start + part.len()) as u32)
        };

        let label = Label::new(place("\"drei\""), "this is a String");
        let diagnostic = Diagnostic::error(codes::MISMATCHED_TYPES, "mismatched types", label)
            .with_secondary(place("Int"), "expected because of this")
            .with_secondary(
                Span::new(file, text.len() as u32 - 2, text.len() as u32),
                "the end",
            );

        let report = render_report(&[diagnostic], &source_map, RenderOptions { colors: false });

        let expected = "\
[E0201] Error: mismatched types
   ╭─[ main.duck:2:21 ]
   │
 2 │     let größe: Int = \"drei\";
   ·                ─┬─   ──┬───
   ·                 │      ╰─ this is a String
   ·                 ╰─ expected because of this
   ┆
 5 │ }
   · ┬
   · ╰─ the end
───╯
";
        assert_eq!(report, expected, "\n{report}");
    }
}
