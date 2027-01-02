#![expect(
    clippy::indexing_slicing,
    reason = "the indexes are places in a text or in the list of its characters"
)]

use std::ops::Range;

use crate::document::{Document, Resource};
use crate::font::{Char, UsedFont};
use crate::object::{Num as N, put};
use crate::script::{breaks_thai, text_direction};

pub(crate) fn width_of(list: &[Char]) -> i64 {
    list.iter().map(|c| c.kern + c.count).sum()
}

impl Document {
    /// `txt` as it is drawn, from left to right. Control characters are left out.
    fn chars(&mut self, txt: &str) -> Vec<Char> {
        let list = self.logical(txt);
        self.visual(list)
    }

    /// A width in 1/1000 of the font size in the unit of the document.
    pub(crate) fn units(&self, width: i64) -> f64 {
        width as f64 * self.state.font_size / 1000.0 / self.k
    }

    /// The word spacing in 1/1000 of the font size.
    pub(crate) fn word_gap(&self) -> i64 {
        const MOST: f64 = 1e12; // the sum of many must not overflow
        if self.state.word_spacing == 0.0 || self.state.font_size == 0.0 {
            return 0;
        }
        (self.state.word_spacing * self.k * 1000.0 / self.state.font_size)
            .round()
            .clamp(-MOST, MOST) as i64
    }

    /// Makes every space wider by a length, or narrower when it is negative. 0 ends it.
    pub fn set_word_spacing(&mut self, space: f64) {
        self.state.word_spacing = space;
    }

    /// Makes the underline thicker than the font says: 2 is twice as thick, and 1 the usual one.
    pub fn set_underline_thickness(&mut self, times: f64) {
        self.state.underline = times;
    }

    /// Sets how letters are drawn: 0 fills them, 1 draws their line with the draw colour, 2 does both and 3 draws nothing,
    /// so that the text can only be searched. [`clip_text`](Self::clip_text) has the modes that clip.
    pub fn set_text_rendering_mode(&mut self, mode: u8) {
        if mode > 3 {
            return self.set_error(format!(
                "the text rendering mode {mode} is not one of 0 to 3"
            ));
        }
        self.state.text_mode = mode;
    }

    /// Turns kerning off, or on again. Kerning moves letters such as "AV" closer together, as the TrueType font says. It is
    /// on from the start, but off with [`set_tfpdf_compat`](Self::set_tfpdf_compat). The standard fonts have none.
    pub fn set_kerning(&mut self, on: bool) {
        self.state.no_kerning = !on;
    }

    /// Reports that a text can be drawn or measured.
    pub(crate) fn has_font(&mut self) -> bool {
        if self.state.font.is_none() {
            self.set_error("there is no font, call set_font first");
        }
        self.error.is_none()
    }

    /// The width of `txt` in the current font.
    pub fn get_string_width(&mut self, txt: &str) -> f64 {
        if !self.has_font() {
            return 0.0;
        }
        let width = width_of(&self.chars(txt));
        self.units(width)
    }

    /// Makes the font smaller until `txt` is at most `width` wide, but not smaller than `smallest` points. It returns whether
    /// the text fits then. A cell needs a [`get_cell_margin`](Self::get_cell_margin) on both sides of the text.
    ///
    /// ```
    /// # let mut pdf = pdfkern::Document::new("P", "mm", "A4", "");
    /// # pdf.add_page();
    /// pdf.set_font("Helvetica", "B", 24.0);
    /// let name = "Maximiliane Friederike von Hohenstein-Wittgenstein";
    /// assert!(pdf.shrink_font_to_fit(name, 120.0, 8.0));
    /// pdf.text(45.0, 100.0, name);
    /// # assert!(pdf.get_string_width(name) <= 120.0 && pdf.get_font_size().0 > 10.0);
    /// ```
    pub fn shrink_font_to_fit(&mut self, txt: &str, width: f64, smallest: f64) -> bool {
        let right = |v: f64| v > 0.0 && v.is_finite();
        if !right(width) || !right(smallest) {
            self.set_error(format!(
                "a text cannot fit in a width of {width} with a font size of {smallest}"
            ));
            return false;
        }
        // once is enough, except with a word spacing, which stays as it is
        for _ in 0..20 {
            let now = self.get_string_width(txt);
            if now <= width || self.error.is_some() {
                break;
            }
            let size = self.state.font_size;
            let fits = (size * width / now * (1.0 - 1e-9)).max(smallest).min(size);
            if fits == size {
                break;
            }
            self.state.font_size = fits;
        }
        self.error.is_none() && self.get_string_width(txt) <= width
    }

