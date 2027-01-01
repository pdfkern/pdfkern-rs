#![expect(
    clippy::indexing_slicing,
    reason = "the indexes are places in the lists of the table"
)]

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::rc::Rc;

use crate::document::Document;
use crate::font::Char;
use crate::paint::{Color, Ink};
use crate::script::RIGHT_TO_LEFT;
use crate::text::{Line, width_of};

/// A part of the text of a cell with a look of its own. What is empty is that of the cell. Make it with
/// `..Run::default()`, as it can get more fields.
#[derive(Clone, Debug, Default)]
pub struct Run {
    /// What is drawn.
    pub text: String,
    /// As in [`Document::set_font`].
    pub family: String,
    /// As in [`Document::set_font`], and "R" for a regular part of a bold cell.
    pub style: String,
    /// In points.
    pub size: f64,
    /// Of the letters.
    pub color: Option<Color>,
    /// A web address.
    pub link: String,
}

/// The look of cells. What is empty is that of the wider one: a cell has the style of its row, then that of its column,
/// that of the table, and the font and the text colour of the document. Make it with `..CellStyle::default()`, as it can
/// get more fields.
#[derive(Clone, Debug, Default)]
pub struct CellStyle {
    /// As in [`Document::set_font`].
    pub family: String,
    /// As in [`Document::set_font`], and "R" for a regular cell in a bold row.
    pub style: String,
    /// In points.
    pub size: f64,
    /// Of the letters.
    pub color: Option<Color>,
    /// Behind the text.
    pub fill: Option<Color>,
    /// Joins "L", "C", "R" or "J" with "T", "M" or "B". Without one of the first, a text goes to the side where it starts:
    /// left, or right for Hebrew and Arabic. Without one of the others it is at the top.
    pub align: String,
    /// "1" for all sides, some of "L", "T", "R" and "B", or "0" for none. A table without one has all.
    pub border: String,
}

/// A cell of a [`Table`]. Texts, numbers, a [`Run`] and a list of runs turn into one. Make others with
/// `..TableCell::default()`, as it can get more fields.
#[derive(Clone, Debug, Default)]
pub struct TableCell {
    /// What is drawn.
    pub text: String,
    /// The text in parts with their own look, in place of `text`.
    pub runs: Vec<Run>,
    /// How many columns it takes, 1 when 0.
    pub col_span: usize,
    /// How many rows it takes, 1 when 0.
    pub row_span: usize,
    /// The look of the cell.
    pub style: CellStyle,
}

impl From<String> for TableCell {
    fn from(text: String) -> Self {
        TableCell {
            text,
            ..TableCell::default()
        }
    }
}

impl From<&str> for TableCell {
    fn from(text: &str) -> Self {
        String::from(text).into()
    }
}

impl From<Run> for TableCell {
    fn from(run: Run) -> Self {
        vec![run].into()
    }
}

impl From<Vec<Run>> for TableCell {
    fn from(runs: Vec<Run>) -> Self {
        TableCell {
            runs,
            ..TableCell::default()
        }
    }
}

macro_rules! cells_from {
    ($text:expr, $($kind:ty)*) => {
        $(impl From<$kind> for TableCell {
            fn from(v: $kind) -> Self {
                $text(v).into()
            }
        })*
    };
}

cells_from!(|v| format!("{v}"), bool char i8 i16 i32 i64 i128 isize u8 u16 u32 u64 u128 usize);
cells_from!(number, f32 f64);

