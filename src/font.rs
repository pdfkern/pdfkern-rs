#![expect(
    clippy::indexing_slicing,
    reason = "the indexes are numbers of fonts of the document and codes below 256"
)]

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sha2::{Digest, Sha256};
use unicode_properties::{GeneralCategoryGroup as Group, UnicodeGeneralCategory};

use crate::core_widths as widths;
use crate::document::Document;
use crate::error::Error;
use crate::object::{Ref, Value, array, dict, name, put, set, string, utf16_be};
use crate::output::Writer;
use crate::sfnt::TrueType;

/// A TrueType font that is read, for [`Document::add_font`]. Many documents and threads can use it at the same time, and it
/// is cheap to clone.
///
/// ```no_run
/// use pdfkern::{Document, Font};
///
/// let font = Font::from_bytes(std::fs::read("DejaVuSans.ttf")?)?;
/// for language in ["en", "de"] {
///     let mut pdf = Document::new("P", "mm", "A4", "");
///     pdf.add_font("dejavu", "", &font);
///     // ...
/// }
/// # Ok::<(), pdfkern::Error>(())
/// ```
#[derive(Clone)]
pub struct Font(pub(crate) Arc<TrueType>);

impl std::fmt::Debug for Font {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Font({})", self.0.ps_name)
    }
}

impl Font {
    /// Reads the content of a TrueType file.
    pub fn from_bytes(data: impl Into<Arc<[u8]>>) -> Result<Font, Error> {
        Ok(Font(Arc::new(TrueType::parse(data.into())?)))
    }
}

/// A font of a document: a TrueType font, or one of the 14 that every PDF viewer has.
pub(crate) struct UsedFont {
    pub ttf: Option<Arc<TrueType>>,
    /// The known results of `TrueType::kern`.
    pub kerned: HashMap<(i64, i64), i64>,
    /// The drawn glyphs of a TrueType font, with the character of each.
    pub used: BTreeMap<i64, char>,
    /// The name of a standard font.
    core: &'static str,
    widths: &'static [u16; 256],
}

/// The name and the widths of a font of every PDF viewer. `key` is that of `font_key`.
fn core_font(key: &str) -> Option<(&'static str, &'static [u16; 256])> {
    Some(match key {
        "courier/" => ("Courier", &widths::COURIER),
        "courier/B" => ("Courier-Bold", &widths::COURIER),
        "courier/I" => ("Courier-Oblique", &widths::COURIER),
        "courier/BI" => ("Courier-BoldOblique", &widths::COURIER),
        "helvetica/" => ("Helvetica", &widths::HELVETICA),
        "helvetica/B" => ("Helvetica-Bold", &widths::HELVETICA_BOLD),
        "helvetica/I" => ("Helvetica-Oblique", &widths::HELVETICA),
        "helvetica/BI" => ("Helvetica-BoldOblique", &widths::HELVETICA_BOLD),
        "times/" => ("Times-Roman", &widths::TIMES),
        "times/B" => ("Times-Bold", &widths::TIMES_BOLD),
        "times/I" => ("Times-Italic", &widths::TIMES_ITALIC),
        "times/BI" => ("Times-BoldItalic", &widths::TIMES_BOLD_ITALIC),
        _ if key.starts_with("symbol/") => ("Symbol", &widths::SYMBOL),
        _ if key.starts_with("zapfdingbats/") => ("ZapfDingbats", &widths::ZAPF_DINGBATS),
        _ => return None,
    })
}

pub(crate) fn font_key(family: &str, style: &str) -> String {
    let style = style.to_uppercase();
    let letters = family.chars().filter(|c| *c != ' ');
    let mut key: String = letters.flat_map(char::to_lowercase).collect();
    if key == "arial" {
        key = "helvetica".into();
    }
    key.push('/');
    key.extend(['B', 'I'].into_iter().filter(|c| style.contains(*c)));
    key
}

impl Document {
    /// Adds a TrueType font from a file of the font folder (see [`new`](Self::new)). The style is "", "B", "I" or "BI".
    /// [`set_font`](Self::set_font) then selects it by family and style.
    pub fn add_utf8_font(&mut self, family: &str, style: &str, file: impl AsRef<Path>) {
        if self.error.is_some() {
            return;
        }
        let path = self.font_dir.join(file);
        match std::fs::read(&path) {
            Ok(data) => self.add_utf8_font_from_bytes(family, style, data),
            Err(e) => self.set_error(
                Error::from(e).within(format_args!("font {family}: {}", path.display())),
            ),
        }
    }