    /// Sets a text, "{nb}" when empty, that becomes the number of pages of the whole document. Call it before the text is
    /// drawn.
    pub fn alias_nb_pages(&mut self, alias: &str) {
        self.alias = if alias.is_empty() { "{nb}" } else { alias }.into();
    }

    /// Draws `txt` with its baseline starting at (x, y). `gap` is added after every space, in 1/1000 of the font size.
    pub(crate) fn show(&mut self, x: f64, y: f64, txt: &str, gap: f64) {
        let list = self.chars(txt);
        self.show_chars(x, y, &list, gap);
    }

    pub(crate) fn show_chars(&mut self, x: f64, y: f64, mut list: &[Char], gap: f64) {
        let Some(own) = self.state.font else { return };
        let (k, size, mode) = (self.k, self.state.font_size, self.state.text_mode);
        let (left, bottom) = (x * k, (self.setup.h - y) * k);
        let color = self.state.text != self.state.fill && mode < 4; // Q would end the clipping of the letters
        if color {
            self.put(format_args!("q "));
            self.put_color(self.state.text, "rg");
        }
        // It is taken out, so that the glyphs can go to it while the fonts note them.
        let mut out = self
            .page()
            .map(|p| std::mem::take(&mut p.content))
            .unwrap_or_default();
        put(&mut out, format_args!("BT {} {} Td", N(left), N(bottom)));
        if mode != 0 {
            put(&mut out, format_args!(" {mode} Tr"));
        }
        let gap = gap + self.word_gap() as f64;
        let mut total = 0.0;
        while let Some(&first) = list.first() {
            let id = self.resource(Resource::Font(first.font));
            put(&mut out, format_args!(" /{id} {} Tf ", N(size)));
            if first.alias {
                // the number of pages comes here at the end
                for digit in '0'..='9' {
                    let code = self.char_of(first.font, digit).map_or(0, |c| c.code);
                    if code != 0 {
                        self.all_fonts[first.font].used.insert(code, digit);
                    }
                }
                put(&mut out, format_args!("\0{}\0", first.font + 1));
                total += first.width as f64;
                list = &list[1..];
                continue;
            }
            let n = list
                .iter()
                .take_while(|c| c.font == first.font && !c.alias)
                .count();
            let font = &mut self.all_fonts[first.font];
            out.extend(b"[<");
            for c in &list[..n] {
                total += (c.width + c.kern) as f64;
                if c.kern != 0 {
                    put(&mut out, format_args!("> {} <", -c.kern));
                }
                if let Some((dx, dy)) = c.placed {
                    put(
                        &mut out,
                        format_args!(">] TJ {} Ts [{} <", N(dy as f64 * size / 1000.0), -dx),
                    );
                }
                if let Some(ttf) = &font.ttf {
                    put(&mut out, format_args!("{:04X}", c.code));
                    if c.code != 0 {
                        font.used.entry(c.code).or_insert(c.r);
                    }
                    if let Some((dx, _)) = c.placed {
                        // back to the end of the letter
                        put(
                            &mut out,
                            format_args!("> {}] TJ 0 Ts [<", ttf.width(c.code) + dx),
                        );
                    }
                } else {
                    put(&mut out, format_args!("{:02X}", c.code));
                }
                if c.r == ' ' && gap != 0.0 {
                    total += gap;
                    put(&mut out, format_args!("> {} <", N(-gap)));
                }
            }
            out.extend(b">] TJ");
            list = &list[n..];
        }
        if mode != 0 {
            out.extend(b" 0 Tr");
        }
        out.extend(b" ET\n");
        let (thick, under) = self.all_fonts[own]
            .ttf
            .as_ref()
            .map_or((50, -100), |t| (t.under_size, t.under_at));
        let size = size / 1000.0;
        let mut line = |at: i64, times: f64| {
            let (y, h) = (bottom + at as f64 * size, -(thick as f64) * times * size);
            put(
                &mut out,
                format_args!("{} {} {} {} re f\n", N(left), N(y), N(total * size), N(h)),
            );
        };
        if mode < 3 {
            if self.state.style.contains('U') {
                line(under, self.state.underline);
            }
            if self.state.style.contains('S') {
                line(300, 1.0);
            }
        }
        if let Some(page) = self.page() {
            page.content = out;
        }
        if color {
            self.put(format_args!("Q\n"));
        }
    }