/// The shortest text of a number that is not whole. Very large and very small ones have an exponent.
fn number(v: impl Into<f64> + Copy + fmt::Display + fmt::LowerExp) -> String {
    let wide: f64 = v.into();
    if wide.is_infinite() {
        return if wide > 0.0 { "+Inf" } else { "-Inf" }.into();
    }
    let text = format!("{v:e}");
    match text
        .split_once('e')
        .and_then(|(digits, e)| Some((digits, e.parse::<i32>().ok()?)))
    {
        Some((digits, e)) if !(-4..21).contains(&e) => {
            format!("{digits}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
        }
        _ => v.to_string(),
    }
}

/// A table of a document. [`Document::new_table`] makes one. Set its fields before [`draw`](Self::draw).
///
/// ```
/// # let mut pdf = pdfkern::Document::new("P", "mm", "A4", "");
/// # pdf.set_font("Helvetica", "", 11.0);
/// # pdf.add_page();
/// let mut table = pdf.new_table(&[40.0, 0.0]);
/// table.header_style.style = "B".into();
/// table.add_header(["Name", "Note"]);
/// table.add_row(["Ada", "The second column takes what is left"]);
/// table.draw(&mut pdf);
/// # pdf.to_bytes().unwrap();
/// ```
#[derive(Clone, Debug)]
pub struct Table {
    /// The look of all cells.
    pub style: CellStyle,
    /// The look of the columns, from the first on.
    pub columns: Vec<CellStyle>,
    /// The look of the header.
    pub header_style: CellStyle,
    /// Fills every second row, except the header.
    pub stripe: Option<Color>,
    /// The colour of the borders. Without it, that of the document.
    pub border_color: Option<Color>,
    /// The width of the borders. Without it, that of the document.
    pub border_width: f64,
    /// That of the table when it has columns without a width. 0 goes to the right margin.
    pub width: f64,
    /// The space around the text of a cell. At the start it is the cell margin of the document.
    pub padding: f64,
    /// The height of a line as a multiple of the font size. At the start it is 1.25.
    pub line_height: f64,
    widths: Vec<f64>,
    header: Vec<Row>,
    rows: Vec<Row>,
}

#[derive(Clone, Debug)]
struct Row {
    style: CellStyle,
    cells: Vec<TableCell>,
}

impl Row {
    fn new(style: CellStyle, cells: impl IntoIterator<Item = impl Into<TableCell>>) -> Row {
        Row {
            style,
            cells: cells.into_iter().map(Into::into).collect(),
        }
    }
}

const HORIZONTAL: [char; 4] = ['L', 'C', 'R', 'J'];
const VERTICAL: [char; 3] = ['T', 'M', 'B'];

impl CellStyle {
    /// This style where it says something, and else `base`.
    fn over(&self, mut base: CellStyle) -> CellStyle {
        for (own, base) in [
            (&self.family, &mut base.family),
            (&self.style, &mut base.style),
        ] {
            if !own.is_empty() {
                base.clone_from(own);
            }
        }
        if self.size != 0.0 {
            base.size = self.size;
        }
        base.color = self.color.or(base.color);
        base.fill = self.fill.or(base.fill);
        if !self.border.is_empty() {
            base.border = self.border.to_uppercase();
        }
        let align = self.align.to_uppercase();
        for kind in [&HORIZONTAL[..], &VERTICAL] {
            // each of the two directions on its own
            if let Some(c) = align.chars().find(|c| kind.contains(c)) {
                base.align.retain(|c| !kind.contains(&c));
                base.align.push(c);
            }
        }
        base
    }
}

/// A paragraph of a cell: its runs one after another.
#[derive(Default)]
struct Text {
    text: String,
    list: Vec<Char>,
    /// For each character, the size of its font as a part of that of the document.
    scales: Vec<f64>,
    /// With nothing empty; the characters have their numbers.
    runs: Vec<Run>,
    /// Where each run starts in the text.
    starts: Vec<usize>,
}

/// A line of a cell.
struct CellLine {
    line: Line,
    /// The number of its paragraph.
    from: usize,
    height: f64,
    /// Of its largest font, in points.
    size: f64,
}

/// A cell in its place, or the part of it that is on a page.
#[derive(Clone)]
struct Part {
    col: usize,
    cols: usize,
    row: usize,
    rows: usize,
    style: Rc<CellStyle>,
    text: Rc<[Text]>,
    all_lines: Rc<[CellLine]>,
    /// Which lines are in this part.
    shown: Range<usize>,
}

impl Part {
    fn lines(&self) -> &[CellLine] {
        &self.all_lines[self.shown.clone()]
    }
}

/// Rows that belong together, because cells go over several of them.
#[derive(Default)]
struct Block {
    parts: Vec<Part>,
    /// Of the rows.
    heights: Vec<f64>,
}

fn sum(list: &[f64]) -> f64 {
    list.iter().fold(0.0, |total, v| total + v)
}

const MAX_COLUMNS: usize = 10000;

/// How many columns the rows need, or more than `MAX_COLUMNS`.
fn column_count(rows: &[Row]) -> usize {
    let mut below: HashMap<usize, usize> = HashMap::new(); // how many columns the cells take that end above a row
    let (mut open, mut columns) = (0, 0); // open: columns that cells from above take
    for (i, row) in rows.iter().enumerate() {
        open -= below.get(&i).copied().unwrap_or(0);
        let mut n = open;
        for c in &row.cells {
            let span = c.col_span.max(1);
            n = span.saturating_add(n);
            if n > MAX_COLUMNS {
                return n;
            }
            if c.row_span > 1 {
                if c.row_span < rows.len() - i {
                    *below.entry(i + c.row_span).or_default() += span;
                }
                open += span;
            }
        }
        columns = columns.max(n);
    }
    columns
}

impl Document {
    /// Makes a table with columns of these widths. Columns with a width of 0 share what is left, by how much text they have,
    /// and without widths all columns do. In a column that is too narrow for a word, the word breaks.
    pub fn new_table(&self, widths: &[f64]) -> Table {
        Table {
            style: CellStyle::default(),
            columns: Vec::new(),
            header_style: CellStyle::default(),
            stripe: None,
            border_color: None,
            border_width: 0.0,
            width: 0.0,
            padding: self.setup.cell_margin,
            line_height: 1.25,
            widths: widths.to_vec(),
            header: Vec::new(),
            rows: Vec::new(),
        }
    }

    /// Finds the glyphs of the text of a cell. None when a font is missing.
    fn cell_texts(&mut self, c: &TableCell, style: &CellStyle) -> Option<Vec<Text>> {
        let saved = self.state.clone();
        let list = self.run_texts(c, style, saved.font_size);
        self.state = saved;
        list
    }

    /// `size` is the font size of the document.
    fn run_texts(&mut self, c: &TableCell, style: &CellStyle, size: f64) -> Option<Vec<Text>> {
        let mut runs = c.runs.clone();
        if runs.is_empty() {
            runs.push(Run {
                text: c.text.clone(),
                ..Run::default()
            });
        }
        let (family, own) = (self.state.family.clone(), self.state.style.clone());
        let base = style.over(CellStyle {
            family,
            style: own,
            size,
            ..CellStyle::default()
        });
        let mut list = Vec::new();
        let mut t = Text::default();
        for Run {
            text,
            family,
            style,
            size,
            color,
            link,
        } in runs
        {
            let look = CellStyle {
                family,
                style,
                size,
                color,
                ..CellStyle::default()
            }
            .over(base.clone());
            let run = Run {
                text: String::new(),
                family: look.family,
                style: look.style.to_uppercase().replace('R', ""),
                size: look.size,
                color: look.color,
                link,
            };
            if !(run.size > 0.0 && run.size.is_finite()) {
                self.set_error(format!("the font size {} is not possible", run.size));
            }
            self.set_font(&run.family, &run.style, run.size);
            if self.error.is_some() {
                return None;
            }
            for (i, part) in text.replace('\r', "").split('\n').enumerate() {
                if i > 0 {
                    list.push(std::mem::take(&mut t));
                }
                let (at, number) = (t.text.len(), t.runs.len());
                t.list.extend(self.glyphs(part).into_iter().map(|c| Char {
                    at: c.at + at,
                    run: number,
                    ..c
                }));
                t.starts.push(at);
                t.runs.push(run.clone());
                t.text.push_str(part);
            }
        }
        list.push(t);
        for t in &mut list {
            // all runs together: letters join, and mixed directions have one order
            t.list = self.shape(std::mem::take(&mut t.list));
            t.scales = t.list.iter().map(|c| t.runs[c.run].size / size).collect();
        }
        Some(list)
    }

    /// The width of the longest word of a text, and that of the whole text.
    fn extent(&self, t: &Text) -> (f64, f64) {
        let (mut word, mut all, mut width, mut before) = (0.0, 0.0, 0.0, '\0');
        for (i, (c, scale)) in t.list.iter().zip(&t.scales).enumerate() {
            let more = self.units(c.count + c.kern) * scale;
            all += more;
            let r = t.text[c.at..].chars().next().unwrap_or_default();
            if r == ' ' || i > 0 && self.breaks(before, r) {
                width = 0.0;
            }
            if r != ' ' {
                width += more;
            }
            (word, before) = (f64::max(word, width), r);
        }
        (word, all)
    }
}

impl Table {
    /// Adds a row to the header, which every page of the table repeats. See [`add_row`](Self::add_row) for the cells.
    pub fn add_header(&mut self, cells: impl IntoIterator<Item = impl Into<TableCell>>) {
        self.header.push(Row::new(CellStyle::default(), cells));
    }

    /// Adds a row. For cells of several types, turn them into a [`TableCell`]. Columns that a cell of a row above takes with
    /// its `row_span` are left out. Missing cells at the end are empty.
    pub fn add_row(&mut self, cells: impl IntoIterator<Item = impl Into<TableCell>>) {
        self.add_styled_row(CellStyle::default(), cells);
    }

    /// [`add_row`](Self::add_row) with a look for the row, for example for a bold sum.
    pub fn add_styled_row(
        &mut self,
        style: CellStyle,
        cells: impl IntoIterator<Item = impl Into<TableCell>>,
    ) {
        self.rows.push(Row::new(style, cells));
    }

    /// Draws the table from the current position on, over as many pages as it needs. Then the position is below it, at the
    /// left margin.
    ///
    /// A row stays on one page when a page has room for it, and so do rows that a `row_span` joins. A table can be drawn
    /// again.
    pub fn draw(&self, d: &mut Document) {
        if !d.on_page("a table") || !d.has_font() {
            return;
        }
        for (name, v) in [
            ("padding", self.padding),
            ("line height", self.line_height),
            ("width", self.width),
            ("border width", self.border_width),
        ] {
            if !(v >= 0.0 && v.is_finite()) || v == 0.0 && name == "line height" {
                return d.set_error(format!("a table with the {name} {v} is not possible"));
            }
        }
        let columns = match self.widths.len() {
            0 => column_count(&self.header).max(column_count(&self.rows)),
            n => n,
        };
        if columns > MAX_COLUMNS {
            return d.set_error(format!("a table has at most {MAX_COLUMNS} columns"));
        }
        let Some(mut header) = self.place(d, &self.header, columns, true) else {
            return;
        };
        let Some(mut rows) = self.place(d, &self.rows, columns, false) else {
            return;
        };
        let Some(widths) = self.column_widths(d, columns, &[&header, &rows]) else {
            return;
        };
        for b in header.iter_mut().chain(&mut rows) {
            for part in &mut b.parts {
                self.break_part(d, part, sum(&widths[part.col..part.col + part.cols]));
            }
            self.measure(b);
        }
        let mut p = Printer {
            header_height: header
                .iter()
                .map(|b| sum(&b.heights))
                .fold(0.0, |total, h| total + h),
            table: self,
            widths,
            header,
            pending: true,
            can_break: d.can_break() && (d.setup.auto_break || d.asks_for_breaks()),
            fresh: d.setup.y <= d.home,
            top: d.home,
            borders: Vec::new(),
        };
        if rows.is_empty() {
            rows.push(Block::default());
        }
        for b in rows {
            p.print(d, b);
        }
        p.draw_borders(d);
        d.setup.x = d.setup.left;
    }

    /// Gives each cell its rows and columns, and puts rows that belong together in a block. None when they do not fit.
    fn place(
        &self,
        d: &mut Document,
        rows: &[Row],
        columns: usize,
        header: bool,
    ) -> Option<Vec<Block>> {
        let kind = if header { "header row" } else { "row" };
        let mut blocks: Vec<Block> = Vec::new();
        let mut taken = vec![0; columns]; // how many rows from this one on a cell from above takes
        let mut left = 0_usize; // how many more rows the block has
        for (i, row) in rows.iter().enumerate() {
            if left == 0 {
                blocks.push(Block::default());
            }
            let block = blocks.last_mut()?;
            let at = block.heights.len();
            block.heights.push(0.0);
            let mut cells = row.cells.iter();
            let empty = TableCell::default();
            let mut col = 0;
            while col < columns {
                if taken[col] > 0 {
                    col += 1;
                    continue;
                }
                let c = cells.next().unwrap_or(&empty);
                let (cols, spans) = (c.col_span.max(1), c.row_span.clamp(1, rows.len() - i));
                match taken.get_mut(col..col.saturating_add(cols)) {
                    Some(places) if places.iter().all(|rows| *rows == 0) => places.fill(spans),
                    _ => {
                        let row = i + 1;
                        d.set_error(format!(
                            "{kind} {row} of the table has no room for a cell of {cols} columns"
                        ));
                        return None;
                    }
                }
                left = left.max(spans);
                let mut style = self.style.over(CellStyle {
                    border: "1".into(),
                    ..CellStyle::default()
                });
                if let Some(column) = self.columns.get(col) {
                    style = column.over(style);
                }
                if header {
                    style = self.header_style.over(style);
                } else if i % 2 == 1 && self.stripe.is_some() {
                    style.fill = self.stripe;
                }
                style = c.style.over(row.style.over(style));
                let text = d.cell_texts(c, &style)?.into();
                let (style, all_lines) = (Rc::new(style), Rc::new([]));
                block.parts.push(Part {
                    col,
                    cols,
                    row: at,
                    rows: spans,
                    style,
                    text,
                    all_lines,
                    shown: 0..0,
                });
                col += cols;
            }
            let more = cells.len();
            if more > 0 {
                d.set_error(format!(
                    "{kind} {} of the table has {more} cells too many",
                    i + 1
                ));
                return None;
            }
            left = left.saturating_sub(1);
            for rows in &mut taken {
                *rows = rows.saturating_sub(1);
            }
        }
        Some(blocks)
    }

    /// Shares the width of the table between the columns without one. None when there is no room.
    fn column_widths(
        &self,
        d: &mut Document,
        columns: usize,
        blocks: &[&[Block]; 2],
    ) -> Option<Vec<f64>> {
        let mut widths = self.widths.clone();
        widths.resize(columns, 0.0);
        if let Some(w) = widths.iter().find(|w| !(**w >= 0.0 && w.is_finite())) {
            d.set_error(format!("a column of the width {w} is not possible"));
            return None;
        }
        let auto = widths.iter().filter(|w| **w == 0.0).count();
        if auto == 0 {
            return Some(widths);
        }
        let whole = if self.width == 0.0 {
            d.setup.w - d.setup.right - d.setup.x
        } else {
            self.width
        };
        let free = whole - sum(&widths);
        if free.is_nan() || free <= 0.0 {
            d.set_error("the table has no room for its columns without a width");
            return None;
        }
        let room = 2.0 * self.padding;
        // for the longest word, and for the whole text
        let mut least: Vec<f64> = widths
            .iter()
            .map(|w| if *w == 0.0 { room } else { 0.0 })
            .collect();
        let mut most = least.clone();
        for wide in [false, true] {
            // cells of one column first
            for part in blocks.iter().flat_map(|b| b.iter()).flat_map(|b| &b.parts) {
                let columns = part.col..part.col + part.cols;
                // the columns without a width share a wide cell
                let shares = widths[columns.clone()]
                    .iter()
                    .filter(|w| **w == 0.0)
                    .count();
                if (part.cols > 1) != wide || shares == 0 {
                    continue;
                }
                let (word, all) = part
                    .text
                    .iter()
                    .map(|t| d.extent(t))
                    .fold((0.0, 0.0), |(word, all), (w, a)| {
                        (f64::max(word, w), f64::max(all, a))
                    });
                for (list, need) in [(&mut least, word + room), (&mut most, all + room)] {
                    let has = columns
                        .clone()
                        .fold(0.0, |has, i| has + widths[i].max(list[i]));
                    if need > has {
                        for i in columns.clone().filter(|i| widths[*i] == 0.0) {
                            list[i] += (need - has) / shares as f64;
                        }
                    }
                }
            }
        }
        let (low, high) = (sum(&least), sum(&most));
        // a part of a whole, or an equal one when the whole is nothing
        let share = |part: f64, whole: f64| {
            if whole > 0.0 {
                part / whole
            } else {
                1.0 / auto as f64
            }
        };
        for (w, (least, most)) in widths
            .iter_mut()
            .zip(least.into_iter().zip(most))
            .filter(|(w, _)| **w == 0.0)
        {
            *w = if high <= free {
                most + (free - high) * share(most, high) // all texts fit in one line
            } else if low <= free {
                least + (free - low) * (most - least) / (high - low)
            } else {
                free * share(least, low) // some words must break
            };
        }
        Some(widths)
    }

    /// Breaks the text of a cell in lines.
    fn break_part(&self, d: &Document, part: &mut Part, width: f64) {
        let limit = (width - 2.0 * self.padding) * d.k * 1000.0 / d.state.font_size + 1e-6;
        let mut lines = Vec::new();
        for (from, text) in part.text.iter().enumerate() {
            for line in d.break_lines(&text.text, &text.list, Some(&text.scales), limit, limit) {
                let chars = &text.list[line.list.clone()];
                let mut size = chars
                    .iter()
                    .map(|c| text.runs[c.run].size)
                    .fold(0.0, f64::max);
                if size == 0.0 {
                    // an empty line
                    let run = text
                        .starts
                        .iter()
                        .rposition(|start| *start <= line.text.start);
                    size = text.runs[run.unwrap_or(0)].size;
                }
                let height = size / d.k * self.line_height;
                lines.push(CellLine {
                    line,
                    from,
                    height,
                    size,
                });
            }
        }
        part.shown = 0..lines.len();
        part.all_lines = lines.into();
    }

    fn height(&self, lines: &[CellLine]) -> f64 {
        lines.iter().fold(2.0 * self.padding, |h, l| h + l.height)
    }

    /// Finds the heights of the rows of a block.
    fn measure(&self, b: &mut Block) {
        b.heights.fill(0.0);
        let mut parts: Vec<&Part> = b.parts.iter().collect();
        parts.sort_by_key(|part| part.rows);
        for part in parts {
            let rows = &mut b.heights[part.row..part.row + part.rows];
            let more = self.height(part.lines()) - sum(rows);
            if let Some(last) = rows.last_mut().filter(|_| more > 0.0) {
                *last += more;
            }
        }
    }

    /// Cuts a block so that the first part is not higher than `room`. It cuts between two rows, or through a row that is the
    /// first one or higher than a page. With `force`, each cell of a first row gives at least a line to it. None when that
    /// would leave a cell with a text empty on the first page.
    fn split(&self, b: &Block, room: f64, page: f64, force: bool) -> Option<(Block, Block)> {
        let (mut k, mut height) = (0, 0.0); // the rows that fit
        while let Some(h) = b.heights.get(k).filter(|h| height + **h <= room + 1e-6) {
            height += h;
            k += 1;
        }
        let mut through = k == 0;
        if k > 0 && b.heights.get(k).is_some_and(|h| *h > page) {
            // each cell of the row has room for a line
            through = !b.parts.iter().any(|part| {
                part.row == k
                    && part
                        .lines()
                        .first()
                        .is_some_and(|l| 2.0 * self.padding + l.height > room - height)
            });
        }
        let mut rows = k;
        if through {
            (rows, height) = (k + 1, room);
        }
        let mut first = Block {
            parts: Vec::new(),
            heights: vec![0.0; rows],
        };
        let mut rest = Block {
            parts: Vec::new(),
            heights: vec![0.0; b.heights.len() - k],
        };
        let mut moved = k > 0;
        for part in &b.parts {
            let mut below = part.clone();
            if part.row + part.rows <= k {
                first.parts.push(below);
                continue;
            } else if part.row >= rows {
                below.row -= k;
                rest.parts.push(below);
                continue;
            }
            let space = height - sum(&b.heights[..part.row]) + 1e-6;
            let (mut n, mut h) = (0, 2.0 * self.padding);
            for l in part.lines() {
                h += l.height;
                if h > space {
                    break;
                }
                n += 1;
            }
            if n == 0 && !part.shown.is_empty() && k == 0 {
                if !force {
                    return None;
                }
                n = 1;
            }
            moved = moved || n > 0;
            let style = CellStyle {
                align: "T".into(),
                ..CellStyle::default()
            };
            below.style = Rc::new(style.over(CellStyle::clone(&part.style)));
            let mut above = below.clone();
            let cut = part.shown.start + n;
            (above.shown.end, above.rows) = (cut, rows - part.row);
            (below.shown.start, below.row, below.rows) = (cut, 0, part.row + part.rows - k);
            first.parts.push(above);
            rest.parts.push(below);
        }
        self.measure(&mut first);
        self.measure(&mut rest);
        moved.then_some((first, rest))
    }
}

/// Draws the blocks of a table on the pages.
struct Printer<'a> {
    table: &'a Table,
    widths: Vec<f64>,
    header: Vec<Block>,
    header_height: f64,
    /// The header is not drawn yet on this page.
    pending: bool,
    can_break: bool,
    /// Nothing of the table is on this page, and nothing else can make room.
    fresh: bool,
    /// Where the table starts on a new page.
    top: f64,
    /// The cells of this page, and the sides that have a border.
    borders: Vec<([f64; 4], Rc<CellStyle>)>,
}

