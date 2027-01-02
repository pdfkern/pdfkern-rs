//! What a program can read of an existing PDF.

use std::sync::Arc;

use crate::document::page_box;
use crate::error::Error;
use crate::filter::image_format;
use crate::object::{Dict, Packed, Value, get};
use crate::source::{Reading, Source, SourceData, SourcePage};

/// An image that a page of a [`Source`] draws.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SourceImage {
    /// Its name in the resources of the page. It is empty for a mask.
    pub name: String,
    /// In pixels.
    pub width: usize,
    /// In pixels.
    pub height: usize,
    /// The bits of each colour of a pixel. A mask that only shows or hides has 1.
    pub bits: u8,
    /// The name of the colour space, such as "DeviceRGB" or "Indexed", or empty when the image has none.
    pub color_space: String,
    /// The format of [`data`](Self::data) when that is not pixels: "DCTDecode" is a JPEG file and "JPXDecode" one of JPEG
    /// 2000.
    pub format: Option<String>,
    /// The transparency.
    pub mask: Option<Box<SourceImage>>,
    source: Source,
    dict: Dict,
    packed: Packed,
}

impl SourceImage {
    /// The rows of pixels from the top, unpacked; each row starts at a byte. With a [`format`](Self::format) it is a file of
    /// that format. An image can have much data, so each call unpacks it again.
    pub fn data(&self) -> Result<Vec<u8>, Error> {
        let (reading, bytes) = (self.source.reading(), self.source.0.bytes(&self.packed));
        Ok(reading.unpack_image(&self.dict, &bytes)?.0)
    }
}

type Read = Reading<Arc<SourceData>>;

impl Source {
    /// A page, the first one being 1.
    fn page(&self, number: usize) -> Result<&SourcePage, Error> {
        let page = number.checked_sub(1).and_then(|i| self.0.pages.get(i));
        page.ok_or_else(|| {
            Error::new(format!(
                "there is no page {number}, the file has {}",
                self.page_count()
            ))
        })
    }

    fn reading(&self) -> Read {
        Reading::new(self.0.clone())
    }

    /// A rectangle of a page, the first one being 1: left, bottom, right and top in points, from the bottom-left corner.
    ///
    /// `kind` is "media" (the paper) or one of [`set_page_box`](crate::Document::set_page_box). None means that the page
    /// does not say it. A page that is turned has the rectangles that it has before.
    pub fn page_box(&self, page: usize, kind: &str) -> Result<Option<[f64; 4]>, Error> {
        let p = self.page(page)?;
        if matches!(kind.to_lowercase().as_str(), "media" | "mediabox") {
            return Ok(Some(p.media));
        }
        let key = page_box(kind)
            .ok_or_else(|| Error::new(format!("the page box {kind:?} is not known")))?;
        if key == "CropBox" {
            return Ok(p.crop);
        }
        let Some(number) = p.number else {
            return Ok(None);
        };
        let reading = self.reading();
        let d = reading.dict(&Value::SrcRef(number))?.unwrap_or_default();
        reading.rect(get(&d, key))
    }

    /// What a page draws, the first one being 1: the operators of PDF, unpacked. Several streams of a page are joined, with
    /// a line feed after each.
    pub fn page_content(&self, page: usize) -> Result<Vec<u8>, Error> {
        let p = self.page(page)?;
        let reading = self.reading();
        let contents = reading.contents(&p.contents)?;
        match contents.single() {
            Some((d, packed)) => reading.unpack(d, &reading.bytes(packed)),
            None => reading.join(&contents),
        }
        .map_err(|e| e.within(format_args!("page {page}")))
    }

    /// The images in the resources of a page, the first one being 1, by name. An image that another drawing of the page
    /// holds, such as an imported page, is not in the list.
    pub fn page_images(&self, page: usize) -> Result<Vec<SourceImage>, Error> {
        let reading = self.reading();
        let mut out = Vec::new();
        self.objects(page, &reading, "Image", |name, d, packed| {
            out.push(self.image(&reading, name, d, packed, true)?);
            Ok(())
        })?;
        Ok(out)
    }

    /// The names of the drawings in the resources of a page, the first one being 1, and what they draw, as in
    /// [`page_content`](Self::page_content). Templates and imported pages are such drawings (form XObjects).
    pub fn page_forms(&self, page: usize) -> Result<Vec<(String, Vec<u8>)>, Error> {
        let reading = self.reading();
        let mut out = Vec::new();
        self.objects(page, &reading, "Form", |name, d, packed| {
            out.push((name, reading.unpack(d, &reading.bytes(packed))?));
            Ok(())
        })?;
        Ok(out)
    }