    /// The content of a page with the number of pages in its place, which `show_chars` marks with the number of the font,
    /// from 1 on, between two zero bytes. A page has none else.
    pub(crate) fn finish<'a>(&self, content: &'a [u8]) -> std::borrow::Cow<'a, [u8]> {
        if !content.contains(&0) {
            return content.into();
        }
        let mut out = Vec::with_capacity(content.len());
        for (i, part) in content.split(|c| *c == 0).enumerate() {
            let number = std::str::from_utf8(part)
                .ok()
                .filter(|_| i % 2 == 1)
                .and_then(|n| n.parse::<usize>().ok());
            match number.and_then(|n| n.checked_sub(1)) {
                Some(font) => self.append_digits(&mut out, font, self.pages.len()),
                None => out.extend_from_slice(part),
            }
        }
        out.into()
    }

    /// Adds the number `n` as the font draws it.
    fn append_digits(&self, out: &mut Vec<u8>, font: usize, n: usize) {
        let wide = matches!(
            self.all_fonts.get(font),
            Some(UsedFont { ttf: Some(_), .. })
        );
        out.push(b'<');
        for digit in n.to_string().chars() {
            let code = self.char_of(font, digit).map_or(0, |c| c.code);
            if wide {
                put(out, format_args!("{code:04X}"));
            } else {
                put(out, format_args!("{code:02X}"));
            }
        }
        out.extend(b"> Tj");
    }

    /// Draws `txt` with its baseline starting at (x, y). It does not move the position.
    pub fn text(&mut self, x: f64, y: f64, txt: &str) {
        if self.on_page("a text") && self.has_font() {
            self.show(x, y, txt, 0.0);
        }
    }

    /// [`cell_format`](Self::cell_format) with only a size and a text.
    pub fn cell(&mut self, w: f64, h: f64, txt: &str) {
        self.cell_format(w, h, txt, "", 0, "", false, 0, "");
    }

    /// Draws a cell with a line of text at the current position. A cell that does not fit goes on a new page.
    ///
    /// A width of 0 goes to the right margin. The border is "", "1" for all sides, or some of "L", "T", "R" and "B". `ln`
    /// is where the position goes: 0 to the right of the cell, 1 to the start of the next line, 2 below the cell. `align`
    /// joins "L", "C", "R" or "J" (the spaces fill the width) with "T", "M", "B" or "A" (baseline). `link` is a number of
    /// [`add_link`](Self::add_link) or 0, and `link_str` a web address or empty.
    pub fn cell_format(
        &mut self,
        mut w: f64,
        h: f64,
        txt: &str,
        border: &str,
        ln: u8,
        align: &str,
        fill: bool,
        link: usize,
        link_str: &str,
    ) {
        if !self.on_page("a cell") {
            return;
        }
        self.break_page(h);
        if self.error.is_some() {
            return;
        }
        let (x, y) = (self.setup.x, self.setup.y);
        if w == 0.0 {
            w = self.setup.w - self.setup.right - x;
        }
        let border = border.to_uppercase();
        if h > 0.0 && (fill || border == "1") {
            self.rect(
                x,
                y,
                w,
                h,
                if !fill {
                    "D"
                } else if border == "1" {
                    "FD"
                } else {
                    "F"
                },
            );
        }
        self.put_sides(x, y, w, h, &border);
        if !txt.is_empty() && self.has_font() {
            self.cell_text(w, h, txt, &align.to_uppercase(), link, link_str);
        }
        let s = &mut self.setup;
        s.last_height = h;
        match ln {
            0 => s.x += w,
            1 => (s.x, s.y) = (s.left, y + h),
            _ => s.y += h,
        }
    }

    /// Draws some of the sides "L", "T", "R" and "B" of a rectangle.
    pub(crate) fn put_sides(&mut self, x: f64, y: f64, w: f64, h: f64, sides: &str) {
        for side in sides.chars() {
            match side {
                'L' => self.line(x, y, x, y + h),
                'T' => self.line(x, y, x + w, y),
                'R' => self.line(x + w, y, x + w, y + h),
                'B' => self.line(x, y + h, x + w, y + h),
                _ => {}
            }
        }
    }

    fn cell_text(&mut self, w: f64, h: f64, txt: &str, align: &str, link: usize, link_str: &str) {
        let (size, margin) = (self.state.font_size / self.k, self.setup.cell_margin);
        let list = self.chars(txt);
        let mut width = self.units(width_of(&list));
        let (mut dx, mut dy, mut gap) = (margin, 0.0, 0.0);
        if align.contains('R') {
            dx = w - margin - width;
        } else if align.contains('C') {
            dx = (w - width) / 2.0;
        } else if align.contains('J') {
            let spaces = list.iter().filter(|c| c.r == ' ').count();
            if spaces > 0 {
                gap = (w - 2.0 * margin - width) / size * 1000.0 / spaces as f64;
                width = w - 2.0 * margin;
            }
        }
        if align.contains('T') {
            dy = (size - h) / 2.0;
        } else if align.contains('B') {
            dy = (h - size) / 2.0;
        } else if align.contains('A') {
            let ttf = self.state.font.and_then(|f| self.all_fonts[f].ttf.as_ref());
            let descent = match ttf {
                Some(t) if t.ascent > t.descent => {
                    t.descent as f64 * size / (t.ascent - t.descent) as f64
                }
                _ => -0.19 * size,
            };
            dy = (h - size) / 2.0 - descent;
        }
        let (x, y) = (self.setup.x + dx, self.setup.y + dy + 0.5 * h);
        self.show_chars(x, y + 0.3 * size, &list, gap);
        if link > 0 || !link_str.is_empty() {
            self.put_link(x, y - 0.5 * size, width, size, link, link_str);
        }
    }
}

