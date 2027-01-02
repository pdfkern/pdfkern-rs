use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use crate::error::Error;
use crate::lexer::is_delimiter;

/// A table of a font file. A read outside of it gives 0, so that a damaged font cannot stop the program.
#[derive(Clone, Copy)]
pub(crate) struct Table<'a>(pub &'a [u8]);

impl<'a> Table<'a> {
    pub fn len(self) -> i64 {
        self.0.len() as i64
    }

    fn byte(self, at: i64) -> Option<u8> {
        self.0.get(usize::try_from(at).ok()?).copied()
    }

    pub fn u16(self, at: i64) -> i64 {
        let bytes = usize::try_from(at)
            .ok()
            .and_then(|at| self.0.get(at..)?.first_chunk());
        bytes.map_or(0, |b| u16::from_be_bytes(*b).into())
    }

    pub fn i16(self, at: i64) -> i64 {
        (self.u16(at) as i16).into()
    }

    pub fn u32(self, at: i64) -> i64 {
        self.u16(at) << 16 | self.u16(at + 2)
    }

    /// The bytes `from` to `to`, or nothing when they are outside the table.
    fn part(self, from: i64, to: i64) -> Table<'a> {
        let range = usize::try_from(from).ok().zip(usize::try_from(to).ok());
        Table(
            range
                .and_then(|(from, to)| self.0.get(from..to))
                .unwrap_or_default(),
        )
    }

    fn from(self, at: i64) -> Table<'a> {
        self.part(at, self.len())
    }
}

/// The first number below `n` that is `right`. All after it must be too.
fn search(n: i64, right: impl Fn(i64) -> bool) -> i64 {
    let (mut low, mut high) = (0, n.max(0));
    while low < high {
        let middle = (low + high) / 2;
        if right(middle) {
            high = middle
        } else {
            low = middle + 1
        }
    }
    low
}

/// The tables that are used.
const TAGS: [&[u8; 4]; 15] = [
    b"cmap", b"glyf", b"head", b"hhea", b"hmtx", b"loca", b"maxp", b"OS/2", b"post", b"name",
    b"GPOS", b"kern", b"cvt ", b"fpgm", b"prep",
];

/// A parsed TrueType font.
pub(crate) struct TrueType {
    data: Arc<[u8]>,
    /// The places of `TAGS`.
    tables: [Range<usize>; TAGS.len()],
    /// Where the subtable of cmap starts that is used.
    chars: i64,
    /// It has format 12, else format 4.
    wide: bool,
    units_per: i64,
    pub glyphs: i64,
    /// The number of entries of hmtx that have a width.
    metrics: i64,
    long_loca: bool,
    /// In 1/1000 of the size, as are the next ones.
    pub ascent: i64,
    pub descent: i64,
    pub cap_height: i64,
    pub rect: [i64; 4],
    pub angle: f64,
    pub fixed: bool,
    pub bold: bool,
    pub under_at: i64,
    pub under_size: i64,
    pub ps_name: String,
    /// The subtables of GPOS that put a mark on a letter.
    pub on_letters: Vec<i64>,
    /// And on another mark.
    pub on_marks: Vec<i64>,
    /// The subtables of GPOS that kern, by lookup.
    pairs: Vec<Vec<i64>>,
    /// The subtables of the older table kern, for a font without them.
    old_pairs: Vec<i64>,
}

fn damaged() -> Error {
    Error::damaged("the font is damaged")
}

impl TrueType {
    /// The content of the font file.
    #[cfg(feature = "svg")]
    pub fn file(&self) -> Arc<[u8]> {
        self.data.clone()
    }