    /// Calls `take` with the objects of a kind that the page can draw.
    fn objects(
        &self,
        page: usize,
        reading: &Read,
        kind: &str,
        mut take: impl FnMut(String, &Dict, &Packed) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let p = self.page(page)?;
        let resources = reading.dict(&p.resources)?.unwrap_or_default();
        let objects = reading.dict(get(&resources, "XObject"))?;
        for (name, v) in &objects.unwrap_or_default() {
            let name = String::from_utf8_lossy(name).into_owned();
            let place = format!("page {page}: {name}");
            let v = reading.resolve(v).map_err(|e| e.within(&place))?;
            if let Value::Stream(d, packed) = &*v
                && matches!(&*reading.resolve(get(d, "Subtype"))?, Value::Name(n) if n == kind.as_bytes())
            {
                take(name, d, packed).map_err(|e| e.within(&place))?;
            }
        }
        Ok(())
    }

    fn image(
        &self,
        reading: &Read,
        name: String,
        d: &Dict,
        packed: &Packed,
        with_mask: bool,
    ) -> Result<SourceImage, Error> {
        let number = |key| -> Result<Option<usize>, Error> {
            Ok(match *reading.resolve(get(d, key))? {
                Value::Int(n) => usize::try_from(n).ok(),
                _ => None,
            })
        };
        let size = |key| -> Result<usize, Error> {
            number(key)?.ok_or_else(|| Error::damaged("an image has no size"))
        };
        let (width, height) = (size("Width")?, size("Height")?);
        let space = match &*reading.resolve(get(d, "ColorSpace"))? {
            Value::Array(list) => match list.first() {
                Some(v) => reading.resolve(v)?.into_owned(),
                None => Value::Null,
            },
            v => v.clone(),
        };
        let only = *reading.resolve(get(d, "ImageMask"))? == Value::Bool(true);
        let bits = number("BitsPerComponent")?.and_then(|n| u8::try_from(n).ok());
        let mut mask = None;
        if with_mask {
            for key in ["SMask", "Mask"] {
                if mask.is_none()
                    && let Value::Stream(d, packed) = &*reading.resolve(get(d, key))?
                {
                    mask = Some(Box::new(self.image(
                        reading,
                        String::new(),
                        d,
                        packed,
                        false,
                    )?));
                }
            }
        }
        let filters = reading.list(get(d, "Filter"))?;
        let format = match filters.last() {
            Some(v) => image_format(&*reading.resolve(v)?),
            None => None,
        };
        Ok(SourceImage {
            name,
            width,
            height,
            bits: if only { 1 } else { bits.unwrap_or(8) },
            color_space: if let Value::Name(n) = space {
                String::from_utf8_lossy(&n).into_owned()
            } else {
                String::new()
            },
            format: format.map(Into::into),
            mask,
            source: self.clone(),
            dict: d.clone(),
            packed: packed.clone(),
        })
    }

    /// A text of the document information: "Title", "Author", "Subject", "Keywords", "Creator", "Producer", or a date such
    /// as "CreationDate", which looks like "D:20270102120000Z". None means that the file does not say it.
    pub fn info(&self, key: &str) -> Result<Option<String>, Error> {
        let reading = self.reading();
        let d = reading.dict(&self.0.info)?.unwrap_or_default();
        Ok(match &*reading.resolve(get(&d, key))? {
            Value::Str(s) => Some(text(s)),
            _ => None,
        })
    }
}

/// The characters of the bytes 0x18 to 0x1F and 0x80 to 0xA0 of a text, which has no other way to say its letters.
const LOW: &str = "˘ˇˆ˙˝˛˚˜";
const HIGH: &str = "•†‡…—–ƒ⁄‹›−‰„“”‘’‚™ﬁﬂŁŒŠŸŽıłœšž\u{FFFD}€";

/// The byte of a letter in the encoding of PDF for texts.
pub(crate) fn text_byte(c: char) -> Option<u8> {
    let special = (0x18u8..)
        .zip(LOW.chars())
        .chain((0x80..).zip(HIGH.chars()));
    let found = special.into_iter().find(|(_, other)| *other == c);
    found
        .map(|(byte, _)| byte)
        .or_else(|| u8::try_from(c).ok().filter(|b| !(0x80..=0xA0).contains(b)))
}

/// The letters of a text for a reader of the document.
fn text(s: &[u8]) -> String {
    if let Some(wide) = s.strip_prefix(b"\xFE\xFF") {
        let units = wide
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_be_bytes(*b));
        return char::decode_utf16(units)
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
    }
    if let Some(utf8) = s.strip_prefix(b"\xEF\xBB\xBF") {
        return String::from_utf8_lossy(utf8).into_owned();
    }
    let letter = |c: &u8| match c {
        0x18..=0x1F => LOW.chars().nth(usize::from(c - 0x18)),
        0x80..=0xA0 => HIGH.chars().nth(usize::from(c - 0x80)),
        c => Some(char::from(*c)),
    };
    s.iter().filter_map(letter).collect()
}

#[cfg(test)]
mod tests {
    use super::text;

    #[test]
    fn a_text_has_three_encodings() {
        assert_eq!(text(b"a\xFC\x80\x9E\x9F\xA0\x18"), "aü•ž\u{FFFD}€˘");
        assert_eq!(text(b"\xFE\xFF\x04\x1F\xD8\x35\xDD\x38"), "П𝔸");
        assert_eq!(text("\u{FEFF}é".as_bytes()), "é");
    }
}
