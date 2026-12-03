use helix_core::conceal::TableRowLines;
use helix_core::doc_formatter::FormattedGrapheme;
use helix_core::Position;
use helix_view::graphics::Style;

use crate::ui::document::{LinePos, TextRenderer};
use crate::ui::text_decorations::Decoration;

/// Draws the rows below table rows whose cells are wrapped (see
/// [`helix_core::conceal::TableRowLines`]) into the rows reserved by
/// [`helix_view::table_rows::TableRows`].
///
/// Must be the first decoration that draws virtual lines, matching the annotation being the
/// first that reserves them.
pub struct TableRows<'a> {
    rows: &'a [TableRowLines],
    /// The style of each char the text takes its highlight from, sorted by char.
    styles: Vec<(usize, Style)>,
    /// The next row whose line ending has not been passed.
    next: usize,
    /// The row whose line ending was just drawn: its rows go in the virtual lines next.
    pending: Option<usize>,
}

impl<'a> TableRows<'a> {
    /// `styles` gives the style of the chars returned by [`Self::chars`].
    pub fn new(rows: &'a [TableRowLines], styles: Vec<(usize, Style)>) -> Self {
        Self {
            rows,
            styles,
            next: 0,
            pending: None,
        }
    }

    /// The chars whose style the text is drawn with, sorted.
    pub fn chars(rows: &[TableRowLines]) -> Vec<usize> {
        let mut chars: Vec<usize> = rows
            .iter()
            .flat_map(|rows| rows.rows.iter().flatten())
            .map(|cell| cell.char_idx)
            .collect();
        chars.sort_unstable();
        chars.dedup();
        chars
    }

    fn next_anchor(&self) -> usize {
        self.rows
            .get(self.next)
            .map_or(usize::MAX, |rows| rows.line_end)
    }

    fn style(&self, char_idx: usize) -> Style {
        self.styles
            .binary_search_by_key(&char_idx, |&(char_idx, _)| char_idx)
            .map_or(Style::default(), |idx| self.styles[idx].1)
    }
}

impl Decoration for TableRows<'_> {
    fn reset_pos(&mut self, pos: usize) -> usize {
        self.pending = None;
        self.next = self.rows.partition_point(|rows| rows.line_end < pos);
        self.next_anchor()
    }

    fn decorate_grapheme(
        &mut self,
        _renderer: &mut TextRenderer,
        grapheme: &FormattedGrapheme,
    ) -> usize {
        if self
            .rows
            .get(self.next)
            .is_some_and(|rows| rows.line_end == grapheme.char_idx)
        {
            self.pending = Some(self.next);
            self.next += 1;
        }
        self.next_anchor()
    }

    fn render_virt_lines(
        &mut self,
        renderer: &mut TextRenderer,
        pos: LinePos,
        virt_off: Position,
    ) -> Position {
        let Some(rows) = self.pending.take().map(|idx| &self.rows[idx]) else {
            return Position::new(0, 0);
        };
        let first_row = pos.visual_line as usize + virt_off.row;
        for (idx, cells) in rows.rows.iter().enumerate() {
            let Ok(row) = u16::try_from(first_row + idx) else {
                break;
            };
            for cell in cells {
                let Some(col) = u16::try_from(cell.col)
                    .ok()
                    .filter(|&col| col < renderer.viewport.width)
                else {
                    continue;
                };
                let width = (renderer.viewport.width - col) as usize;
                renderer.set_stringn(
                    renderer.viewport.x + col,
                    row,
                    &cell.text,
                    width,
                    self.style(cell.char_idx),
                );
            }
        }
        Position::new(rows.rows.len(), 0)
    }
}