    pub fn parse(data: Arc<[u8]>) -> Result<TrueType, Error> {
        let file = Table(&data);
        let base = if file.part(0, 4).0 == b"ttcf" {
            file.u32(12)
        } else {
            0
        }; // a collection: take its first font
        match file.part(base, base + 4).0 {
            b"\x00\x01\x00\x00" | b"true" => {}
            b"OTTO" => {
                return Err(Error::unsupported(
                    "OpenType fonts with PostScript outlines (CFF) are not supported, use a TrueType font",
                ));
            }
            _ => return Err(Error::damaged("not a TrueType font")),
        }
        let mut tables: [Range<usize>; TAGS.len()] = Default::default();
        for i in 0..file.u16(base + 4) {
            let entry = base + 12 + 16 * i;
            let tag = file.part(entry, entry + 4).0;
            if let Some((_, table)) = TAGS
                .iter()
                .zip(&mut tables)
                .find(|(t, _)| t.as_slice() == tag)
            {
                let (at, size) = (file.u32(entry + 8), file.u32(entry + 12));
                let size = file.part(at, at + size).0.len();
                *table = if size > 0 {
                    at as usize..at as usize + size
                } else {
                    0..0
                };
            }
        }
        if let Some((tag, _)) = TAGS.iter().zip(&tables).take(7).find(|(_, t)| t.is_empty()) {
            return Err(Error::damaged(format!(
                "the font has no table {}",
                String::from_utf8_lossy(*tag)
            )));
        }
        let mut f = TrueType {
            data: data.clone(),
            tables,
            chars: 0,
            wide: false,
            units_per: 0,
            glyphs: 0,
            metrics: 0,
            long_loca: false,
            ascent: 0,
            descent: 0,
            cap_height: 0,
            rect: [0; 4],
            angle: 0.0,
            fixed: false,
            bold: false,
            under_at: 0,
            under_size: 0,
            ps_name: String::new(),
            on_letters: Vec::new(),
            on_marks: Vec::new(),
            pairs: Vec::new(),
            old_pairs: Vec::new(),
        };
        f.read()?;
        Ok(f)
    }

    fn read(&mut self) -> Result<(), Error> {
        let os2 = self.table(b"OS/2");
        if os2.u16(8) & 0xF == 2 {
            return Err(Error::unsupported(
                "the font does not allow to embed it in a document",
            ));
        }
        let (head, hhea, post, loca) = (
            self.table(b"head"),
            self.table(b"hhea"),
            self.table(b"post"),
            self.table(b"loca"),
        );
        let units_per = head.u16(18);
        let (glyphs, metrics) = (self.table(b"maxp").u16(4), hhea.u16(34));
        let long_loca = head.u16(50) == 1;
        let entry = if long_loca { 4 } else { 2 };
        if head.len() < 54
            || units_per == 0
            || glyphs == 0
            || metrics == 0
            || metrics > glyphs
            || self.table(b"hmtx").len() < 4 * metrics
            || loca.len() < entry * (glyphs + 1)
        {
            return Err(damaged());
        }
        let place = |g: i64| {
            if long_loca {
                loca.u32(4 * g)
            } else {
                2 * loca.u16(2 * g)
            }
        };
        if (0..glyphs).any(|g| place(g + 1) < place(g)) {
            return Err(damaged()); // else a small font could repeat a large outline
        }
        let scale = |v| scale(v, units_per);
        let (ascent, descent) = (scale(hhea.i16(4)), scale(hhea.i16(6)));
        let has_height = os2.u16(0) >= 2 && os2.i16(88) > 0;
        let cap_height = if has_height {
            scale(os2.i16(88))
        } else {
            ascent
        };
        let rect = [36, 38, 40, 42].map(|at| scale(head.i16(at)));
        let (bold, fixed) = (head.u16(44) & 1 != 0, post.u32(12) != 0);
        let angle = f64::from(post.u32(4) as u32 as i32) / 65536.0;
        let (mut under_at, mut under_size) = (scale(post.i16(8)), scale(post.i16(10)));
        if under_size <= 0 {
            (under_at, under_size) = (-100, 50);
        }
        (self.units_per, self.glyphs, self.metrics, self.long_loca) =
            (units_per, glyphs, metrics, long_loca);
        (self.ascent, self.descent, self.cap_height, self.rect) =
            (ascent, descent, cap_height, rect);
        (self.angle, self.fixed, self.bold) = (angle, fixed, bold);
        (self.under_at, self.under_size) = (under_at, under_size);
        self.ps_name = self.read_name();
        self.find_positions();
        self.find_chars()
    }

