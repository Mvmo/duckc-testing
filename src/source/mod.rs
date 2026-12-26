//! The text of a program: its files and the positions in them. The names in it are in [`symbols`].

mod symbols;

use std::fmt;
use std::ops::Range;
use std::path::{Path, PathBuf};

pub use symbols::{Symbol, Symbols};

use crate::collections::IndexVec;

// Spans

/// A byte range in one source file.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Span {
    pub file: FileId,
    /// Inclusive.
    pub start: u32,
    /// Exclusive.
    pub end: u32,
}

impl Span {
    pub fn new(file: FileId, start: u32, end: u32) -> Self {
        if start > end {
            bug!("span start {start} lies after its end {end}");
        }

        Self { file, start, end }
    }

    /// A zero-width span, for messages like "expected `;` here".
    pub fn empty_at(file: FileId, offset: u32) -> Self {
        Self::new(file, offset, offset)
    }

    /// The smallest span that contains both.
    pub fn cover(self, other: Span) -> Span {
        if self.file != other.file {
            bug!("cannot cover spans from different files: {self:?} and {other:?}");
        }

        Span::new(
            self.file,
            self.start.min(other.start),
            self.end.max(other.end),
        )
    }

    /// Whether a cursor at `offset` touches this span. The end is inclusive, because a cursor right after an identifier still refers to it.
    pub fn touches_offset(self, offset: u32) -> bool {
        self.start <= offset && offset <= self.end
    }

    pub fn contains(self, other: Span) -> bool {
        self.file == other.file && self.start <= other.start && other.end <= self.end
    }

    pub fn byte_range(self) -> Range<usize> {
        self.start as usize..self.end as usize
    }
}

// Files

define_index! {
    /// Identifies a file in the [`SourceMap`].
    pub struct FileId;
}

#[derive(Clone, Debug)]
pub struct SourceFile {
    pub path: PathBuf,
    pub text: String,
    pub line_index: LineIndex,
}

/// Spans use `u32` offsets, so a source file may not exceed `u32::MAX` bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceTooLarge {
    pub path: PathBuf,
    pub byte_length: usize,
}

impl fmt::Display for SourceTooLarge {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} is too large ({} bytes, at most {} supported)",
            self.path.display(),
            self.byte_length,
            u32::MAX
        )
    }
}

impl std::error::Error for SourceTooLarge {}

#[derive(Clone, Debug, Default)]
pub struct SourceMap {
    files: IndexVec<FileId, SourceFile>,
}

impl SourceMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_file(
        &mut self,
        path: impl Into<PathBuf>,
        text: impl Into<String>,
    ) -> Result<FileId, SourceTooLarge> {
        let (path, text) = (path.into(), text.into());
        if u32::try_from(text.len()).is_err() {
            return Err(SourceTooLarge {
                byte_length: text.len(),
                path,
            });
        }

        Ok(self.files.push(SourceFile {
            line_index: LineIndex::new(&text),
            path,
            text,
        }))
    }

    pub fn file(&self, file: FileId) -> &SourceFile {
        &self.files[file]
    }

    pub fn find_file_by_path(&self, path: &Path) -> Option<FileId> {
        self.files
            .iter_enumerated()
            .find(|(_, source_file)| source_file.path == path)
            .map(|(file_id, _)| file_id)
    }

    pub fn files(&self) -> impl Iterator<Item = (FileId, &SourceFile)> {
        self.files.iter_enumerated()
    }

    pub fn snippet(&self, span: Span) -> &str {
        let text = &self.file(span.file).text;
        match text.get(span.byte_range()) {
            Some(snippet) => snippet,
            None => bug!("span {span:?} is out of bounds or not on a char boundary"),
        }
    }

    pub fn start_position(&self, span: Span) -> LineColumn {
        self.file(span.file).line_index.line_column(span.start)
    }

    /// `path:line:column`, for messages.
    pub fn describe_start(&self, span: Span) -> String {
        let path = self.file(span.file).path.display();
        let position = self.start_position(span);
        format!("{path}:{}:{}", position.line + 1, position.column + 1)
    }
}

/// Zero-based line and zero-based byte column. Display code adds one to both.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LineColumn {
    pub line: u32,
    pub column: u32,
}

#[derive(Clone, Debug)]
pub struct LineIndex {
    /// Byte offset of each line start. Never empty.
    line_starts: Vec<u32>,
    text_length: u32,
}