    /// [`add_utf8_font`](Self::add_utf8_font) with the content of the file. With an `Arc`, many documents share it.
    pub fn add_utf8_font_from_bytes(
        &mut self,
        family: &str,
        style: &str,
        data: impl Into<Arc<[u8]>>,
    ) {
        if self.error.is_some() || self.has_ttf(&font_key(family, style)) {
            return;
        }
        match Font::from_bytes(data) {
            Ok(font) => self.add_font(family, style, &font),
            Err(e) => self.set_error(e.within(format_args!("font {family}"))),
        }
    }

    fn has_ttf(&self, key: &str) -> bool {
        let font = self.fonts.get(key);
        font.is_some_and(|f| self.all_fonts[*f].ttf.is_some())
    }

    /// [`add_utf8_font`](Self::add_utf8_font) with a font that is read already. The file of the document has its own copy of
    /// the used glyphs.
    pub fn add_font(&mut self, family: &str, style: &str, font: &Font) {
        let key = font_key(family, style);
        if self.error.is_none() && !self.has_ttf(&key) {
            self.use_font(key, Some(font.0.clone()), ("", &widths::COURIER));
        }
    }

    fn use_font(
        &mut self,
        key: String,
        ttf: Option<Arc<TrueType>>,
        (core, widths): (&'static str, &'static [u16; 256]),
    ) -> usize {
        let number = self.all_fonts.len();
        self.all_fonts.push(UsedFont {
            ttf,
            kerned: HashMap::new(),
            used: BTreeMap::new(),
            core,
            widths,
        });
        self.fonts.insert(key, number);
        number
    }

    /// Sets the families that draw a character which the current font does not have, in this order. A family is used in the
    /// current style, or else in its regular one.
    pub fn set_fallback_fonts(&mut self, families: &[&str]) {
        self.fallback = families.iter().map(|f| (*f).into()).collect();
    }

    /// [`set_fallback_fonts`](Self::set_fallback_fonts) for the text of one family, which then does not use the list of
    /// that method. With it a bold font that is a family of its own gets bold letters. No families gives the other list
    /// back.
    pub fn set_family_fallback_fonts(&mut self, family: &str, families: &[&str]) {
        self.fallback_of.insert(
            font_key(family, ""),
            families.iter().map(|f| (*f).into()).collect(),
        );
    }

    /// Selects a font. The style joins "B" (bold), "I" (italic), "U" (underline) and "S" (strike out). An empty family
    /// keeps the current one, and so does a size of 0. The size is in points.
    ///
    /// Without [`add_utf8_font`](Self::add_utf8_font) there are the standard fonts Courier, Helvetica (or Arial), Times,
    /// Symbol and ZapfDingbats. They have only the characters of Western Europe.
    pub fn set_font(&mut self, family: &str, style: &str, size: f64) {
        if self.error.is_some() {
            return;
        }
        let family = if family.is_empty() {
            self.state.family.clone()
        } else {
            family.into()
        };
        let key = font_key(&family, style);
        let font = match self.fonts.get(&key) {
            Some(font) => *font,
            None => {
                let Some(core) = core_font(&key) else {
                    return self.set_error(format!(
                        "the font {family:?} with the style {style:?} was not added"
                    ));
                };
                self.use_font(key, None, core)
            }
        };
        (self.state.font, self.state.family, self.state.style) =
            (Some(font), family, style.to_uppercase());
        if size > 0.0 {
            self.state.font_size = size;
        }
    }

    /// Changes the style and keeps the family and the size.
    pub fn set_font_style(&mut self, style: &str) {
        self.set_font("", style, 0.0);
    }

    /// Changes the size, in points.
    pub fn set_font_size(&mut self, size: f64) {
        self.state.font_size = size;
    }

    /// Changes the size, in the unit of the document.
    pub fn set_font_unit_size(&mut self, size: f64) {
        self.state.font_size = size * self.k;
    }

    /// Sets the folder of [`add_utf8_font`](Self::add_utf8_font).
    pub fn set_font_location(&mut self, dir: impl Into<PathBuf>) {
        self.font_dir = dir.into();
    }