    fn table(&self, tag: &[u8; 4]) -> Table<'_> {
        let range = TAGS
            .iter()
            .position(|t| *t == tag)
            .and_then(|i| self.tables.get(i));
        Table(
            range
                .and_then(|range| self.data.get(range.clone()))
                .unwrap_or_default(),
        )
    }

    /// `v` in 1/1000 of the font size.
    pub fn scale(&self, v: i64) -> i64 {
        scale(v, self.units_per)
    }

    /// Picks the Unicode table of the font, the one with all planes when there is one.
    fn find_chars(&mut self) -> Result<(), Error> {
        let cmap = self.table(b"cmap");
        let mut found = None;
        for i in 0..cmap.u16(2) {
            let (platform, encoding, at) = (
                cmap.u16(4 + 8 * i),
                cmap.u16(6 + 8 * i),
                cmap.u32(8 + 8 * i),
            );
            let format = cmap.u16(at);
            match (platform, encoding) {
                (0, 5) => continue,
                (0, _) | (3, 1 | 10) => {}
                _ => continue,
            }
            if format == 12 {
                found = Some((at, true));
                break;
            } else if format == 4 {
                found = Some((at, false));
            }
        }
        (self.chars, self.wide) =
            found.ok_or_else(|| Error::damaged("the font has no Unicode character table"))?;
        Ok(())
    }

    /// The number of the glyph of `c`, or 0 when the font has none.
    pub fn glyph(&self, c: char) -> i64 {
        let (c, t) = (
            i64::from(u32::from(c)),
            self.table(b"cmap").from(self.chars),
        );
        let mut g = 0;
        if self.wide {
            let n = t.u32(12).min(t.len() / 12);
            let i = search(n, |i| t.u32(16 + 12 * i + 4) >= c);
            let at = 16 + 12 * i;
            if i < n && c >= t.u32(at) {
                g = t.u32(at + 8) + c - t.u32(at);
            }
        } else if c <= 0xFFFF {
            let n = t.u16(6) / 2;
            let i = search(n, |i| t.u16(14 + 2 * i) >= c);
            let start = t.u16(16 + 2 * n + 2 * i);
            if i < n && c >= start {
                let (delta, at) = (t.u16(16 + 4 * n + 2 * i), 16 + 6 * n + 2 * i);
                let offset = t.u16(at);
                if offset == 0 {
                    g = (c + delta) & 0xFFFF;
                } else {
                    g = t.u16(at + offset + 2 * (c - start));
                    if g != 0 {
                        g = (g + delta) & 0xFFFF;
                    }
                }
            }
        }
        if g >= self.glyphs { 0 } else { g }
    }

    /// The width of a glyph in 1/1000 of the size.
    pub fn width(&self, glyph: i64) -> i64 {
        self.scale(self.table(b"hmtx").u16(4 * glyph.min(self.metrics - 1)))
    }

    /// The drawing of a glyph.
    pub fn outline(&self, glyph: i64) -> Table<'_> {
        let (glyf, loca) = (self.table(b"glyf"), self.table(b"loca"));
        if self.long_loca {
            return glyf.part(loca.u32(4 * glyph), loca.u32(4 * glyph + 4));
        }
        glyf.part(2 * loca.u16(2 * glyph), 2 * loca.u16(2 * glyph + 2))
    }

    /// A font file with only the glyphs of `used`. The glyphs keep their numbers.
    pub fn subset(&self, used: impl IntoIterator<Item = i64>) -> Vec<u8> {
        let mut keep = BTreeSet::from([0]);
        let mut todo: Vec<i64> = used.into_iter().collect();
        keep.extend(&todo);
        todo.push(0);
        while let Some(g) = todo.pop() {
            for part in parts(self.outline(g)) {
                if part.glyph < self.glyphs && keep.insert(part.glyph) {
                    todo.push(part.glyph);
                }
            }
        }
        let count = keep.last().map_or(1, |last| last + 1);
        let metrics = self.table(b"hmtx");
        let (mut glyf, mut hmtx, mut loca) = (Vec::new(), Vec::new(), Vec::new());
        for g in 0..count {
            loca.extend((glyf.len() as u32).to_be_bytes());
            let (mut advance, mut side) = (0, 0);
            if keep.contains(&g) {
                glyf.extend_from_slice(self.outline(g).0);
                glyf.resize(glyf.len().next_multiple_of(4), 0);
                advance = metrics.u16(4 * g.min(self.metrics - 1));
                side = if g >= self.metrics {
                    metrics.u16(4 * self.metrics + 2 * (g - self.metrics))
                } else {
                    metrics.u16(4 * g + 2)
                };
            }
            hmtx.extend((advance as u16).to_be_bytes());
            hmtx.extend((side as u16).to_be_bytes());
        }
        loca.extend((glyf.len() as u32).to_be_bytes());
        // head without its checksum, which is set below, and with 4 bytes for each glyph in loca
        let head = patched(self.table(b"head"), &[(8, 0), (10, 0), (50, 1)]);
        let hhea = patched(self.table(b"hhea"), &[(34, count as u16)]);
        let maxp = patched(self.table(b"maxp"), &[(4, count as u16)]);
        let mut tables = BTreeMap::from([
            (b"glyf", glyf.as_slice()),
            (b"head", &head),
            (b"hhea", &hhea),
            (b"hmtx", &hmtx),
            (b"loca", &loca),
            (b"maxp", &maxp),
        ]);
        for tag in [b"cvt ", b"fpgm", b"prep"] {
            // the hinting
            let t = self.table(tag).0;
            if !t.is_empty() {
                tables.insert(tag, t);
            }
        }
        join_tables(&tables)
    }

    /// The PostScript name of the font, or "Font".
    fn read_name(&self) -> String {
        let t = self.table(b"name");
        for i in 0..t.u16(2) {
            let at = 6 + 12 * i;
            if t.u16(at + 6) != 6 {
                continue;
            }
            let from = t.u16(4) + t.u16(at + 10);
            let text = t.part(from, from + t.u16(at + 8)).0.iter();
            // this also drops the zero bytes of UTF-16
            let name: String = text
                .filter(|c| c.is_ascii_graphic() && !is_delimiter(**c))
                .map(|c| char::from(*c))
                .collect();
            if !name.is_empty() {
                return name;
            }
        }
        "Font".into()
    }

    /// Finds where the marks go and which letters move closer together.
    fn find_positions(&mut self) {
        let mut kerning = BTreeMap::new();
        let (mut letters, mut marks) = (Vec::new(), Vec::new());
        // None: the font is damaged, and what was found until then is used
        let _ = read_gpos(self.table(b"GPOS"), &mut kerning, &mut letters, &mut marks);
        (self.on_letters, self.on_marks) = (letters, marks);
        self.pairs = kerning.into_values().collect();
        if self.pairs.is_empty() {
            self.find_old_pairs();
        }
    }

    /// How far the origin of a mark is from that of the glyph that it is on. `list` is `on_letters` or `on_marks`.
    pub fn attach(&self, list: &[i64], on: i64, mark: i64) -> Option<(i64, i64)> {
        let gpos = self.table(b"GPOS");
        for &at in list {
            let t = gpos.from(at);
            let Some(m) = covered(t.from(t.u16(2)), mark) else {
                continue;
            };
            let b = covered(t.from(t.u16(4)), on);
            let (marks, classes, anchors) = (t.u16(8), t.u16(6), t.u16(10));
            let class = t.u16(marks + 2 + 4 * m);
            let Some(b) = b.filter(|_| class < classes) else {
                continue;
            };
            let anchor = t.u16(anchors + 2 + 2 * (b * classes + class));
            if anchor == 0 {
                continue;
            }
            let (from, to) = (marks + t.u16(marks + 4 + 4 * m), anchors + anchor);
            return Some((
                self.scale(t.i16(to + 2) - t.i16(from + 2)),
                self.scale(t.i16(to + 4) - t.i16(from + 4)),
            ));
        }
        None
    }

    /// How far the origin of a mark is from that of the letter it is on, as in the glyph `both` that draws the two.
    pub fn place_in(&self, both: i64, letter: i64, mark: i64) -> Option<(i64, i64)> {
        let (mut list, own) = (parts(self.outline(both)), self.outline(mark));
        if both == 0 || own.len() == 0 {
            return None;
        }
        if list.is_empty() {
            // one drawing: the mark and the letter are the lines in it that have their size
            let (drawing, limit) = (lines(self.outline(both)), (own.i16(6) - own.i16(2)) / 4);
            let found = moved(
                [own.i16(2), own.i16(4), own.i16(6), own.i16(8)],
                &drawing,
                limit,
            );
            let mut body = [0; 4];
            let area = |b: [i64; 4]| (b[2] - b[0]) * (b[3] - b[1]);
            for line in lines(self.outline(letter)) {
                if area(line) > area(body) {
                    body = line;
                }
            }
            let (dx, dy) = moved(body, &drawing, limit).unwrap_or_default(); // a narrow letter makes room for the mark
            return found.map(|(x, y)| (self.scale(x - dx), self.scale(y - dy)));
        }
        if matches!(list.as_slice(), [_, second] if second.glyph == letter) {
            list.reverse();
        }
        let [first, second] = list.as_slice() else {
            return None;
        };
        let drawn = self.outline(second.glyph); // often another glyph that looks the same
        if first.glyph != letter || !first.moved || !second.moved || drawn.len() == 0 {
            return None;
        }
        let x = second.x - first.x + drawn.i16(2) - own.i16(2);
        let y = second.y - first.y + drawn.i16(4) - own.i16(4);
        Some((self.scale(x), self.scale(y)))
    }

    /// Reads the table kern.
    fn find_old_pairs(&mut self) {
        let t = self.table(b"kern");
        if t.u16(0) != 0 {
            return;
        }
        let (mut at, mut list) = (4, Vec::new());
        for _ in 0..t.u16(2).min(100) {
            let (size, coverage) = (t.u16(at + 2), t.u16(at + 4));
            if coverage == 1 {
                // format 0: horizontal distances of pairs. The size overflows in fonts with many pairs.
                list.push(at + 6);
            }
            at += size;
        }
        self.old_pairs = list;
    }

    /// How much further apart than their widths two glyphs stand, in 1/1000 of the size. It is mostly negative.
    /// `known` keeps the results.
    pub fn kern(&self, known: &mut HashMap<(i64, i64), i64>, first: i64, second: i64) -> i64 {
        if self.pairs.is_empty() && self.old_pairs.is_empty() {
            return 0;
        }
        if let Some(v) = known.get(&(first, second)) {
            return *v;
        }
        let v = self.scale(self.find_kern(first, second));
        known.insert((first, second), v);
        v
    }

    fn find_kern(&self, first: i64, second: i64) -> i64 {
        let gpos = self.table(b"GPOS");
        for lookup in &self.pairs {
            // the first subtable that knows the pair decides
            let known = lookup
                .iter()
                .find_map(|at| pair_distance(gpos.from(*at), first, second));
            if let Some(v) = known.filter(|v| *v != 0) {
                return v;
            }
        }
        let kern = self.table(b"kern");
        for &at in &self.old_pairs {
            let t = kern.from(at);
            let n = t.u16(0).min((t.len() - 8) / 6);
            let key = first << 16 | second;
            let i = search(n, |i| t.u32(8 + 6 * i) >= key);
            if i < n && t.u32(8 + 6 * i) == key {
                return t.i16(8 + 6 * i + 4);
            }
        }
        0
    }
}