/// A part of a text that fits in a width.
#[derive(Clone, Default)]
pub(crate) struct Line {
    /// Its place in the text.
    pub text: Range<usize>,
    /// The text goes on, and the line broke between words: it may be justified.
    pub full: bool,
    /// Gives the line the direction of its text.
    pub mark: Option<char>,
    /// The places of its characters in the list of them.
    pub list: Range<usize>,
}

/// Characters that do not start or do not end a line of Chinese or Japanese.
const NOT_FIRST: &str = "、。，．：；？！）］｝〉》」』】〕’”ー々…,.:;?!)]}";
const NOT_LAST: &str = "（［｛〈《「『【〔‘“([{";

/// Reports the scripts Han, Hiragana and Katakana and the wide signs that go with them.
fn is_cjk(r: char) -> bool {
    matches!(u32::from(r),
        0x2E80..=0x2E99 | 0x2E9B..=0x2EF3 | 0x2F00..=0x2FD5 | 0x3000..=0x303F
        | 0x3041..=0x3096 | 0x309D..=0x309F | 0x30A1..=0x30FA | 0x30FD..=0x30FF | 0x31F0..=0x31FF
        | 0x32D0..=0x32FE | 0x3300..=0x3357 | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFA6D | 0xFA70..=0xFAD9
        | 0xFF00..=0xFFEF | 0x16FE2..=0x16FE3 | 0x16FF0..=0x16FF6 | 0x1AFF0..=0x1AFF3 | 0x1AFF5..=0x1AFFB
        | 0x1AFFD..=0x1AFFE | 0x1B000..=0x1B122 | 0x1B132 | 0x1B150..=0x1B152 | 0x1B155 | 0x1B164..=0x1B167 | 0x1F200
        | 0x20000..=0x2A6DF | 0x2A700..=0x2B81D | 0x2B820..=0x2CEAD | 0x2CEB0..=0x2EBE0 | 0x2EBF0..=0x2EE5D
        | 0x2F800..=0x2FA1D | 0x30000..=0x3134A | 0x31350..=0x33479)
}

/// The text without what does not matter for its lines.
fn clean(txt: &str) -> String {
    txt.replace('\r', "")
}

/// [`clean`] without empty lines at the end.
fn trimmed(txt: &str) -> String {
    clean(txt.trim_end_matches(['\r', '\n']))
}

impl Line {
    /// The text of the line with its direction.
    fn show(&self, txt: &str) -> String {
        self.mark
            .into_iter()
            .chain(txt[self.text.clone()].chars())
            .collect()
    }
}

impl Document {
    /// Reports that a line may end between `a` and `b`.
    pub(crate) fn breaks(&self, a: char, b: char) -> bool {
        breaks_thai(a, b)
            || !self.tfpdf
                && (is_cjk(a) || is_cjk(b))
                && a != ' '
                && b != ' '
                && !NOT_FIRST.contains(b)
                && !NOT_LAST.contains(a)
    }