impl Printer<'_> {
    fn print(&mut self, d: &mut Document, mut b: Block) {
        while d.error.is_none() {
            let head = if self.pending {
                self.header_height
            } else {
                0.0
            };
            let (room, height) = (d.page_break_trigger() - d.setup.y - head, sum(&b.heights));
            if !self.can_break || height <= room + 1e-6 {
                return self.draw(d, &b);
            }
            let page = d.page_break_trigger() - self.top - self.header_height;
            if !self.fresh && height <= page {
                self.next_page(d); // it fits there
                continue;
            }
            if self.fresh && room <= 0.0 {
                return d.set_error("the page has no room for the table below the headers");
            }
            match self.table.split(&b, room, page, self.fresh) {
                Some((first, rest)) => {
                    // only padding is left
                    let done = self.fresh
                        && rest.heights.len() == 1
                        && rest.parts.iter().all(|part| part.shown.is_empty());
                    self.draw(d, &first);
                    if done {
                        return;
                    }
                    b = rest;
                    self.next_page(d);
                }
                None if self.fresh => return self.draw(d, &b), // not even the padding fits
                None => self.next_page(d),
            }
        }
    }

    fn next_page(&mut self, d: &mut Document) {
        let borders = self.borders.clone();
        self.draw_borders(d);
        let place = |d: &Document| (d.number, d.setup.x, d.setup.y);
        let before = place(d);
        d.next_part();
        if place(d) == before {
            // the program does not want a page break, and the next row can cover the borders
            (self.can_break, self.borders) = (false, borders);
            return;
        }
        (self.pending, self.fresh, self.top) = (true, true, d.setup.y);
    }

    /// Draws a block, and the header before it when the page has none.
    fn draw(&mut self, d: &mut Document, b: &Block) {
        if std::mem::take(&mut self.pending) {
            let header = std::mem::take(&mut self.header);
            for h in &header {
                self.draw_block(d, h);
            }
            self.header = header;
        }
        self.draw_block(d, b);
        self.fresh = false;
    }

    fn draw_block(&mut self, d: &mut Document, b: &Block) {
        let saved = d.state.clone();
        let (left, top) = (d.setup.x, d.setup.y);
        let places: Vec<[f64; 4]> = b
            .parts
            .iter()
            .map(|part| {
                let (cols, rows) = (
                    part.col..part.col + part.cols,
                    part.row..part.row + part.rows,
                );
                let (x, y) = (
                    left + sum(&self.widths[..part.col]),
                    top + sum(&b.heights[..part.row]),
                );
                [x, y, sum(&self.widths[cols]), sum(&b.heights[rows])]
            })
            .collect();
        for (part, [x, y, w, h]) in b.parts.iter().zip(&places) {
            if let Some(fill) = part.style.fill {
                d.state.fill = Ink::Rgb(fill);
                d.put_color(d.state.fill, "rg");
                d.rect(*x, *y, *w, *h, "F");
            }
        }
        for (part, place) in b.parts.iter().zip(&places) {
            self.draw_text(d, part, *place);
        }
        d.state = saved;
        d.put_state();
        self.borders.extend(
            places
                .into_iter()
                .zip(b.parts.iter().map(|part| part.style.clone())),
        );
        d.setup.y += sum(&b.heights);
        if let Some(h) = b.heights.last() {
            d.setup.last_height = *h;
        }
    }

    /// Draws the borders of the cells on this page, above the fillings of their neighbours.
    fn draw_borders(&mut self, d: &mut Document) {
        let saved = d.state.clone();
        if let Some(color) = self.table.border_color {
            d.state.draw = Ink::Rgb(color);
        }
        if self.table.border_width > 0.0 {
            d.state.line_width = self.table.border_width;
        }
        if d.state.dash.is_empty() {
            d.state.line_cap = 2; // the corners are closed
        }
        d.put_state();
        for ([x, y, w, h], style) in std::mem::take(&mut self.borders) {
            if style.border == "1" {
                d.rect(x, y, w, h, "D");
            } else {
                d.put_sides(x, y, w, h, &style.border);
            }
        }
        d.state = saved;
        d.put_state();
    }

    fn draw_text(&self, d: &mut Document, part: &Part, [x, mut y, w, h]: [f64; 4]) {
        let (padding, align) = (self.table.padding, &part.style.align);
        let free = h - self.table.height(part.lines());
        y += padding;
        if align.contains('M') {
            y += free / 2.0;
        } else if align.contains('B') {
            y += free;
        }
        let base = d.state.clone();
        for l in part.lines() {
            // The whole line has one order from left to right, and each piece of it is of one run.
            let text = &part.text[l.from];
            let mut list = Vec::with_capacity(l.line.list.len() + 1);
            if let Some(mark) = l.line.mark {
                list.push(Char {
                    hidden: true,
                    ..Char::new(mark, d.state.font.unwrap_or_default())
                });
            }
            let start = list.len();
            list.extend_from_slice(&text.list[l.line.list.clone()]);
            if let Some(first) = list.get_mut(start) {
                first.kern = 0;
            }
            let list = d.visual(list);
            let (mut width, mut spaces) = (0.0, 0);
            for c in &list {
                width += (c.count + c.kern) as f64 * text.runs[c.run].size / 1000.0 / d.k;
                spaces += usize::from(c.r == ' ');
            }
            let (mut at, mut gap, room) = (x + padding, 0.0, w - 2.0 * padding);
            let justified = align.contains('J') && l.line.full;
            let backwards =
                l.line.mark == Some(RIGHT_TO_LEFT) && !align.contains('L') && !justified;
            if align.contains('C') {
                at += (room - width) / 2.0;
            } else if align.contains('R') || backwards {
                at += room - width;
            } else if justified && spaces > 0 {
                gap = (room - width) / spaces as f64;
            }
            for piece in list.chunk_by(|a, b| a.run == b.run) {
                let r = &text.runs[piece[0].run];
                d.set_font(&r.family, &r.style, r.size);
                d.state.text = r.color.map_or(base.text, Ink::Rgb);
                d.show_chars(
                    at,
                    y + 0.5 * l.height + 0.3 * l.size / d.k,
                    piece,
                    gap * d.k * 1000.0 / r.size,
                );
                let spaces = piece.iter().filter(|c| c.r == ' ').count();
                let wide = d.units(width_of(piece)) + gap * spaces as f64;
                if !r.link.is_empty() {
                    d.put_link(at, y, wide, l.height, 0, &r.link);
                }
                at += wide;
            }
            y += l.height;
        }
        d.state = base;
    }
}