fn scale(v: i64, units_per: i64) -> i64 {
    (v as f64 * 1000.0 / units_per as f64).round() as i64
}

/// A glyph in a composite one.
struct Part {
    glyph: i64,
    x: i64,
    y: i64,
    /// `x` and `y` are all that changes it.
    moved: bool,
}

/// The glyphs that an outline is made of, when it is a composite one.
fn parts(outline: Table<'_>) -> Vec<Part> {
    let mut list = Vec::new();
    if outline.i16(0) >= 0 {
        return list;
    }
    let mut at = 10;
    while at + 4 <= outline.len() {
        let flags = outline.u16(at);
        let glyph = outline.u16(at + 2);
        let (x, y);
        if flags & 1 != 0 {
            // two words instead of two bytes
            (x, y) = (outline.i16(at + 4), outline.i16(at + 6));
            at += 2;
        } else {
            let [a, b] = (outline.u16(at + 4) as u16).to_be_bytes();
            (x, y) = (i64::from(a as i8), i64::from(b as i8));
        }
        list.push(Part {
            glyph,
            x,
            y,
            moved: flags & 2 != 0 && flags & 0xC8 == 0,
        });
        at += 6;
        if flags & 8 != 0 {
            at += 2; // one scale
        } else if flags & 0x40 != 0 {
            at += 4; // x and y scale
        } else if flags & 0x80 != 0 {
            at += 8; // a matrix
        }
        if flags & 0x20 == 0 {
            break; // no more parts
        }
    }
    list
}