    /// Breaks a text of `clean`. `first` is the width of the first line and `rest` that of the others. A first line that
    /// has no room for its first word is empty when the word fits better in the next one.
    fn lines(&mut self, txt: &str, first: f64, rest: f64) -> Vec<Line> {
        let (k, size) = (self.k, self.state.font_size);
        let room = |w: f64| w * k * 1000.0 / size + 1e-6;
        let mut out: Vec<Line> = Vec::new();
        let mut at = 0;
        for part in txt.split('\n') {
            let limit = room(if out.is_empty() { first } else { rest });
            let list = self.logical(part);
            let mut lines = self.break_lines(part, &list, None, limit, room(rest));
            for line in &mut lines {
                line.text = line.text.start + at..line.text.end + at;
            }
            out.append(&mut lines);
            at += part.len() + 1;
        }
        out
    }

    /// Breaks a text without line feeds, of which `list` has the characters. The widths are in 1/1000 of the font size;
    /// `scales` has for each character the size of its font as a part of it.
    pub(crate) fn break_lines(
        &self,
        part: &str,
        list: &[Char],
        scales: Option<&[f64]>,
        first: f64,
        rest: f64,
    ) -> Vec<Line> {
        let mut out: Vec<Line> = Vec::new();
        let mark = text_direction(list);
        let (mut start, mut begin, mut width) = (0, 0, 0.0); // the line: where it starts in the text and in the list
        // its last possible end, in the text and in the list, and where the next line then starts
        let mut end: Option<(usize, usize, usize, usize)> = None;
        let mut before = '\0';
        let mut i = 0;
        while let Some(c) = list.get(i) {
            let limit = if out.is_empty() { first } else { rest };
            let r = part[c.at..].chars().next().unwrap_or_default(); // c.r is a space for a tab and a no-break space too
            if r == ' ' {
                end = Some((c.at, i, c.at + 1, i + 1));
            } else if i > begin && self.breaks(before, r) {
                end = Some((c.at, i, c.at, i));
            }
            let more = (c.count + if i > begin { c.kern } else { 0 }) as f64;
            width += scales.map_or(more, |s| more * s[i]);
            before = r;
            if width <= limit {
                i += 1;
                continue;
            }
            if let Some((to, last, next, after)) = end {
                out.push(Line {
                    text: start..to,
                    full: true,
                    mark,
                    list: begin..last,
                });
                (start, i) = (next, after);
            } else if out.is_empty() && first < rest {
                out.push(Line::default());
                i = begin;
            } else {
                // one long word
                i = i.max(begin + 1);
                while list.get(i).is_some_and(|c| c.mark) {
                    i += 1;
                }
                let to = list.get(i).map_or(part.len(), |c| c.at);
                out.push(Line {
                    text: start..to,
                    full: false,
                    mark,
                    list: begin..i,
                });
                start = to;
            }
            (begin, end, width, before) = (i, None, 0.0, '\0');
        }
        out.push(Line {
            text: start..part.len(),
            full: false,
            mark,
            list: begin..list.len(),
        });
        out
    }

    /// Breaks `txt` in lines as [`multi_cell`](Self::multi_cell) does in a cell of the width `w`.
    pub fn split_text(&mut self, txt: &str, w: f64) -> Vec<String> {
        if !self.has_font() {
            return Vec::new();
        }
        let (txt, room) = (trimmed(txt), w - 2.0 * self.setup.cell_margin);
        self.lines(&txt, room, room)
            .into_iter()
            .map(|l| txt[l.text].into())
            .collect()
    }