    /// The family of the current font, as [`set_font`](Self::set_font) got it.
    pub fn get_font_family(&self) -> &str {
        &self.state.family
    }

    /// The style of the current font.
    pub fn get_font_style(&self) -> &str {
        &self.state.style
    }

    /// The size of the font in points and in the unit of the document.
    pub fn get_font_size(&self) -> (f64, f64) {
        (self.state.font_size, self.state.font_size / self.k)
    }
}

/// A character as a font draws it.
#[derive(Clone, Copy)]
pub(crate) struct Char {
    pub r: char,
    /// The place in `all_fonts`.
    pub font: usize,
    pub code: i64,
    /// How far the pen moves, in 1/1000 of the size.
    pub width: i64,
    /// The width that alignment and line breaks use.
    pub count: i64,
    /// The space before it, mostly negative.
    pub kern: i64,
    /// Where it starts in the text.
    pub at: usize,
    /// The part of a table cell that it belongs to.
    pub run: usize,
    /// The number of pages.
    pub alias: bool,
    /// Not drawn.
    pub hidden: bool,
    /// Belongs to the letter before it.
    pub mark: bool,
    /// From the end of the letter to the origin of the mark, in 1/1000 of the size, when it has a place of its own.
    pub placed: Option<(i64, i64)>,
}

impl Char {
    pub fn new(r: char, font: usize) -> Char {
        Char {
            r,
            font,
            code: 0,
            width: 0,
            count: 0,
            kern: 0,
            at: 0,
            run: 0,
            alias: false,
            hidden: false,
            mark: false,
            placed: None,
        }
    }
}

impl Document {
    /// Finds the glyph of `r` in the current font or in a fallback font.
    pub(crate) fn char(&self, r: char) -> Char {
        let font = self.state.font.unwrap_or_default();
        let own = self.char_of(font, r);
        if let Some(c) = own.filter(|c| !self.blank(c)) {
            return c;
        }
        let own_list = self
            .fallback_of
            .get(&font_key(&self.state.family, ""))
            .filter(|list| !list.is_empty());
        for family in own_list.unwrap_or(&self.fallback) {
            let styled = self.fonts.get(&font_key(family, &self.state.style));
            if let Some(f) = styled.or_else(|| self.fonts.get(&font_key(family, "")))
                && let Some(c) = self.char_of(*f, r).filter(|c| !self.blank(c))
            {
                return c;
            }
        }
        own.unwrap_or_else(|| {
            if self.hide_missing {
                return Char {
                    hidden: true,
                    ..Char::new(r, font)
                };
            }
            let mut c = Char::new(r, font); // glyph 0 is the box of a missing character
            let f = &self.all_fonts[font];
            if let Some(ttf) = &f.ttf {
                c.width = ttf.width(0);
            } else {
                (c.code, c.width) = (b'?'.into(), f.widths[usize::from(b'?')].into());
            }
            if !self.tfpdf {
                c.count = c.width;
            }
            c
        })
    }

    /// Reports a character that should be visible but has no outline: some fonts have empty glyphs for the letters that
    /// they do not draw.
    // shortcut: a composite glyph of empty parts is not found, look at its parts when a real font has one.
    fn blank(&self, c: &Char) -> bool {
        self.all_fonts[c.font]
            .ttf
            .as_ref()
            .is_some_and(|ttf| ttf.outline(c.code).i16(0) == 0)
            && matches!(
                c.r.general_category_group(),
                Group::Letter | Group::Number | Group::Punctuation | Group::Symbol
            )
    }

    /// Finds the glyph of `r` in a font.
    pub(crate) fn char_of(&self, font: usize, mut r: char) -> Option<Char> {
        let f = &self.all_fonts[font];
        let mut c = Char::new(r, font);
        if let Some(ttf) = &f.ttf {
            if r == '\t' || r == '\u{A0}' && ttf.glyph(r) == 0 {
                (r, c.r) = (' ', ' ');
            }
            c.code = ttf.glyph(r);
            if c.code == 0 {
                return None;
            }
            c.width = ttf.width(c.code);
        } else {
            let code = if f.has_own_encoding() {
                u8::try_from(r).ok()
            } else {
                win_ansi(r)
            }?;
            (c.code, c.width) = (code.into(), f.widths[usize::from(code)].into());
        }
        c.count = c.width;
        Some(c)
    }
}

