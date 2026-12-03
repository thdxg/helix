//! Hiding markup ("conceal").
//!
//! Markup languages such as markdown spell their formatting out in the text: `**bold**`,
//! `# Heading`, `[text](url)`. With `editor.markdown-preview` on, the markers are hidden while the
//! text they mark keeps its highlight, so a document reads like a rendered preview. Lines
//! that hold a cursor (or any part of a selection) are shown as they are in the file, so the
//! source is always visible where it is being edited, and the rest of the document is
//! concealed.
//!
//! What to hide is decided per language by a `conceal.scm` query, see
//! [`crate::syntax::ConcealQuery`]. The hidden ranges become [`Conceal`] annotations that the
//! [`crate::doc_formatter`] collapses into zero width (or a replacement glyph), so that
//! rendering, scrolling and cursor movement all agree on the layout.

use std::borrow::Cow;
use std::ops::Range;

use helix_stdx::rope::RopeSliceExt;
use tree_house::tree_sitter::Node;

use crate::graphemes::grapheme_width;
use crate::line_ending::line_end_char_index;
use crate::syntax::{Loader, QueryIterEvent};
use crate::text_annotations::{Conceal, LineWrap, LineWrapKind};
use crate::{RopeSlice, Syntax, Tendril};

/// Computes the hidden text of the document `lines` (end exclusive).
///
/// `revealed` decides, per document line, whether the line is shown as it is in the file
/// instead of concealed. Ranges that would span a line break are never hidden. The result is
/// sorted and non-overlapping, as [`crate::text_annotations::TextAnnotations::add_conceals`]
/// requires.
///
/// Tables (`@conceal.table`) have their columns lined up: the cells of a column are padded
/// to the widest one as it is displayed, after its own markup is hidden. See
/// [`table_conceals`].
pub fn conceal_ranges(
    syntax: &Syntax,
    text: RopeSlice,
    loader: &Loader,
    lines: Range<usize>,
    revealed: impl Fn(usize) -> bool,
) -> Vec<Conceal> {
    conceal(syntax, text, loader, lines, None, revealed).conceals
}

/// An image referenced by the document (`@conceal.image`), such as markdown's
/// `![alt](path)`: drawn below its line while the document is concealed, whether or not its
/// line is revealed, so the text below does not jump as the cursor passes over it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcealImage {
    /// The document line the image is drawn below.
    pub line: usize,
    /// Where the path starts (a char index); images on one line are drawn in this order.
    pub start: usize,
    /// The path as written in the document.
    pub path: String,
}

/// What [`conceal`] hides and draws.
#[derive(Debug, Default)]
pub struct Concealed {
    /// See [`conceal_ranges`].
    pub conceals: Vec<Conceal>,
    /// The images on the lines, in document order.
    pub images: Vec<ConcealImage>,
    /// How the lines are soft-wrapped, sorted by line: concealed table rows are never
    /// wrapped, and the wrapped rows of list items and block quotes line up below their text
    /// (`@conceal.indent`).
    pub wraps: Vec<LineWrap>,
    /// The rows drawn below table rows whose cells are wrapped, sorted by line.
    pub table_rows: Vec<TableRowLines>,
}

/// The rows drawn below a table row whose cells are wrapped to fit the view: the rest of
/// each cell's text, below its first line, and the bars between the cells. See
/// [`table_conceals`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableRowLines {
    /// The document line of the table row.
    pub line: usize,
    /// The char index of the end of the line (its line break).
    pub line_end: usize,
    /// The char index the next line starts at.
    pub next_line_start: usize,
    /// The rows, top to bottom.
    pub rows: Vec<Vec<VirtualCell>>,
}

/// Text drawn in a [`TableRowLines`] row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualCell {
    /// The display column the text starts at, counted from the start of the text area.
    pub col: usize,
    pub text: Tendril,
    /// The char of the document whose highlight the text is drawn with: the text itself,
    /// or the hidden text it stands in for.
    pub char_idx: usize,
}

/// What [`query_conceals`] found.
struct QueryMatches<'tree> {
    /// Sorted and non-overlapping.
    conceals: Vec<Conceal>,
    /// The tables (`@conceal.table`).
    tables: Vec<Node<'tree>>,
    /// Where `@conceal.indent` nodes end (char indices), unsorted, on revealed lines too.
    indents: Vec<usize>,
    /// Where the conceals whose replacement is repeated on wrapped rows start.
    repeats: Vec<usize>,
}

/// [`conceal_ranges`], along with the images (`@conceal.image`) on the lines.
///
/// `width` is how many columns a line can take before it is soft-wrapped, `None` without
/// soft-wrap: a table wider than that has its cells wrapped, see [`table_conceals`].
pub fn conceal(
    syntax: &Syntax,
    text: RopeSlice,
    loader: &Loader,
    lines: Range<usize>,
    width: Option<usize>,
    revealed: impl Fn(usize) -> bool,
) -> Concealed {
    let len_lines = text.len_lines();
    let lines = lines.start.min(len_lines)..lines.end.min(len_lines);
    if lines.is_empty() {
        return Concealed::default();
    }

    let mut images = Vec::new();
    let QueryMatches {
        mut conceals,
        tables,
        indents,
        repeats,
    } = query_conceals(
        syntax,
        text,
        loader,
        lines.clone(),
        &revealed,
        Some(&mut images),
    );
    let mut table_extra = Vec::new();
    let mut table_lines = Vec::new();
    let mut table_rows = Vec::new();
    for table in tables {
        table_conceals(
            syntax,
            text,
            loader,
            table,
            &lines,
            width,
            &revealed,
            &mut conceals,
            &mut table_extra,
            &mut table_lines,
            &mut table_rows,
        );
    }
    // Conceals swallowed by the hidden rest of a wrapped cell were emptied.
    conceals.retain(|conceal| conceal.start < conceal.end);
    conceals.extend(table_extra);
    sort_and_dedup(&mut conceals);
    table_rows.sort_unstable_by_key(|rows: &TableRowLines| rows.line);
    images.sort_unstable_by_key(|image| image.start);
    images.dedup_by_key(|image| image.start);
    let wraps = line_wraps(text, &conceals, table_lines, indents, &repeats);
    Concealed {
        conceals,
        images,
        wraps,
        table_rows,
    }
}