    /// Draws a text that is broken in lines of the height `h`. Then the position is below it, at the left margin.
    ///
    /// A width of 0 goes to the right margin. `align` is "L", "C", "R" or "J"; empty is "J". See
    /// [`cell_format`](Self::cell_format) for `border` and `fill`.
    pub fn multi_cell(
        &mut self,
        mut w: f64,
        h: f64,
        txt: &str,
        border: &str,
        align: &str,
        fill: bool,
    ) {
        if !self.on_page("a text") || !self.has_font() {
            return;
        }
        if w == 0.0 {
            w = self.setup.w - self.setup.right - self.setup.x;
        }
        let mut border = border.to_uppercase();
        if border == "1" {
            border = "LTRB".into();
        }
        let sides = border.replace(['T', 'B'], "");
        let align = if align.is_empty() {
            "J".into()
        } else {
            align.to_uppercase()
        };
        let (txt, room) = (trimmed(txt), w - 2.0 * self.setup.cell_margin);
        let lines = self.lines(&txt, room, room);
        for (i, l) in lines.iter().enumerate() {
            let mut b = sides.clone();
            if i == 0 && border.contains('T') {
                b.push('T');
            }
            if i == lines.len() - 1 && border.contains('B') {
                b.push('B');
            }
            let a = if l.full {
                align.clone()
            } else {
                align.replacen('J', "L", 1)
            };
            self.cell_format(w, h, &l.show(&txt), &b, 2, &a, fill, 0, "");
        }
        self.setup.x = self.setup.left;
    }

    /// Draws a text from the current position on. At the right margin it goes on at the left margin of the next line, `h`
    /// below. Then the position is at the end of the text.
    pub fn write(&mut self, h: f64, txt: &str) {
        self.write_link(h, txt, 0, "");
    }

    /// [`write`](Self::write) with a link to a web address.
    pub fn write_link_string(&mut self, h: f64, txt: &str, target: &str) {
        self.write_link(h, txt, 0, target);
    }

    /// [`write`](Self::write) with a link of [`add_link`](Self::add_link).
    pub fn write_link_id(&mut self, h: f64, txt: &str, link: usize) {
        self.write_link(h, txt, link, "");
    }

    fn write_link(&mut self, h: f64, txt: &str, link: usize, link_str: &str) {
        if !self.on_page("a text") || !self.has_font() || txt.is_empty() {
            return;
        }
        let end = self.setup.w - self.setup.right - 2.0 * self.setup.cell_margin;
        let txt = clean(txt);
        let lines = self.lines(&txt, end - self.setup.x, end - self.setup.left);
        for (i, l) in lines.iter().enumerate() {
            let last = i == lines.len() - 1;
            if last && l.text.is_empty() {
                break;
            }
            let width = self.get_string_width(&txt[l.text.clone()]).max(1e-9);
            self.cell_format(
                width,
                h,
                &l.show(&txt),
                "",
                u8::from(!last),
                "",
                false,
                link,
                link_str,
            );
        }
    }

    /// Starts a new line, `h` below. Without an `h` it takes the height of the last cell.
    /// -1 is a real value here: use None for the height of the last cell.
    pub fn ln(&mut self, h: impl Into<Option<f64>>) {
        let s = &mut self.setup;
        (s.x, s.y) = (s.left, s.y + h.into().unwrap_or(s.last_height));
    }

    /// [`write`](Self::write) in another font size, and higher by an offset, both in points: a small text above or below
    /// the line. See [`cell_format`](Self::cell_format) for the links.
    pub fn sub_write(
        &mut self,
        h: f64,
        txt: &str,
        size: f64,
        offset: f64,
        link: usize,
        link_str: &str,
    ) {
        if self.error.is_some() {
            return;
        }
        let old = self.state.font_size;
        let up = (size - old) / self.k * 0.3 + offset / self.k;
        self.state.font_size = size;
        self.setup.y -= up;
        self.write_link(h, txt, link, link_str);
        self.setup.y += up;
        self.state.font_size = old;
    }

    /// Writes a text in lines of a width from the left margin on, with "L", "C" or "R". A width of 0 goes to the right
    /// margin. Then the position is at the end of the text.
    pub fn write_aligned(&mut self, mut width: f64, h: f64, txt: &str, align: &str) {
        if !self.on_page("a text") || !self.has_font() {
            return;
        }
        if width == 0.0 {
            width = self.setup.w - self.setup.left - self.setup.right;
        }
        let (txt, room) = (trimmed(txt), width - 2.0 * self.setup.cell_margin);
        for (i, l) in self.lines(&txt, room, room).iter().enumerate() {
            if i > 0 {
                self.setup.y += h;
            }
            self.setup.x = self.setup.left;
            let free =
                width - self.get_string_width(&txt[l.text.clone()]) - 2.0 * self.setup.cell_margin;
            self.cell_format(width, h, &l.show(&txt), "", 0, align, false, 0, "");
            match align.to_uppercase().as_str() {
                "R" => {}
                "C" => self.setup.x -= free / 2.0,
                _ => self.setup.x -= free,
            }
        }
    }
}