/// The characters of the bytes 0x80 to 0x9F.
const WINDOWS_1252: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";

fn win_ansi(r: char) -> Option<u8> {
    match u8::try_from(r) {
        Ok(0x80..0xA0) => None,
        Ok(c) => Some(c),
        Err(_) => (0x80..)
            .zip(WINDOWS_1252.chars())
            .find(|(_, c)| *c == r)
            .map(|(code, _)| code),
    }
}

impl UsedFont {
    fn has_own_encoding(&self) -> bool {
        matches!(self.core, "Symbol" | "ZapfDingbats")
    }

    /// Adds the objects of the font to the file and returns the number of the font.
    pub fn write(&self, w: &mut Writer<'_>) -> Ref {
        let Some(ttf) = &self.ttf else {
            let mut d = dict([
                ("Type", name("Font")),
                ("Subtype", name("Type1")),
                ("BaseFont", name(self.core)),
            ]);
            if !self.has_own_encoding() {
                set(&mut d, "Encoding", name("WinAnsiEncoding"));
            }
            return w.add(d);
        };
        let data = ttf.subset(self.used.keys().copied());
        // the name of a part of a font starts with six letters
        let tag: String = Sha256::digest(&data)
            .iter()
            .take(6)
            .map(|c| char::from(b'A' + c % 26))
            .collect();
        let base = name(format!("{tag}+{}", ttf.ps_name));
        let file = w.add_stream(dict([("Length1", data.len().into())]), Cow::Owned(data));
        let mut flags = 1 << 2; // a font with its own characters
        if ttf.fixed {
            flags |= 1;
        }
        if ttf.angle != 0.0 {
            flags |= 1 << 6;
        }
        let descriptor = w.add(dict([
            ("Type", name("FontDescriptor")),
            ("FontName", base.clone()),
            ("Flags", Value::Int(flags)),
            ("FontBBox", array(ttf.rect)),
            ("ItalicAngle", ttf.angle.into()),
            ("Ascent", ttf.ascent.into()),
            ("Descent", ttf.descent.into()),
            ("CapHeight", ttf.cap_height.into()),
            ("StemV", Value::Int(if ttf.bold { 140 } else { 80 })),
            ("FontFile2", file.into()),
        ]));
        let glyphs: Vec<i64> = self.used.keys().copied().collect();
        let mut widths = Vec::new();
        for run in glyphs.chunk_by(|a, b| a + 1 == *b) {
            widths.push(run[0].into());
            widths.push(array(run.iter().map(|g| ttf.width(*g))));
        }
        let system = [
            ("Registry", string("Adobe")),
            ("Ordering", string("Identity")),
            ("Supplement", Value::Int(0)),
        ];
        let child = w.add(dict([
            ("Type", name("Font")),
            ("Subtype", name("CIDFontType2")),
            ("BaseFont", base.clone()),
            ("FontDescriptor", descriptor.into()),
            ("CIDSystemInfo", dict(system).into()),
            ("CIDToGIDMap", name("Identity")),
            ("DW", ttf.width(0).into()),
            ("W", widths.into()),
        ]));
        let to_unicode = w.add_stream(dict([]), Cow::Owned(self.to_unicode(&glyphs)));
        w.add(dict([
            ("Type", name("Font")),
            ("Subtype", name("Type0")),
            ("BaseFont", base),
            ("Encoding", name("Identity-H")),
            ("DescendantFonts", array([child])),
            ("ToUnicode", to_unicode.into()),
        ]))
    }

    /// The table that a viewer needs to search and copy the text.
    fn to_unicode(&self, glyphs: &[i64]) -> Vec<u8> {
        let mut b = b"/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
            /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
            /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\n\
            endcodespacerange\n"
            .to_vec();
        for part in glyphs.chunks(100) {
            put(&mut b, format_args!("{} beginbfchar\n", part.len()));
            for g in part {
                let text: String = utf16_be(self.used[g].encode_utf8(&mut [0; 4]))
                    .map(|c| format!("{c:02X}"))
                    .collect();
                put(&mut b, format_args!("<{g:04X}> <{text}>\n"));
            }
            b.extend(b"endbfchar\n");
        }
        b.extend(b"endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend");
        b
    }
}