/// A copy of a table with other words at some places.
fn patched(t: Table<'_>, words: &[(usize, u16)]) -> Vec<u8> {
    let mut out = t.0.to_vec();
    for (at, v) in words {
        if let Some(to) = out.get_mut(*at..).and_then(|rest| rest.first_chunk_mut()) {
            *to = v.to_be_bytes();
        }
    }
    out
}

fn checksum(data: &[u8]) -> u32 {
    data.chunks(4).fold(0, |sum, word| {
        let mut full = [0; 4];
        for (to, c) in full.iter_mut().zip(word) {
            *to = *c;
        }
        sum.wrapping_add(u32::from_be_bytes(full))
    })
}

fn join_tables(tables: &BTreeMap<&[u8; 4], &[u8]>) -> Vec<u8> {
    let n = tables.len();
    let power = n.ilog2() as usize;
    let mut out = vec![0, 1, 0, 0];
    for v in [n, 16 << power, power, 16 * n - (16 << power)] {
        out.extend((v as u16).to_be_bytes());
    }
    let (mut at, mut head_at) = (12 + 16 * n, 0);
    for (tag, t) in tables {
        if *tag == b"head" {
            head_at = at;
        }
        out.extend(*tag);
        for v in [checksum(t), at as u32, t.len() as u32] {
            out.extend(v.to_be_bytes());
        }
        at += t.len().next_multiple_of(4);
    }
    for t in tables.values() {
        out.extend_from_slice(t);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    let sum = 0xB1B0AFBA_u32.wrapping_sub(checksum(&out));
    if let Some(to) = out
        .get_mut(head_at + 8..)
        .and_then(|rest| rest.first_chunk_mut())
    {
        *to = sum.to_be_bytes();
    }
    out
}

/// Reads the places of the subtables of GPOS: those that kern by the number of their lookup, and those for marks. None
/// when the table is damaged.
fn read_gpos(
    gpos: Table<'_>,
    kerning: &mut BTreeMap<i64, Vec<i64>>,
    letters: &mut Vec<i64>,
    marks: &mut Vec<i64>,
) -> Option<()> {
    let (features, lookups) = (gpos.u16(6), gpos.u16(8));
    let mut seen = HashSet::new();
    let (mut steps, mut subtables) = (0, 0); // a damaged font could repeat its lists
    let mut step = || {
        steps += 1;
        (steps <= 100_000).then_some(())
    };
    for i in 0..gpos.u16(features) {
        let record = features + 2 + 6 * i;
        if !matches!(gpos.part(record, record + 4).0, b"mark" | b"mkmk" | b"kern") {
            continue;
        }
        let feature = features + gpos.u16(record + 4);
        for k in 0..gpos.u16(feature + 2) {
            step()?;
            let index = gpos.u16(feature + 4 + 2 * k);
            if index >= gpos.u16(lookups) || !seen.insert(index) {
                continue;
            }
            let lookup = lookups + gpos.u16(lookups + 2 + 2 * index);
            for n in 0..gpos.u16(lookup + 4) {
                step()?;
                let (mut kind, mut at) = (gpos.u16(lookup), lookup + gpos.u16(lookup + 6 + 2 * n));
                if kind == 9 {
                    // the subtable is far away
                    (kind, at) = (gpos.u16(at + 2), at + gpos.u32(at + 4));
                }
                subtables += 1;
                if subtables > 1000 {
                    return None; // more than any font has: it is damaged
                }
                if at > gpos.len() {
                    continue;
                }
                match kind {
                    2 => kerning.entry(index).or_default().push(at),
                    4 => letters.push(at),
                    6 => marks.push(at),
                    _ => {}
                }
            }
        }
    }
    Some(())
}

/// The index of a glyph in a coverage table.
fn covered(t: Table<'_>, glyph: i64) -> Option<i64> {
    let n = t.u16(2);
    match t.u16(0) {
        1 => {
            let i = search(n, |i| t.u16(4 + 2 * i) >= glyph);
            (i < n && t.u16(4 + 2 * i) == glyph).then_some(i)
        }
        2 => {
            let i = search(n, |i| t.u16(4 + 6 * i + 2) >= glyph);
            let start = t.u16(4 + 6 * i);
            (i < n && glyph >= start).then(|| t.u16(4 + 6 * i + 4) + glyph - start)
        }
        _ => None,
    }
}

/// The boxes (left, bottom, right, top) of the closed lines of a glyph that is not a composite one.
fn lines(outline: Table<'_>) -> Vec<[i64; 4]> {
    read_lines(outline).unwrap_or_default()
}

fn read_lines(outline: Table<'_>) -> Option<Vec<[i64; 4]>> {
    let count = outline.i16(0).max(0);
    let points = (outline.u16(10 + 2 * count - 2) + 1) as usize;
    let mut at = 10 + 2 * count + 2 + outline.u16(10 + 2 * count); // after the hinting
    if count == 0 || points > 4000 || at > outline.len() {
        return None; // so many are not a letter, and take long
    }
    let mut flags = Vec::with_capacity(points);
    while flags.len() < points
        && let Some(flag) = outline.byte(at)
    {
        at += 1;
        let mut times = 1;
        if flag & 8 != 0
            && let Some(more) = outline.byte(at)
        {
            times += usize::from(more);
            at += 1;
        }
        flags.resize(flags.len() + times, flag);
    }
    if flags.len() != points {
        return None;
    }
    let mut read = |short: u8, same: u8| -> Vec<i64> {
        // the numbers of one direction
        let mut v = 0;
        let mut next = |flag: &u8| {
            if flag & short != 0 {
                if let Some(c) = outline.byte(at) {
                    v += if flag & same != 0 {
                        i64::from(c)
                    } else {
                        -i64::from(c)
                    };
                    at += 1;
                }
            } else if flag & same == 0 {
                v += outline.i16(at);
                at += 2;
            }
            v
        };
        flags.iter().map(&mut next).collect()
    };
    let (xs, ys) = (read(2, 16), read(4, 32));
    let (mut list, mut from) = (Vec::new(), 0);
    for i in 0..count {
        let to = (outline.u16(10 + 2 * i) + 1) as usize;
        let (x, y) = (xs.get(from..to)?, ys.get(from..to)?);
        list.push([
            *x.iter().min()?,
            *y.iter().min()?,
            *x.iter().max()?,
            *y.iter().max()?,
        ]);
        from = to;
    }
    Some(list)
}

/// How far `rect` is from the one of `list` with the same size, give or take less than `limit`.
fn moved(rect: [i64; 4], list: &[[i64; 4]], mut limit: i64) -> Option<(i64, i64)> {
    let mut found = None;
    for b in list {
        let (wide, high) = (
            b[2] - b[0] - rect[2] + rect[0],
            b[3] - b[1] - rect[3] + rect[1],
        );
        let off = wide.abs().max(high.abs());
        if off < limit {
            limit = off;
            found = Some((b[0] - rect[0], b[1] - rect[1]));
        }
    }
    found
}

/// The distance of a pair in a subtable of GPOS, when the subtable knows the pair.
fn pair_distance(t: Table<'_>, first: i64, second: i64) -> Option<i64> {
    let index = covered(t.from(t.u16(2)), first)?;
    let size = |format: i64| 2 * i64::from((format & 0xFF).count_ones());
    let format = t.u16(4); // which values a pair has: the distance is the bit 4, after the two of a shift
    let (values, all) = (size(format & 3), size(format) + size(t.u16(6)));
    let distance = |at: i64| {
        if format & 4 == 0 {
            0
        } else {
            t.i16(at + values)
        }
    };
    match t.u16(0) {
        1 => {
            // a list for each first glyph
            let at = t.u16(10 + 2 * index);
            let set = t.from(at);
            let (n, record) = (set.u16(0), 2 + all);
            let i = search(n, |i| set.u16(2 + record * i) >= second);
            (i < n && set.u16(2 + record * i) == second).then(|| distance(at + 2 + record * i + 2))
        }
        2 => {
            // classes of glyphs
            let (a, b) = (
                class_of(t.from(t.u16(8)), first),
                class_of(t.from(t.u16(10)), second),
            );
            (a < t.u16(12) && b < t.u16(14)).then(|| distance(16 + all * (a * t.u16(14) + b)))
        }
        _ => None,
    }
}

/// The class of a glyph in a class definition table.
fn class_of(t: Table<'_>, glyph: i64) -> i64 {
    match t.u16(0) {
        1 => {
            let i = glyph - t.u16(2);
            if (0..t.u16(4)).contains(&i) {
                t.u16(6 + 2 * i)
            } else {
                0
            }
        }
        2 => {
            let n = t.u16(2);
            let i = search(n, |i| t.u16(4 + 6 * i + 2) >= glyph);
            if i < n && glyph >= t.u16(4 + 6 * i) {
                t.u16(4 + 6 * i + 4)
            } else {
                0
            }
        }
        _ => 0,
    }
}
