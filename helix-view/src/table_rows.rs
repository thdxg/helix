//! The rows drawn below table rows whose cells are wrapped by the markdown preview, see
//! [`helix_core::conceal::TableRowLines`]. This reserves them; a decoration in the UI
//! draws them.

use helix_core::conceal::TableRowLines;
use helix_core::text_annotations::LineAnnotation;
use helix_core::Position;

/// Reserves the rows of [`TableRowLines`] below their lines.
pub struct TableRows<'a> {
    rows: &'a [TableRowLines],
}

impl<'a> TableRows<'a> {
    /// `rows` must be sorted by line.
    pub fn new(rows: &'a [TableRowLines]) -> Self {
        Self { rows }
    }
}

impl LineAnnotation for TableRows<'_> {
    fn insert_virtual_lines(
        &mut self,
        line_end_char_idx: usize,
        _line_end_visual_pos: Position,
        doc_line: usize,
    ) -> Position {
        // Only the end of the row's own line gets rows (not the end of a fold that ends
        // where it starts).
        let rows = self
            .rows
            .binary_search_by_key(&doc_line, |rows| rows.line)
            .ok()
            .map(|idx| &self.rows[idx])
            .filter(|rows| rows.next_line_start == line_end_char_idx)
            .map_or(0, |rows| rows.rows.len());
        Position::new(rows, 0)
    }
}