/// The [`LineWrap`]s of `table_lines` (never wrapped) and of the lines with `indents`.
fn line_wraps(
    text: RopeSlice,
    conceals: &[Conceal],
    table_lines: Vec<usize>,
    mut indents: Vec<usize>,
    repeats: &[usize],
) -> Vec<LineWrap> {
    let line_range = |line: usize| text.line_to_char(line)..line_end_char_index(&text, line);
    let mut wraps: Vec<LineWrap> = table_lines
        .into_iter()
        .map(|line| LineWrap {
            range: line_range(line),
            kind: LineWrapKind::Never,
        })
        .collect();

    // Wrapped rows start below the text after the last indent node of the line, with the
    // repeated conceals (block quote bars) before it drawn again and the rest blank.
    indents.sort_unstable();
    indents.dedup();
    let mut idx = 0;
    while idx < indents.len() {
        let line = text.char_to_line(indents[idx]);
        let range = line_range(line);
        while indents.get(idx + 1).is_some_and(|&end| end <= range.end) {
            idx += 1;
        }
        let mut end = indents[idx].min(range.end);
        idx += 1;
        if wraps.iter().any(|wrap| wrap.range == range) {
            continue;
        }
        while end < range.end && text.char(end) == ' ' {
            end += 1;
        }
        if let Some(prefix) = wrap_prefix(text, range.start..end, conceals, repeats) {
            wraps.push(LineWrap {
                range,
                kind: LineWrapKind::Prefix(prefix.into()),
            });
        }
    }
    wraps.sort_unstable_by_key(|wrap| wrap.range.start);
    wraps
}

/// The text `range` is displayed as with `conceals` applied, with everything but the
/// replacements of `repeats` blanked out. `None` if there is nothing to it, or a tab whose
/// width depends on where it is drawn.
fn wrap_prefix(
    text: RopeSlice,
    range: Range<usize>,
    conceals: &[Conceal],
    repeats: &[usize],
) -> Option<String> {
    let mut idx = conceals.partition_point(|conceal| conceal.start < range.start);
    let mut pos = range.start;
    let mut prefix = String::new();
    let blank = |prefix: &mut String, width: usize| prefix.extend(std::iter::repeat_n(' ', width));
    for grapheme in text.slice(range.clone()).graphemes() {
        let len = grapheme.len_chars();
        if let Some(conceal) = conceals.get(idx).filter(|conceal| conceal.start == pos) {
            if repeats.contains(&pos) {
                prefix.push_str(&conceal.replacement);
            } else {
                blank(&mut prefix, str_width(&conceal.replacement));
            }
            idx += 1;
        } else if conceals
            .get(idx.wrapping_sub(1))
            .is_some_and(|conceal| conceal.start <= pos && pos < conceal.end)
        {
            // hidden
        } else if grapheme == "\t" {
            return None;
        } else {
            blank(&mut prefix, grapheme_width(&Cow::from(grapheme)));
        }
        pos += len;
    }
    (!prefix.is_empty()).then_some(prefix)
}

/// Runs the conceal query over `lines`: the hidden ranges, sorted and non-overlapping, and
/// the tables (`@conceal.table`) that intersect the lines.
fn query_conceals<'tree>(
    syntax: &'tree Syntax,
    text: RopeSlice<'tree>,
    loader: &'tree Loader,
    lines: Range<usize>,
    revealed: &dyn Fn(usize) -> bool,
    mut images: Option<&mut Vec<ConcealImage>>,
) -> QueryMatches<'tree> {
    let len_lines = text.len_lines();
    let start_byte = text.line_to_byte(lines.start) as u32;
    let end_byte = if lines.end >= len_lines {
        text.len_bytes()
    } else {
        text.line_to_byte(lines.end)
    } as u32;

    let mut conceals = Vec::new();
    let mut tables: Vec<Node<'tree>> = Vec::new();
    let mut indents = Vec::new();
    let mut repeats = Vec::new();
    let mut iter = syntax.query_iter::<_, (), _>(
        text,
        |lang| loader.conceal_query(lang).map(|query| &query.query),
        start_byte..end_byte,
    );
    while let Some(event) = iter.next() {
        let QueryIterEvent::Match(mat) = event else {
            continue;
        };
        let Some(query) = loader.conceal_query(iter.current_language()) else {
            continue;
        };
        if query.is_table(mat.capture) {
            if !tables.contains(&mat.node) {
                tables.push(mat.node.clone());
            }
            continue;
        }
        if query.is_image(mat.capture) {
            if let Some(images) = images.as_deref_mut() {
                let start = text.byte_to_char(mat.node.start_byte() as usize);
                let end = text.byte_to_char(mat.node.end_byte() as usize);
                images.push(ConcealImage {
                    line: text.char_to_line(start),
                    start,
                    path: text.slice(start..end).to_string(),
                });
            }
            continue;
        }
        if query.is_indent(mat.capture) {
            let end = text.byte_to_char(mat.node.end_byte() as usize);
            let line = text.char_to_line(end.saturating_sub(1));
            if lines.contains(&line) {
                indents.push(end);
            }
            continue;
        }
        if !query.is_conceal(mat.capture) {
            continue;
        }

        let mut start = text.byte_to_char(mat.node.start_byte() as usize);
        let mut end = text.byte_to_char(mat.node.end_byte() as usize);
        if query.trims_whitespace(mat.pattern) {
            while start < end && text.char(start).is_whitespace() {
                start += 1;
            }
            while end > start && text.char(end - 1).is_whitespace() {
                end -= 1;
            }
        }
        if query.hides_trailing_whitespace(mat.pattern) {
            while end < text.len_chars() && matches!(text.char(end), ' ' | '\t') {
                end += 1;
            }
        }
        if start >= end {
            continue;
        }

        let line = text.char_to_line(start);
        // Hiding a line break would merge two lines into one row.
        if end > line_end_char_index(&text, line) || revealed(line) {
            continue;
        }
        if query.repeats(mat.pattern) {
            repeats.push(start);
        }
        conceals.push(Conceal::new(start, end, query.replacement(mat.pattern)));
    }
    drop(iter);

    sort_and_dedup(&mut conceals);
    QueryMatches {
        conceals,
        tables,
        indents,
        repeats,
    }
}