impl LineIndex {
    /// `text` must fit into `u32` offsets, which [`SourceMap`] checks.
    pub fn new(text: &str) -> Self {
        let mut line_starts = vec![0];
        for (offset, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                line_starts.push(to_offset(offset + 1));
            }
        }

        Self {
            line_starts,
            text_length: to_offset(text.len()),
        }
    }

    /// Offsets past the end are clamped.
    pub fn line_column(&self, offset: u32) -> LineColumn {
        let clamped_offset = offset.min(self.text_length);
        let line = match self.line_starts.binary_search(&clamped_offset) {
            Ok(exact_line) => exact_line,
            Err(next_line) => next_line - 1,
        };

        LineColumn {
            line: to_offset(line),
            column: clamped_offset - self.line_starts[line],
        }
    }

    /// The byte offset of `position`, or `None` if the line does not exist.
    /// Does not check columns past the end of the line, so callers with editor input have to clamp them.
    pub fn offset(&self, position: LineColumn) -> Option<u32> {
        let line_start = self.line_starts.get(position.line as usize)?;
        Some(line_start + position.column)
    }
}

fn to_offset(value: usize) -> u32 {
    match u32::try_from(value) {
        Ok(offset) => offset,
        Err(_) => {
            bug!("offset {value} does not fit into u32; SourceMap should reject such files")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collections::TypedIndex;

    fn file() -> FileId {
        FileId::from_index(0)
    }

    #[test]
    fn cover_spans_both_inputs_in_any_order() {
        let left = Span::new(file(), 2, 5);
        let right = Span::new(file(), 8, 10);

        assert_eq!(left.cover(right), Span::new(file(), 2, 10));
        assert_eq!(right.cover(left), Span::new(file(), 2, 10));
    }

    #[test]
    fn touches_offset_includes_the_end() {
        let span = Span::new(file(), 4, 7);

        assert!(!span.touches_offset(3));
        assert!(span.touches_offset(4));
        assert!(span.touches_offset(7));
        assert!(!span.touches_offset(8));
    }

    #[test]
    #[should_panic(expected = "internal compiler error")]
    fn inverted_span_is_a_compiler_bug() {
        Span::new(file(), 5, 4);
    }

    #[test]
    fn snippet_and_position_of_a_span() {
        let mut source_map = SourceMap::new();
        let file = source_map
            .add_file("main.duck", "fn main() {\n    run();\n}\n")
            .unwrap();
        let call = Span::new(file, 16, 21);

        assert_eq!(source_map.snippet(call), "run()");

        assert_eq!(
            source_map.start_position(call),
            LineColumn { line: 1, column: 4 }
        );

        assert_eq!(
            source_map.find_file_by_path(Path::new("main.duck")),
            Some(file)
        );
    }

    const HELLO_PROGRAM: &str = "fn main() {\n    println(\"hi\");\n}\n";

    #[test]
    fn maps_offsets_to_lines_and_columns() {
        let index = LineIndex::new(HELLO_PROGRAM);

        assert_eq!(index.line_column(0), LineColumn { line: 0, column: 0 });
        assert_eq!(index.line_column(16), LineColumn { line: 1, column: 4 });
        assert_eq!(index.line_column(31), LineColumn { line: 2, column: 0 });
    }

    #[test]
    fn newline_belongs_to_the_line_it_ends() {
        let index = LineIndex::new(HELLO_PROGRAM);

        assert_eq!(
            index.line_column(11),
            LineColumn {
                line: 0,
                column: 11
            }
        );
    }

    #[test]
    fn offset_is_the_inverse_of_line_column() {
        let index = LineIndex::new(HELLO_PROGRAM);

        for offset in 0..HELLO_PROGRAM.len() as u32 {
            assert_eq!(index.offset(index.line_column(offset)), Some(offset));
        }
    }

    #[test]
    fn handles_empty_text_and_trailing_line() {
        let empty = LineIndex::new("");
        assert_eq!(empty.line_column(0), LineColumn { line: 0, column: 0 });

        let index = LineIndex::new(HELLO_PROGRAM);
        assert_eq!(index.line_column(999), LineColumn { line: 3, column: 0 });
        assert_eq!(index.offset(LineColumn { line: 9, column: 0 }), None);
    }
}