/// Injected layers are visited after their parent, so matches are not in document order.
/// Of overlapping ranges only the first is kept.
fn sort_and_dedup(conceals: &mut Vec<Conceal>) {
    conceals.sort_unstable_by_key(|conceal| (conceal.start, conceal.end));
    let mut last_end = 0;
    conceals.retain(|conceal| {
        let keep = conceal.start >= last_end;
        if keep {
            last_end = conceal.end;
        }
        keep
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

/// One row of a table: the char positions of its `|` separators and its cells, the text
/// between them. A cell before the first or after the last separator only counts when it is
/// not blank, so `| a | b |` and `a | b` both have two cells.
struct TableRow {
    line: usize,
    delimiter: bool,
    pipes: Vec<usize>,
    cells: Vec<TableCell>,
}

struct TableCell {
    range: Range<usize>,
    /// Index into [`TableRow::pipes`] of the separator before the cell.
    prev_pipe: Option<usize>,
}

impl TableRow {
    fn new(node: &Node, text: RopeSlice) -> Self {
        let char_at = |byte: u32| text.byte_to_char(byte as usize);
        let start = char_at(node.start_byte());
        let end = char_at(node.end_byte());
        let pipes: Vec<usize> = node
            .children()
            .filter(|child| !child.is_named() && child.kind() == "|")
            .map(|child| char_at(child.start_byte()))
            .collect();

        let is_blank = |range: &Range<usize>| {
            text.slice(range.clone())
                .chars()
                .all(|ch| ch.is_whitespace())
        };
        let mut cells = Vec::new();
        let mut cell_start = start;
        for (idx, &pipe) in pipes.iter().enumerate() {
            let range = cell_start..pipe;
            if idx > 0 || !is_blank(&range) {
                cells.push(TableCell {
                    range,
                    prev_pipe: idx.checked_sub(1),
                });
            }
            cell_start = pipe + 1;
        }
        let range = cell_start..end.max(cell_start);
        if !is_blank(&range) {
            cells.push(TableCell {
                range,
                prev_pipe: pipes.len().checked_sub(1),
            });
        }

        Self {
            line: text.char_to_line(start),
            delimiter: node.kind() == "pipe_table_delimiter_row",
            pipes,
            cells,
        }
    }
}

/// One display unit of text: a grapheme, or the replacement of a conceal.
#[derive(Debug)]
struct Unit {
    text: String,
    width: usize,
    /// The document chars it is (or stands in for).
    range: Range<usize>,
    space: bool,
}

/// The display units of `range` with `conceals` (sorted) applied.
fn display_units(text: RopeSlice, range: Range<usize>, conceals: &[Conceal]) -> Vec<Unit> {
    let mut idx = conceals.partition_point(|conceal| conceal.start < range.start);
    let mut pos = range.start;
    let mut hidden_until = range.start;
    let mut units = Vec::new();
    for grapheme in text.slice(range.clone()).graphemes() {
        let len = grapheme.len_chars();
        if let Some(conceal) = conceals.get(idx).filter(|conceal| conceal.start == pos) {
            idx += 1;
            hidden_until = conceal.end;
            if !conceal.replacement.is_empty() {
                units.push(Unit {
                    text: conceal.replacement.to_string(),
                    width: str_width(&conceal.replacement),
                    range: conceal.start..conceal.end.min(range.end),
                    space: conceal.replacement.chars().all(char::is_whitespace),
                });
            }
        } else if pos >= hidden_until {
            let grapheme = Cow::from(grapheme);
            units.push(Unit {
                width: grapheme_width(&grapheme),
                space: grapheme.chars().all(char::is_whitespace),
                text: grapheme.into_owned(),
                range: pos..pos + len,
            });
        }
        pos += len;
    }
    units
}

/// Word-wraps `units` into lines of at most `width` columns: the ranges of the units on
/// each line, without the spaces at either end. A word wider than a line is broken up.
fn wrap_units(units: &[Unit], width: usize) -> Vec<Range<usize>> {
    let width = width.max(1);
    let mut lines = Vec::new();
    // The units of the line being filled and their width.
    let mut line: Option<(Range<usize>, usize)> = None;
    let mut i = 0;
    while i < units.len() {
        if units[i].space {
            i += 1;
            continue;
        }
        let mut end = i;
        let mut word_width = 0;
        while end < units.len() && !units[end].space {
            word_width += units[end].width;
            end += 1;
        }
        if let Some((range, line_width)) = line.take() {
            let gap: usize = units[range.end..i].iter().map(|unit| unit.width).sum();
            if line_width + gap + word_width <= width {
                line = Some((range.start..end, line_width + gap + word_width));
                i = end;
                continue;
            }
            lines.push(range);
        }
        if word_width <= width {
            line = Some((i..end, word_width));
            i = end;
            continue;
        }
        // Too wide for any line: as much of it as fits (at least one unit) on a line of
        // its own, and the rest is wrapped as a word of its own.
        let mut split = i;
        let mut split_width = 0;
        while split < end && (split == i || split_width + units[split].width <= width) {
            split_width += units[split].width;
            split += 1;
        }
        lines.push(i..split);
        i = split;
    }
    if let Some((range, _)) = line {
        lines.push(range);
    }
    lines
}

/// The width of the units in `range`.
fn units_width(units: &[Unit], range: Range<usize>) -> usize {
    units[range].iter().map(|unit| unit.width).sum()
}

/// How the columns of a table are laid out to fit the view, see [`Table::wrap`].
struct WrapLayout {
    /// The width of the text of each column.
    columns: Vec<usize>,
}

/// A table whose cells may have to be wrapped to fit the view.
///
/// A wrapped table is laid out as `│ text │ text │`: one space either side of each cell's
/// text, which is wrapped at the width of its column. The first line of each cell is the
/// document text, padded by the conceals around it, and the rest of the cell is hidden and
/// drawn in rows below the line instead (see [`TableRowLines`]), since text can only be
/// displayed in document order.
struct Table<'a, 't> {
    text: RopeSlice<'t>,
    rows: &'a [TableRow],
    aligns: &'a [Align],
    /// The conceals of all rows, concealed.
    conceals: &'a [Conceal],
}

/// Columns are not narrowed below this, unless their text is narrower.
const MIN_COLUMN_WIDTH: usize = 4;

impl Table<'_, '_> {
    /// The display width of the text before the first `|` of `row`, such as indentation.
    fn indent(&self, row: &TableRow) -> usize {
        let line_start = self.text.line_to_char(row.line);
        let first_pipe = row.pipes.first().copied().unwrap_or(line_start);
        concealed_width(self.text, line_start..first_pipe, self.conceals)
    }

    /// The display width of the table when its cells are padded to `widths`, unwrapped.
    fn width(&self, widths: &[usize]) -> usize {
        let indent = self.rows.iter().map(|row| self.indent(row)).max();
        let pipes = self.rows.iter().map(|row| row.pipes.len()).max();
        indent.unwrap_or(0) + pipes.unwrap_or(0) + widths.iter().sum::<usize>()
    }

    /// The text of a cell, without the spaces around it.
    fn content(&self, cell: &TableCell) -> Range<usize> {
        let mut start = cell.range.start;
        let mut end = cell.range.end;
        while start < end && self.text.char(start).is_whitespace() {
            start += 1;
        }
        while end > start && self.text.char(end - 1).is_whitespace() {
            end -= 1;
        }
        start..end
    }

    /// Narrows the columns so that the table fits in `width` columns. `None` if it cannot be
    /// wrapped: a row without a `|` at either end or with a different number of cells, a
    /// row on the last line (there is no line break to draw rows below), or too many
    /// columns to fit even when narrowed.
    fn wrap(&self, width: usize) -> Option<WrapLayout> {
        let cols = self.rows.first()?.cells.len();
        let len_lines = self.text.len_lines();
        let wrappable = |row: &TableRow| {
            cols > 0
                && row.cells.len() == cols
                && row.pipes.len() == cols + 1
                && row.cells[0].prev_pipe == Some(0)
                && row.cells[cols - 1].range.end == row.pipes[cols]
                && row.line + 1 < len_lines
        };
        if !self.rows.iter().all(wrappable) {
            return None;
        }

        let mut natural = vec![0; cols];
        for row in self.rows.iter().filter(|row| !row.delimiter) {
            for (col, cell) in row.cells.iter().enumerate() {
                let units = display_units(self.text, self.content(cell), self.conceals);
                natural[col] = natural[col].max(units_width(&units, 0..units.len()));
            }
        }
        let indent = self.rows.iter().map(|row| self.indent(row)).max()?;
        // `│` and then ` text │` for each cell.
        let budget = width.checked_sub(indent + 1 + 3 * cols)?;
        let min: Vec<usize> = natural
            .iter()
            .map(|&width| width.clamp(1, MIN_COLUMN_WIDTH))
            .collect();
        if min.iter().sum::<usize>() > budget {
            return None;
        }

        // The widest cap on the column widths that fits, then the columns that were capped
        // share what is left over.
        let fitted = |cap: usize| -> Vec<usize> {
            natural
                .iter()
                .zip(&min)
                .map(|(&natural, &min)| natural.min(cap.max(min)))
                .collect()
        };
        let (mut low, mut high) = (0, natural.iter().copied().max().unwrap_or(0));
        while low < high {
            let mid = (low + high).div_ceil(2);
            if fitted(mid).iter().sum::<usize>() <= budget {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        let mut columns = fitted(low);
        let mut left = budget.saturating_sub(columns.iter().sum());
        for (column, &natural) in columns.iter_mut().zip(&natural) {
            if left == 0 {
                break;
            }
            let more = natural.saturating_sub(*column).min(left);
            *column += more;
            left -= more;
        }
        Some(WrapLayout { columns })
    }

    /// The padding before and after a line of `width` in a column of `column_width`.
    fn padding(&self, col: usize, width: usize, column_width: usize) -> (usize, usize) {
        let pad = column_width.saturating_sub(width);
        match self.aligns.get(col).copied().unwrap_or(Align::Left) {
            Align::Left => (0, pad),
            Align::Right => (pad, 0),
            Align::Center => (pad / 2, pad - pad / 2),
        }
    }

    /// The conceals of a row of a wrapped table, and the rows drawn below it.
    fn wrapped_row(
        &self,
        row: &TableRow,
        layout: &WrapLayout,
        conceals: &mut [Conceal],
        extra: &mut Vec<Conceal>,
        table_rows: &mut Vec<TableRowLines>,
    ) {
        let cols = layout.columns.len();
        if row.delimiter {
            for (cell, &width) in row.cells.iter().zip(&layout.columns) {
                extra.push(Conceal::new(
                    cell.range.start,
                    cell.range.end,
                    "─".repeat(width + 2),
                ));
            }
            for (idx, &pipe) in row.pipes.iter().enumerate() {
                let bar = match idx {
                    0 => "├",
                    idx if idx == cols => "┤",
                    _ => "┼",
                };
                extra.push(Conceal::new(pipe, pipe + 1, bar));
            }
            return;
        }

        // Where each `│` is drawn, and the text of each cell starts.
        let indent = self.indent(row);
        let mut bar_cols = Vec::with_capacity(cols + 1);
        let mut col = indent;
        for &width in &layout.columns {
            bar_cols.push(col);
            col += width + 3;
        }
        bar_cols.push(col);

        // Padding added before and after the `│`s.
        let mut before_pipe = vec![String::new(); cols + 1];
        let mut after_pipe = vec![String::new(); cols + 1];
        let mut rows: Vec<Vec<VirtualCell>> = Vec::new();
        for (idx, (cell, &width)) in row.cells.iter().zip(&layout.columns).enumerate() {
            let content = self.content(cell);
            let units = display_units(self.text, content.clone(), self.conceals);
            let lines = wrap_units(&units, width);
            let first = lines.first().cloned().unwrap_or(0..0);
            // The first line is the document text, the rest of the cell is hidden.
            let shown_end = units
                .get(first.end.wrapping_sub(1))
                .filter(|_| !first.is_empty())
                .map_or(content.start, |unit| unit.range.end);
            // Everything up to the end of the first line is displayed as it is.
            let shown_width = units_width(&units, 0..first.end);
            let (before, after) = self.padding(idx, shown_width, width);

            let leading = cell.range.start..content.start;
            let lead = " ".repeat(before + 1);
            if leading.is_empty() {
                after_pipe[idx].push_str(&lead);
            } else if !(before == 0 && self.text.slice(leading.clone()) == " ") {
                extra.push(Conceal::new(leading.start, leading.end, lead));
            }

            let rest = shown_end..cell.range.end;
            for conceal in conceals.iter_mut() {
                if rest.start <= conceal.start && conceal.end <= rest.end {
                    conceal.end = conceal.start;
                }
            }
            let trail = " ".repeat(after + 1);
            if rest.is_empty() {
                before_pipe[idx + 1].push_str(&trail);
            } else if !(after == 0 && self.text.slice(rest.clone()) == " ") {
                extra.push(Conceal::new(rest.start, rest.end, trail));
            }

            for (line_idx, line) in lines.iter().enumerate().skip(1) {
                if rows.len() < line_idx {
                    rows.resize_with(line_idx, Vec::new);
                }
                let (before, _) = self.padding(idx, units_width(&units, line.clone()), width);
                let mut col = bar_cols[idx] + 2 + before;
                for unit in &units[line.clone()] {
                    rows[line_idx - 1].push(VirtualCell {
                        col,
                        text: unit.text.as_str().into(),
                        char_idx: unit.range.start,
                    });
                    col += unit.width;
                }
            }
        }

        for (idx, &pipe) in row.pipes.iter().enumerate() {
            let bar = format!("{}│{}", before_pipe[idx], after_pipe[idx]);
            extra.push(Conceal::new(pipe, pipe + 1, bar));
        }
        if rows.is_empty() {
            return;
        }
        for cells in &mut rows {
            for (&col, &pipe) in bar_cols.iter().zip(&row.pipes) {
                cells.push(VirtualCell {
                    col,
                    text: "│".into(),
                    char_idx: pipe,
                });
            }
            cells.sort_by_key(|cell| cell.col);
        }
        table_rows.push(TableRowLines {
            line: row.line,
            line_end: line_end_char_index(&self.text, row.line),
            next_line_start: self.text.line_to_char(row.line + 1),
            rows,
        });
    }
}

/// The display width of `range` with `conceals` (sorted) applied.
fn concealed_width(text: RopeSlice, range: Range<usize>, conceals: &[Conceal]) -> usize {
    let mut idx = conceals.partition_point(|conceal| conceal.start < range.start);
    let mut pos = range.start;
    let mut width = 0;
    for grapheme in text.slice(range.clone()).graphemes() {
        let len = grapheme.len_chars();
        if let Some(conceal) = conceals.get(idx).filter(|conceal| conceal.start == pos) {
            width += str_width(&conceal.replacement);
            idx += 1;
        } else if !conceals
            .get(idx.wrapping_sub(1))
            .is_some_and(|conceal| conceal.start <= pos && pos < conceal.end)
        {
            width += grapheme_width(&Cow::from(grapheme));
        }
        pos += len;
    }
    width
}

fn str_width(s: &str) -> usize {
    unicode_segmentation::UnicodeSegmentation::graphemes(s, true)
        .map(grapheme_width)
        .sum()
}

/// Lines up the columns of a tree-sitter-markdown `pipe_table`.
///
/// Every cell is padded to the display width of the widest cell of its column, measured
/// with the cell's own markup hidden, honouring the column's `:---:` alignment. The `|`
/// separators become `│` and the delimiter row a `├───┼───┤` line. Rows on revealed lines
/// keep their source text. Only rows on `lines` get conceals; the column widths come from
/// the whole table so they do not change as the table scrolls or the cursor moves.
///
/// Padding is added to the replacement of a conceal on the last char of a cell (after the
/// cell text) or on the `│` before it (before the cell text), so that the replacement's
/// first grapheme, which takes the highlight of the hidden text, is the visible one.
/// `conceals` must be sorted; padding may be added to them in place and new conceals are
/// pushed to `extra`. The concealed rows are pushed to `no_wrap`: wrapping one would break
/// the columns up, so they are clipped at the edge of the view instead.
#[allow(clippy::too_many_arguments)]
fn table_conceals(
    syntax: &Syntax,
    text: RopeSlice,
    loader: &Loader,
    table: Node,
    lines: &Range<usize>,
    width: Option<usize>,
    revealed: &dyn Fn(usize) -> bool,
    conceals: &mut [Conceal],
    extra: &mut Vec<Conceal>,
    no_wrap: &mut Vec<usize>,
    table_rows: &mut Vec<TableRowLines>,
) {
    let rows: Vec<TableRow> = table
        .children()
        .filter(|child| {
            matches!(
                child.kind(),
                "pipe_table_header" | "pipe_table_row" | "pipe_table_delimiter_row"
            )
        })
        .map(|row| TableRow::new(&row, text))
        .collect();
    if !rows
        .iter()
        .any(|row| lines.contains(&row.line) && !revealed(row.line))
    {
        return;
    }

    let aligns: Vec<Align> = table
        .children()
        .find(|child| child.kind() == "pipe_table_delimiter_row")
        .map(|row| {
            row.children()
                .filter(|child| child.kind() == "pipe_table_delimiter_cell")
                .map(|cell| {
                    let has = |kind| cell.children().any(|child| child.kind() == kind);
                    match (has("pipe_table_align_left"), has("pipe_table_align_right")) {
                        (true, true) => Align::Center,
                        (false, true) => Align::Right,
                        _ => Align::Left,
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    // The widths are measured with every row concealed, revealed or not, so that the
    // columns stay put when the cursor moves through the table.
    let first_line = rows.first().map_or(0, |row| row.line);
    let last_line = rows.last().map_or(0, |row| row.line);
    let QueryMatches {
        conceals: table_conceals,
        ..
    } = query_conceals(
        syntax,
        text,
        loader,
        first_line..last_line + 1,
        &|_| false,
        None,
    );
    let mut widths: Vec<usize> = Vec::new();
    let mut cell_widths: Vec<Vec<usize>> = Vec::with_capacity(rows.len());
    for row in &rows {
        let row_widths: Vec<usize> = row
            .cells
            .iter()
            .map(|cell| concealed_width(text, cell.range.clone(), &table_conceals))
            .collect();
        if !row.delimiter {
            for (col, &width) in row_widths.iter().enumerate() {
                if col >= widths.len() {
                    widths.push(0);
                }
                widths[col] = widths[col].max(width);
            }
        }
        cell_widths.push(row_widths);
    }

    if let Some(width) = width {
        let table = Table {
            text,
            rows: &rows,
            aligns: &aligns,
            conceals: &table_conceals,
        };
        if table.width(&widths) > width {
            if let Some(layout) = table.wrap(width) {
                for row in &rows {
                    if lines.contains(&row.line) && !revealed(row.line) {
                        no_wrap.push(row.line);
                        table.wrapped_row(row, &layout, conceals, extra, table_rows);
                    }
                }
                return;
            }
        }
    }

    for (row, row_widths) in rows.iter().zip(&cell_widths) {
        if !lines.contains(&row.line) || revealed(row.line) {
            continue;
        }
        no_wrap.push(row.line);
        if row.delimiter {
            for (col, cell) in row.cells.iter().enumerate() {
                let width = widths.get(col).copied().unwrap_or(0).max(1);
                extra.push(Conceal::new(
                    cell.range.start,
                    cell.range.end,
                    "─".repeat(width),
                ));
            }
            let first_cell = row
                .cells
                .first()
                .map_or(usize::MAX, |cell| cell.range.start);
            let last_cell = row.cells.last().map_or(0, |cell| cell.range.end);
            for &pipe in &row.pipes {
                let bar = if pipe < first_cell {
                    "├"
                } else if pipe >= last_cell {
                    "┤"
                } else {
                    "┼"
                };
                extra.push(Conceal::new(pipe, pipe + 1, bar));
            }
            continue;
        }

        let mut pipes: Vec<String> = vec!["│".to_string(); row.pipes.len()];
        for (col, (cell, &width)) in row.cells.iter().zip(row_widths).enumerate() {
            let pad = widths
                .get(col)
                .copied()
                .unwrap_or(width)
                .saturating_sub(width);
            if pad == 0 {
                continue;
            }
            let (before, mut after) = match aligns.get(col).copied().unwrap_or(Align::Left) {
                Align::Left => (0, pad),
                Align::Right => (pad, 0),
                Align::Center => (pad / 2, pad - pad / 2),
            };
            if before > 0 {
                if let Some(prev) = cell.prev_pipe {
                    pipes[prev].push_str(&" ".repeat(before));
                } else if !cell.range.is_empty() && text.char(cell.range.start) == ' ' {
                    extra.push(Conceal::new(
                        cell.range.start,
                        cell.range.start + 1,
                        " ".repeat(before + 1),
                    ));
                } else {
                    // Nothing before the text to carry the padding: align it left.
                    after += before;
                }
            }
            // Padding after the last cell of a row without a closing `|` would be invisible.
            if after == 0 || !row.pipes.contains(&cell.range.end) {
                continue;
            }
            if cell.range.is_empty() {
                // `||`: nothing to pad after, but the separator before can carry it.
                if let Some(prev) = cell.prev_pipe {
                    pipes[prev].push_str(&" ".repeat(after));
                }
                continue;
            }
            let last = cell.range.end - 1;
            let covering = conceals.partition_point(|conceal| conceal.start <= last);
            match covering
                .checked_sub(1)
                .map(|idx| &mut conceals[idx])
                .filter(|conceal| last < conceal.end)
            {
                Some(conceal) => {
                    let mut replacement = conceal.replacement.to_string();
                    replacement.push_str(&" ".repeat(after));
                    conceal.replacement = replacement.into();
                }
                None => {
                    let mut replacement = text.char(last).to_string();
                    replacement.push_str(&" ".repeat(after));
                    extra.push(Conceal::new(last, last + 1, replacement));
                }
            }
        }
        for (&pipe, bar) in row.pipes.iter().zip(pipes) {
            extra.push(Conceal::new(pipe, pipe + 1, bar));
        }
    }
}

#[cfg(test)]
mod test {
    use once_cell::sync::Lazy;

    use super::*;
    use crate::Rope;

    static LOADER: Lazy<Loader> = Lazy::new(crate::config::default_lang_loader);

    /// The conceals of a markdown document as `(hidden text, replacement)` pairs, in
    /// document order, with the given lines revealed.
    fn markdown_conceals(src: &str, revealed: &[usize]) -> Vec<(String, String)> {
        let text = Rope::from(src);
        let language = LOADER.language_for_name("markdown").unwrap();
        let syntax = Syntax::new(text.slice(..), language, &LOADER).unwrap();
        let lines = text.len_lines();
        conceal_ranges(&syntax, text.slice(..), &LOADER, 0..lines, |line| {
            revealed.contains(&line)
        })
        .into_iter()
        .map(|conceal| {
            (
                text.slice(conceal.start..conceal.end).to_string(),
                conceal.replacement.to_string(),
            )
        })
        .collect()
    }

    fn hidden(conceals: &[(String, String)]) -> Vec<&str> {
        conceals.iter().map(|(hidden, _)| hidden.as_str()).collect()
    }

    #[test]
    fn inline_markup_is_hidden() {
        let conceals = markdown_conceals(
            "Some *italic*, **bold**, ~~struck~~ and `code` with a [link](https://x.y).\n",
            &[],
        );
        assert_eq!(
            conceals
                .iter()
                .map(|(hidden, replacement)| (hidden.as_str(), replacement.as_str()))
                .collect::<Vec<_>>(),
            // the grammar emits one delimiter node per `*` and `~`
            [
                ("*", ""),
                ("*", ""),
                ("*", ""),
                ("*", ""),
                ("*", ""),
                ("*", ""),
                ("~", ""),
                ("~", ""),
                ("~", ""),
                ("~", ""),
                ("`", ""),
                ("`", ""),
                ("[", ""),
                ("]", " "),
                ("(", ""),
                (")", ""),
            ]
        );
    }

    #[test]
    fn block_markup_is_hidden_or_replaced() {
        let conceals = markdown_conceals(
            "# Title\n\n- item\n- [ ] todo\n- [x] done\n\n> quote\n> more\n\n```rust\nfn main() {}\n```\n",
            &[],
        );
        assert_eq!(
            conceals
                .iter()
                .map(|(hidden, replacement)| (hidden.as_str(), replacement.as_str()))
                .collect::<Vec<_>>(),
            [
                ("# ", ""),
                ("-", "•"),
                ("-", "•"),
                ("-", "•"),
                ("[x]", "[✓]"),
                (">", "│"),
                (">", "│"),
                ("```", ""),
                ("rust", ""),
                ("```", ""),
            ]
        );
    }

    #[test]
    fn revealed_lines_keep_their_markup() {
        let conceals = markdown_conceals("# Title\n\n**bold**\n", &[2]);
        assert_eq!(hidden(&conceals), ["# "]);
    }

    #[test]
    fn multi_line_markup_is_never_hidden() {
        // A link whose text wraps onto the next line: hiding `[`..`]` is fine but the
        // brackets must stay independent of each other, and no range may contain the newline.
        let conceals = markdown_conceals("[two\nlines](https://x.y)\n", &[]);
        for (hidden, _) in &conceals {
            assert!(!hidden.contains('\n'), "{hidden:?} spans a line break");
        }
    }

    /// Renders `src` the way the formatter displays it: every conceal replaced by its
    /// replacement.
    fn rendered(src: &str, revealed: &[usize]) -> String {
        let text = Rope::from(src);
        let language = LOADER.language_for_name("markdown").unwrap();
        let syntax = Syntax::new(text.slice(..), language, &LOADER).unwrap();
        let conceals = conceal_ranges(
            &syntax,
            text.slice(..),
            &LOADER,
            0..text.len_lines(),
            |line| revealed.contains(&line),
        );
        let mut out = String::new();
        let mut pos = 0;
        for conceal in conceals {
            out.extend(text.slice(pos..conceal.start).chars());
            out.push_str(&conceal.replacement);
            pos = conceal.end;
        }
        out.extend(text.slice(pos..).chars());
        out
    }

    #[test]
    fn table_columns_are_lined_up() {
        let src = "| Name | Notes |\n|---|---|\n| **bold** | a [link](u) |\n| x | y |\n";
        assert_eq!(
            rendered(src, &[]),
            "│ Name │ Notes    │\n├──────┼──────────┤\n│ bold │ a link u │\n│ x    │ y        │\n"
        );
    }

    #[test]
    fn table_alignment_is_honoured() {
        let src = "| l | c | r |\n|:--|:-:|--:|\n| long | wider | widest |\n";
        assert_eq!(
            rendered(src, &[]),
            "│ l    │   c   │      r │\n├──────┼───────┼────────┤\n│ long │ wider │ widest │\n"
        );
    }

    #[test]
    fn table_without_outer_pipes() {
        let src = "a | bb\n--|--\nccc | d\n";
        assert_eq!(rendered(src, &[]), "a   │ bb\n────┼───\nccc │ d\n");
    }

    #[test]
    fn revealed_table_row_keeps_its_source() {
        let src = "| a | b |\n|---|---|\n| **long** | c |\n";
        assert_eq!(
            rendered(src, &[2]),
            "│ a    │ b │\n├──────┼───┤\n| **long** | c |\n"
        );
    }

    #[test]
    fn images_are_found_on_revealed_lines_too() {
        let src = "Text ![one](a.png) and ![two](<b c.png>)\n\n![three](https://x.y/c.png)\n";
        let text = Rope::from(src);
        let language = LOADER.language_for_name("markdown").unwrap();
        let syntax = Syntax::new(text.slice(..), language, &LOADER).unwrap();
        let concealed = conceal(
            &syntax,
            text.slice(..),
            &LOADER,
            0..text.len_lines(),
            None,
            |line| line == 0,
        );
        let images: Vec<_> = concealed
            .images
            .iter()
            .map(|image| (image.line, image.path.as_str()))
            .collect();
        assert_eq!(
            images,
            [(0, "a.png"), (0, "<b c.png>"), (2, "https://x.y/c.png")]
        );
    }

    /// `(line, prefix)` of the wrapped lines, `None` for a line that is never wrapped.
    fn markdown_wraps(src: &str, revealed: &[usize]) -> Vec<(usize, Option<String>)> {
        let text = Rope::from(src);
        let language = LOADER.language_for_name("markdown").unwrap();
        let syntax = Syntax::new(text.slice(..), language, &LOADER).unwrap();
        let lines = text.len_lines();
        conceal(&syntax, text.slice(..), &LOADER, 0..lines, None, |line| {
            revealed.contains(&line)
        })
        .wraps
        .into_iter()
        .map(|wrap| {
            let line = text.char_to_line(wrap.range.start);
            match wrap.kind {
                LineWrapKind::Never => (line, None),
                LineWrapKind::Prefix(prefix) => (line, Some(prefix.to_string())),
            }
        })
        .collect()
    }

    #[test]
    fn table_rows_are_not_wrapped() {
        let src = "| a | b |\n|---|---|\n| c | d |\n";
        assert_eq!(markdown_wraps(src, &[]), [(0, None), (1, None), (2, None)]);
        // a revealed row shows its source, which may wrap
        assert_eq!(markdown_wraps(src, &[1]), [(0, None), (2, None)]);
    }

    #[test]
    fn list_items_wrap_below_their_text() {
        assert_eq!(
            markdown_wraps("- item\n  - nested\n- [x] done\n1. first\n", &[]),
            [
                (0, Some("  ".into())),
                (1, Some("    ".into())),
                (2, Some("      ".into())),
                (3, Some("   ".into())),
            ]
        );
    }

    #[test]
    fn block_quotes_repeat_their_bar() {
        assert_eq!(
            markdown_wraps("> quote\n> more\n> - item\n", &[]),
            [
                (0, Some("│ ".into())),
                (1, Some("│ ".into())),
                (2, Some("│   ".into())),
            ]
        );
        // a revealed line wraps below its text but draws no bar, as nothing is concealed
        assert_eq!(markdown_wraps("> quote\n", &[0]), [(0, Some("  ".into()))]);
    }

    /// How a markdown table is displayed at `width`: each row as the line with its conceals
    /// applied, followed by the rows drawn below it.
    fn wrapped_table(src: &str, width: usize) -> Vec<String> {
        let text = Rope::from(src);
        let language = LOADER.language_for_name("markdown").unwrap();
        let syntax = Syntax::new(text.slice(..), language, &LOADER).unwrap();
        let lines = text.len_lines();
        let concealed = conceal(
            &syntax,
            text.slice(..),
            &LOADER,
            0..lines,
            Some(width),
            |_| false,
        );
        let mut out = Vec::new();
        for line in 0..lines - 1 {
            let range = text.line_to_char(line)..line_end_char_index(&text.slice(..), line);
            let mut row = String::new();
            let mut pos = range.start;
            while pos < range.end {
                if let Some(conceal) = concealed.conceals.iter().find(|c| c.start == pos) {
                    row.push_str(&conceal.replacement);
                    pos = conceal.end;
                } else {
                    row.push(text.char(pos));
                    pos += 1;
                }
            }
            out.push(row);
            if let Some(rows) = concealed.table_rows.iter().find(|rows| rows.line == line) {
                for cells in &rows.rows {
                    let mut row = String::new();
                    for cell in cells {
                        while row.chars().count() < cell.col {
                            row.push(' ');
                        }
                        row.push_str(&cell.text);
                    }
                    out.push(row);
                }
            }
        }
        out
    }

    #[test]
    fn wide_table_cells_wrap_within_their_column() {
        let src = "| Key | Value |\n| --- | ---: |\n| one | the **first** entry |\n";
        assert_eq!(
            wrapped_table(src, 17),
            [
                "│ Key │   Value │",
                "├─────┼─────────┤",
                "│ one │     the │",
                "│     │   first │",
                "│     │   entry │",
            ]
        );
        // a table that fits is lined up as before, with nothing drawn below it
        assert_eq!(
            wrapped_table(src, 80),
            [
                "│ Key │           Value │",
                "├─────┼─────────────────┤",
                "│ one │ the first entry │",
            ]
        );
    }

    #[test]
    fn narrow_table_without_room_is_clipped() {
        // too many columns to fit even when narrowed: lined up, unwrapped (and clipped by
        // the editor, see `table_rows_are_not_wrapped`)
        let src = "| a | b | c |\n|---|---|---|\n| xxxxx | yyyyy | zzzzz |\n";
        let rows = wrapped_table(src, 12);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2], "│ xxxxx │ yyyyy │ zzzzz │");
    }

    #[test]
    fn units_wrap_at_words() {
        let units: Vec<Unit> = "ab cdef g hijklmnop"
            .chars()
            .enumerate()
            .map(|(idx, ch)| Unit {
                text: ch.to_string(),
                width: 1,
                range: idx..idx + 1,
                space: ch == ' ',
            })
            .collect();
        let lines: Vec<String> = wrap_units(&units, 6)
            .into_iter()
            .map(|range| units[range].iter().map(|unit| unit.text.as_str()).collect())
            .collect();
        assert_eq!(lines, ["ab", "cdef g", "hijklm", "nop"]);
    }
}
