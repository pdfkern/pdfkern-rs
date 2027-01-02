use std::collections::BTreeSet;
use std::io::{Cursor, Read, Write};
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;

use flate2::bufread::{DeflateDecoder, ZlibDecoder};
use flate2::write::ZlibEncoder;
use flate2::{Compression, Crc};
use sha2::{Digest, Sha256};

use crate::document::{Document, Resource};
use crate::error::Error;
use crate::filter::{after_head, unfilter_row};
use crate::object::{Dict, Num as N, Ref, Value, array, dict, name, set, string};
use crate::output::Writer;

/// The largest picture that is unpacked in memory. Plain PNG and JPEG files of any size are not.
const MAX_PIXELS: usize = 100_000_000;

/// The largest width of a picture, because some rows of it are in memory.
const MAX_WIDTH: usize = 1 << 20;

/// An image of the document, ready to be written.
pub(crate) struct Picture {
    width: usize,
    height: usize,
    dict: Dict,
    data: Vec<u8>,
    /// The transparency.
    mask: Option<Box<Picture>>,
}

/// An image that is read, for [`Document::add_image`]. Many documents and threads can use it at the same time, and it is
/// cheap to clone.
///
/// ```no_run
/// use pdfkern::{Document, Image, ImageOptions};
///
/// let chart = Image::from_bytes(std::fs::read("chart.png")?)?;
/// for language in ["en", "de"] {
///     let mut pdf = Document::new("P", "mm", "A4", "");
///     pdf.add_page();
///     pdf.add_image("chart", &chart);
///     pdf.image("chart", 20.0, 40.0, 100.0, 0.0, ImageOptions::default());
///     // ...
/// }
/// # Ok::<(), pdfkern::Error>(())
/// ```
#[derive(Clone)]
pub struct Image {
    picture: Arc<Picture>,
    /// The hash of the file.
    sum: [u8; 32],
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Image{:?}", self.size())
    }
}

impl Image {
    /// Reads the content of a PNG, JPEG or GIF file.
    pub fn from_bytes(data: impl Into<Vec<u8>>) -> Result<Image, Error> {
        let data = data.into();
        Ok(Image {
            sum: Sha256::digest(&data).into(),
            picture: Arc::new(read_picture(data)?),
        })
    }

    /// The width and the height in pixels.
    pub fn size(&self) -> (usize, usize) {
        (self.picture.width, self.picture.height)
    }
}

/// An image that was registered.
#[derive(Clone, Copy, Debug)]
pub struct ImageInfo {
    /// The place in the pictures of the document.
    picture: usize,
    width: f64,
    height: f64,
}

impl ImageInfo {
    /// The width of the image at 72 dpi, in the unit of the document.
    pub fn width(&self) -> f64 {
        self.width
    }

    /// The height of the image at 72 dpi, in the unit of the document.
    pub fn height(&self) -> f64 {
        self.height
    }

    /// The width and the height.
    pub fn extent(&self) -> (f64, f64) {
        (self.width, self.height)
    }
}

/// The options of [`Document::image`]. Make them with `..ImageOptions::default()`, as they can get more fields.
#[derive(Clone, Copy, Debug, Default)]
pub struct ImageOptions<'a> {
    /// Draws the image at the current y, breaks the page when it does not fit, and moves the position below it.
    pub flow: bool,
    /// A number of [`Document::add_link`], or 0.
    pub link: usize,
    /// A web address, or empty.
    pub link_str: &'a str,
}

impl Document {
    /// Reads a PNG, JPEG or GIF file. A file is read once, and files with the same content are stored once.
    pub fn register_image(&mut self, file: impl AsRef<Path>) -> Option<ImageInfo> {
        let file = file.as_ref();
        self.register(file, || std::fs::read(file))
    }

    /// Reads an image under a name, which [`image`](Self::image) then takes in place of a file.
    pub fn register_image_reader(
        &mut self,
        name: &str,
        mut reader: impl Read,
    ) -> Option<ImageInfo> {
        self.register(name.as_ref(), || {
            let mut data = Vec::new();
            reader.read_to_end(&mut data).map(|_| data)
        })
    }

    fn register(
        &mut self,
        name: &Path,
        read: impl FnOnce() -> std::io::Result<Vec<u8>>,
    ) -> Option<ImageInfo> {
        if self.error.is_some() {
            return None;
        }
        if let Some(info) = self.images.get(name.as_os_str()) {
            return Some(*info);
        }
        match read()
            .map_err(Error::from)
            .and_then(|data| self.add_picture(data))
        {
            Ok(info) => {
                self.images.insert(name.into(), info);
                Some(info)
            }
            Err(e) => {
                self.set_error(e.within(format_args!("image {}", name.display())));
                None
            }
        }
    }

    fn add_picture(&mut self, data: Vec<u8>) -> Result<ImageInfo, Error> {
        let sum = Sha256::digest(&data).into();
        match self.picture_of.get(&sum) {
            Some(picture) => Ok(self.image_info(*picture)),
            None => {
                let picture = Arc::new(read_picture(data)?);
                Ok(self.use_image(Image { picture, sum }))
            }
        }
    }

    /// Adds an image under a name, which [`image`](Self::image) then takes in place of a file. It is stored once, also when
    /// it has several names. A name that is in use keeps its image.
    pub fn add_image(&mut self, name: &str, image: &Image) -> Option<ImageInfo> {
        if self.error.is_some() {
            return None;
        }
        if let Some(info) = self.get_image_info(name) {
            return Some(info);
        }
        let info = self.use_image(image.clone());
        self.images.insert(name.into(), info);
        Some(info)
    }

    fn use_image(&mut self, image: Image) -> ImageInfo {
        let next = self.pictures.len();
        let picture = *self.picture_of.entry(image.sum).or_insert(next);
        if picture == next {
            self.pictures.push(image.picture);
        }
        self.image_info(picture)
    }

    fn image_info(&self, picture: usize) -> ImageInfo {
        let (width, height) = self
            .pictures
            .get(picture)
            .map_or((0, 0), |p| (p.width, p.height));
        ImageInfo {
            picture,
            width: width as f64 / self.k,
            height: height as f64 / self.k,
        }
    }

    /// A registered image.
    pub fn get_image_info(&self, name: impl AsRef<Path>) -> Option<ImageInfo> {
        self.images.get(name.as_ref().as_os_str()).copied()
    }

    /// Draws a PNG, JPEG or GIF file, or a registered image, with its top-left corner at (x, y).
    ///
    /// Without a width and a height the image has 72 dpi; when only one is 0, it follows from the other. A
    /// negative one gives the dpi: -300.0 is 300 dpi, and -1.0 is 1 dpi, which is huge. Without an x it takes the current position. An x of -1 is a real value:
    /// use None for the current x.
    pub fn image(
        &mut self,
        file: impl AsRef<Path>,
        x: impl Into<Option<f64>>,
        mut y: f64,
        mut w: f64,
        mut h: f64,
        options: ImageOptions<'_>,
    ) {
        let Some(info) = self
            .register_image(file)
            .filter(|_| self.on_page("an image"))
        else {
            return;
        };
        if w < 0.0 {
            w = info.width * 72.0 / -w;
        }
        if h < 0.0 {
            h = info.height * 72.0 / -h;
        }
        if w == 0.0 && h == 0.0 {
            (w, h) = info.extent();
        } else if w == 0.0 {
            w = h * info.width / info.height;
        } else if h == 0.0 {
            h = w * info.height / info.width;
        }
        if options.flow {
            self.break_page(h);
            y = self.setup.y;
            self.setup.y += h;
        }
        let x = x.into().unwrap_or(self.setup.x);
        let id = self.resource(Resource::Picture(info.picture));
        let k = self.k;
        let (wide, high, left, bottom) =
            (N(w * k), N(h * k), N(x * k), N((self.setup.h - y - h) * k));
        self.put(format_args!(
            "q {wide} 0 0 {high} {left} {bottom} cm /{id} Do Q\n"
        ));
        if options.link > 0 || !options.link_str.is_empty() {
            self.put_link(x, y, w, h, options.link, options.link_str);
        }
    }
}

impl Picture {
    pub fn write(&self, w: &mut Writer<'_>) -> Ref {
        let mut d = self.dict.clone();
        set(&mut d, "Type", name("XObject"));
        set(&mut d, "Subtype", name("Image"));
        set(&mut d, "Width", self.width);
        set(&mut d, "Height", self.height);
        if let Some(mask) = &self.mask {
            set(&mut d, "SMask", mask.write(w));
        }
        w.add_packed(d, &self.data)
    }
}

fn cut_off() -> Error {
    Error::damaged("the file ends too early")
}

fn check_size(width: usize, height: usize) -> Result<(), Error> {
    if width == 0 || height == 0 {
        return Err(Error::damaged("the image is empty"));
    }
    if width > MAX_WIDTH {
        return Err(Error::too_large(format!(
            "the image is {width} pixels wide, which is too large"
        )));
    }
    Ok(())
}

/// `check_size` for a picture that is unpacked in memory.
fn check_pixels(width: usize, height: usize) -> Result<(), Error> {
    check_size(width, height)?;
    if width > MAX_PIXELS / height {
        return Err(Error::too_large(format!(
            "the image has {width} x {height} pixels, which is too large"
        )));
    }
    Ok(())
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

pub(crate) fn read_picture(data: Vec<u8>) -> Result<Picture, Error> {
    if data.starts_with(b"\xFF\xD8") {
        read_jpeg(data)
    } else if data.starts_with(PNG) {
        read_png(&data)
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        read_gif(&data)
    } else {
        Err(Error::damaged("not a PNG, JPEG or GIF file"))
    }
}

/// Takes the file as it is: the PDF viewer unpacks the JPEG.
fn read_jpeg(data: Vec<u8>) -> Result<Picture, Error> {
    let (width, height, colors) = jpeg_size(&data)?;
    check_size(width, height)?;
    let tail = data
        .get(data.len().saturating_sub(4096)..)
        .unwrap_or_default();
    if !tail.windows(2).any(|w| w == b"\xFF\xD9") {
        return Err(cut_off());
    }
    let space = match colors {
        1 => "DeviceGray",
        3 => "DeviceRGB",
        _ => "DeviceCMYK",
    };
    let mut d = dict([
        ("Filter", name("DCTDecode")),
        ("BitsPerComponent", Value::Int(8)),
        ("ColorSpace", name(space)),
    ]);
    let head = data.get(..1 << 16).unwrap_or(&data);
    if colors == 4 && head.windows(6).any(|w| w == b"Adobe\0") {
        set(&mut d, "Decode", array([1i64, 0, 1, 0, 1, 0, 1, 0])); // Adobe stores the opposite of each ink
    }
    Ok(Picture {
        width,
        height,
        dict: d,
        data,
        mask: None,
    })
}

/// Reads the head of a JPEG: the width, the height and the number of colours.
fn jpeg_size(data: &[u8]) -> Result<(usize, usize, usize), Error> {
    let wrong = |what: &str| Error::damaged(format!("the JPEG file {what}"));
    let (mut rest, mut jfif, mut size) = (data.get(2..).unwrap_or_default(), false, None);
    loop {
        // what is no marker is skipped, and so are the bytes before a marker that fill
        let at = rest
            .windows(2)
            .position(|w| matches!(w, [0xFF, 1..=0xFE]))
            .ok_or_else(cut_off)?;
        let Some([_, marker, after @ ..]) = rest.get(at..) else {
            return Err(cut_off());
        };
        rest = after;
        match marker {
            0xD0..=0xD7 => continue,
            0xD9 => return Err(wrong("has no picture")),
            0xDA => return size.ok_or_else(|| wrong("has no size")),
            0xC0..=0xC2 | 0xC4 | 0xDB | 0xDD | 0xE0..=0xEF | 0xFE => {}
            _ => return Err(wrong("has an unknown part")),
        }
        let [a, b, after @ ..] = rest else {
            return Err(cut_off());
        };
        let n = usize::from(u16::from_be_bytes([*a, *b]))
            .checked_sub(2)
            .ok_or_else(|| wrong("is damaged"))?;
        let (part, after) = after.split_at_checked(n).ok_or_else(cut_off)?;
        rest = after;
        match marker {
            0xE0 if part.len() >= 5 => jfif = part.starts_with(b"JFIF\0"),
            0xC0..=0xC2 => {
                let &[precision, h1, h0, w1, w0, colors, ref parts @ ..] = part else {
                    return Err(wrong("is damaged"));
                };
                if precision != 8 || !matches!(colors, 1 | 3 | 4) {
                    return Err(wrong("is of a kind that is not supported"));
                }
                let colors = usize::from(colors);
                let (list, _) = parts.as_chunks::<3>();
                let known = |[_, scale, table]: &[u8; 3]| {
                    *table <= 3
                        && [scale >> 4, scale & 15]
                            .iter()
                            .all(|v| matches!(v, 1 | 2 | 4))
                };
                let names: BTreeSet<u8> = list.iter().map(|[name, ..]| *name).collect();
                if size.is_some()
                    || parts.len() != 3 * colors
                    || names.len() != colors
                    || !list.iter().all(known)
                {
                    return Err(wrong("is damaged"));
                }
                if let [[_, a, _], [_, b, _], [_, c, _], [_, d, _]] = list
                    && !(matches!(a, 0x11 | 0x22) && (*b, *c, d) == (0x11, 0x11, a))
                {
                    return Err(wrong("is of a kind that is not supported"));
                }
                size = Some((
                    u16::from_be_bytes([w1, w0]).into(),
                    u16::from_be_bytes([h1, h0]).into(),
                    colors,
                ));
                if jfif {
                    return size.ok_or_else(cut_off);
                }
            }
            _ => {}
        }
    }
}

/// The parts of a PNG.
struct Png {
    width: usize,
    height: usize,
    depth: u8,
    kind: u8,
    interlaced: bool,
    transparent: bool,
    /// All checksums are right.
    sound: bool,
    palette: Vec<u8>,
    /// The packed pixels.
    packed: Vec<u8>,
}

/// The type of a part, its content, whether its checksum is right, and what follows.
type Chunk<'a> = (&'a [u8], &'a [u8], bool, &'a [u8]);

fn chunk(data: &[u8]) -> Result<Chunk<'_>, Error> {
    let (size, rest) = data.split_first_chunk::<4>().ok_or_else(cut_off)?;
    let size = u32::from_be_bytes(*size) as usize;
    let (body, rest) = size
        .checked_add(4)
        .and_then(|n| rest.split_at_checked(n))
        .ok_or_else(cut_off)?;
    let (sum, rest) = rest.split_first_chunk::<4>().ok_or_else(cut_off)?;
    let (kind, content) = body.split_at_checked(4).ok_or_else(cut_off)?;
    let mut crc = Crc::new();
    crc.update(body);
    Ok((kind, content, crc.sum() == u32::from_be_bytes(*sum), rest))
}

fn read_chunks(data: &[u8]) -> Result<Png, Error> {
    let wrong = || Error::damaged("the PNG file is damaged");
    let (kind, head, right, mut rest) = chunk(data.get(PNG.len()..).unwrap_or_default())?;
    let &[
        w3,
        w2,
        w1,
        w0,
        h3,
        h2,
        h1,
        h0,
        depth,
        color,
        method,
        filter,
        interlace,
    ] = head
    else {
        return Err(wrong());
    };
    let known = matches!(
        (color, depth),
        (0, 1 | 2 | 4 | 8 | 16) | (3, 1 | 2 | 4 | 8) | (2 | 4 | 6, 8 | 16)
    );
    if kind != b"IHDR" || !right || !known || method != 0 || filter != 0 || interlace > 1 {
        return Err(wrong());
    }
    let size = |bytes| {
        i32::try_from(u32::from_be_bytes(bytes))
            .ok()
            .and_then(|n| usize::try_from(n).ok())
    };
    let (width, height) = size([w3, w2, w1, w0])
        .zip(size([h3, h2, h1, h0]))
        .ok_or_else(wrong)?;
    check_size(width, height)?;
    let mut png = Png {
        width,
        height,
        depth,
        kind: color,
        interlaced: interlace == 1,
        transparent: false,
        sound: true,
        palette: Vec::new(),
        packed: Vec::new(),
    };
    loop {
        let (kind, content, right, after) = chunk(rest)?;
        rest = after;
        png.sound &= right;
        match kind {
            b"IDAT" => png.packed.extend_from_slice(content),
            b"PLTE" if color == 3 => {
                if !right
                    || content.is_empty()
                    || content.len() % 3 != 0
                    || content.len() / 3 > 1 << depth
                {
                    return Err(wrong());
                }
                png.palette = content.to_vec();
            }
            b"tRNS" => png.transparent = true,
            b"IEND" => break,
            _ => {}
        }
    }
    if png.packed.is_empty() {
        return Err(cut_off());
    }
    if color == 3 && png.palette.is_empty() {
        return Err(wrong());
    }
    Ok(png)
}

/// Takes the packed pixels of a PNG as they are, or splits them row by row when there is an alpha channel, so that a large
/// picture is never in memory as a whole.
fn read_png(data: &[u8]) -> Result<Picture, Error> {
    let png = read_chunks(data)?;
    let (width, height, depth) = (png.width, png.height, png.depth);
    if png.interlaced || png.transparent {
        return decode_png(data, &png);
    }
    let (space, colors) = match (png.kind, depth) {
        (0, _) => (name("DeviceGray"), 1),
        (2, _) => (name("DeviceRGB"), 3),
        (3, _) => {
            let last = Value::from(png.palette.len() / 3 - 1);
            (
                Value::Array(vec![
                    name("Indexed"),
                    name("DeviceRGB"),
                    last,
                    string(&png.palette),
                ]),
                1,
            )
        }
        (4, 8) => return split_png(&png, 1),
        (6, 8) => return split_png(&png, 3),
        _ => return decode_png(data, &png),
    };
    check_rows(
        &png.packed,
        (width * usize::from(depth) * colors).div_ceil(8) + 1,
        height,
    )?;
    let depth = Value::Int(depth.into());
    let parms = png_rows(colors, depth.clone(), width);
    let dict = dict([
        ("Filter", name("FlateDecode")),
        ("ColorSpace", space),
        ("BitsPerComponent", depth),
        ("DecodeParms", parms),
    ]);
    Ok(Picture {
        width,
        height,
        dict,
        data: png.packed,
        mask: None,
    })
}

/// The parameters of a stream whose rows have the filters of PNG.
fn png_rows(colors: usize, depth: Value, width: usize) -> Value {
    dict([
        ("Predictor", Value::Int(15)),
        ("Colors", colors.into()),
        ("BitsPerComponent", depth),
        ("Columns", width.into()),
    ])
    .into()
}

/// The error of an unpacker that reads from memory: nothing but the data can be wrong.
fn unpacking(e: std::io::Error) -> Error {
    Error::damaged(e.to_string())
}

/// Reports packed pixels that are damaged. The viewer would show an empty place.
fn check_rows(packed: &[u8], size: usize, rows: usize) -> Result<(), Error> {
    let mut z = ZlibDecoder::new(packed);
    let want = size as u64 * rows as u64;
    if std::io::copy(&mut z.by_ref().take(want), &mut std::io::sink()).map_err(unpacking)? < want {
        return Err(cut_off());
    }
    std::io::copy(&mut z.take(1), &mut std::io::sink()).map_err(unpacking)?; // this compares the checksum
    Ok(())
}

/// Packs the colours (1 or 3 for each pixel) and the alpha channel of a PNG in two streams. The filters of PNG work on each
/// channel alone, so the rows stay filtered, which usually packs better.
fn split_png(png: &Png, colors: usize) -> Result<Picture, Error> {
    let mut z = DeflateDecoder::new(after_head(&png.packed)?); // without the checksum, as the Go library
    let mut row = vec![0; (colors + 1) * png.width];
    let (mut plain, mut above) = (vec![0; png.width], vec![0; png.width]); // alpha without a filter, as long as all is opaque
    let mut opaque = true;
    pack_rows(png.width, png.height, colors, true, |color, alpha| {
        let mut filter = [0];
        z.read_exact(&mut filter).map_err(unpacking)?;
        z.read_exact(&mut row).map_err(unpacking)?;
        let [filter] = filter;
        if filter > 4 {
            return Err(Error::damaged(format!(
                "the row filter {filter} does not exist"
            )));
        }
        let (Some((first_color, color)), Some((first_alpha, alpha))) =
            (color.split_first_mut(), alpha.split_first_mut())
        else {
            return Err(cut_off());
        };
        (*first_color, *first_alpha) = (filter, filter);
        if colors == 3 {
            let (pixels, colors) = (row.as_chunks::<4>().0, color.as_chunks_mut::<3>().0);
            for ((&[r, g, b, a], c), to) in pixels.iter().zip(colors).zip(&mut *alpha) {
                (*c, *to) = ([r, g, b], a);
            }
        } else {
            let pixels = row.as_chunks::<2>().0;
            for ((&[gray, a], c), to) in pixels.iter().zip(color).zip(&mut *alpha) {
                (*c, *to) = (gray, a);
            }
        }
        if opaque {
            plain.copy_from_slice(alpha);
            unfilter_row(filter, &mut plain, &above, 1)?;
            opaque = all_opaque(&plain);
            std::mem::swap(&mut plain, &mut above);
        }
        Ok(opaque)
    })
}

fn all_opaque(alpha: &[u8]) -> bool {
    alpha.iter().all(|a| *a == 255)
}

/// Makes a picture. `next` gives the colours and the alpha values of one row after the other, and whether the row is opaque.
/// Filtered rows begin with the number of their PNG filter.
fn pack_rows(
    width: usize,
    height: usize,
    colors: usize,
    filtered: bool,
    mut next: impl FnMut(&mut [u8], &mut [u8]) -> Result<bool, Error>,
) -> Result<Picture, Error> {
    // the flat areas of a chart are much larger with level 6
    let packer = || ZlibEncoder::new(Vec::new(), Compression::new(7));
    let (mut color, mut alpha) = (packer(), packer());
    let extra = usize::from(filtered);
    let (mut row_color, mut row_alpha) = (vec![0; extra + colors * width], vec![0; extra + width]);
    let mut opaque = true;
    for _ in 0..height {
        opaque &= next(&mut row_color, &mut row_alpha)?;
        color.write_all(&row_color)?;
        alpha.write_all(&row_alpha)?;
    }
    let picture = |space, colors: usize, data, mask| {
        let mut d = dict([
            ("Filter", name("FlateDecode")),
            ("ColorSpace", name(space)),
            ("BitsPerComponent", Value::Int(8)),
        ]);
        if filtered {
            set(
                &mut d,
                "DecodeParms",
                png_rows(colors, Value::Int(8), width),
            );
        }
        Picture {
            width,
            height,
            dict: d,
            data,
            mask,
        }
    };
    let alpha = alpha.finish()?;
    let mask = (!opaque).then(|| Box::new(picture("DeviceGray", 1, alpha, None)));
    Ok(picture(
        if colors == 1 {
            "DeviceGray"
        } else {
            "DeviceRGB"
        },
        colors,
        color.finish()?,
        mask,
    ))
}

/// `pack_rows` for pixels that are in memory. `convert` makes red, green, blue and alpha of the bytes of one.
fn pack_pixels(
    (width, height): (usize, usize),
    pixels: &[u8],
    step: usize,
    convert: impl Fn(&[u8]) -> [u8; 4],
) -> Result<Picture, Error> {
    check_pixels(width, height)?;
    let mut rows = pixels.chunks_exact(width * step);
    pack_rows(width, height, 3, false, |color, alpha| {
        let row = rows.next().ok_or_else(cut_off)?;
        for ((pixel, c), to) in row
            .chunks_exact(step)
            .zip(color.as_chunks_mut::<3>().0)
            .zip(&mut *alpha)
        {
            let [r, g, b, a] = convert(pixel);
            (*c, *to) = ([r, g, b], a);
        }
        Ok(all_opaque(alpha))
    })
}

/// Makes a picture of pixels with red, green, blue and alpha.
#[cfg(feature = "svg")]
pub(crate) fn rgba_picture(size: (usize, usize), pixels: &[u8]) -> Result<Picture, Error> {
    // what is clear is white: a viewer that makes the picture smaller mixes it into the edges
    pack_pixels(size, pixels, 4, |p| match *p {
        [r, g, b, a] if a > 0 => [r, g, b, a],
        _ => [255, 255, 255, 0],
    })
}

/// Reads the kinds of PNG that cannot be taken as they are.
fn decode_png(data: &[u8], png: &Png) -> Result<Picture, Error> {
    check_pixels(png.width, png.height)?;
    if !png.sound {
        return Err(Error::damaged("the PNG file has a wrong checksum"));
    }
    let wrong = |e: png::DecodingError| Error::damaged(e.to_string());
    let mut decoder =
        png::Decoder::new_with_limits(Cursor::new(data), png::Limits { bytes: 1 << 30 });
    decoder.ignore_checksums(false);
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(wrong)?;
    check_end(png)?;
    let mut pixels = vec![
        0;
        reader
            .output_buffer_size()
            .ok_or_else(|| Error::too_large("the image is too large"))?
    ];
    let info = reader.next_frame(&mut pixels).map_err(wrong)?;
    let size = (info.width as usize, info.height as usize);
    if info.bit_depth == png::BitDepth::Sixteen {
        return pack_pixels(size, &pixels, 2 * info.color_type.samples(), |p| {
            let (parts, _) = p.as_chunks::<2>();
            narrow(spread(
                parts.iter().map(|b| u16::from_be_bytes(*b)),
                u16::MAX,
            ))
        });
    }
    pack_pixels(size, &pixels, info.color_type.samples(), |p| {
        spread(p.iter().copied(), u8::MAX)
    })
}

/// Reports that the packed pixels of a PNG are more than the picture has, or that their checksum is wrong.
fn check_end(png: &Png) -> Result<(), Error> {
    let parts = match png.kind {
        2 => 3,
        4 => 2,
        6 => 4,
        _ => 1,
    };
    // an interlaced picture is seven small ones: where each starts and its steps, across and down
    let passes: &[[usize; 4]] = if png.interlaced {
        &[
            [0, 8, 0, 8],
            [4, 8, 0, 8],
            [0, 4, 4, 8],
            [2, 4, 0, 4],
            [0, 2, 2, 4],
            [1, 2, 0, 2],
            [0, 1, 1, 2],
        ]
    } else {
        &[[0, 1, 0, 1]]
    };
    let mut want = 0;
    for [left, right, top, down] in passes {
        let width = png.width.saturating_sub(*left).div_ceil(*right);
        let height = png.height.saturating_sub(*top).div_ceil(*down);
        if width > 0 {
            let row = (width * parts * usize::from(png.depth)).div_ceil(8) + 1;
            want += (row * height) as u64;
        }
    }
    let z = ZlibDecoder::new(png.packed.as_slice());
    if std::io::copy(&mut z.take(want + 1), &mut std::io::sink()).map_err(unpacking)? != want {
        return Err(Error::damaged(
            "the PNG file has too many or too few pixels",
        ));
    }
    Ok(())
}

/// Red, green, blue and alpha of a pixel that has 1 to 4 parts. `full` is the alpha of one without.
fn spread<T: Copy + Default>(mut parts: impl ExactSizeIterator<Item = T>, full: T) -> [T; 4] {
    let n = parts.len();
    let mut next = || parts.next().unwrap_or_default();
    let first = next();
    let [green, blue] = if n > 2 { [next(), next()] } else { [first; 2] };
    [
        first,
        green,
        blue,
        if n.is_multiple_of(2) { next() } else { full },
    ]
}

/// 8 bits of 16, rounded as if the colours were multiplied with the alpha value in between.
fn narrow([r, g, b, a]: [u16; 4]) -> [u8; 4] {
    let alpha = u32::from(a);
    let part = |c: u16| {
        let c = u32::from(c);
        let c = match alpha {
            0 => 0,
            0xFFFF => c,
            _ => c * alpha / 0xFFFF * 0xFFFF / alpha,
        };
        (c >> 8) as u8
    };
    [part(r), part(g), part(b), (a >> 8) as u8]
}

/// Takes the first picture of a GIF.
fn read_gif(data: &[u8]) -> Result<Picture, Error> {
    let wrong = |e: gif::DecodingError| Error::damaged(e.to_string());
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::Indexed);
    options.check_frame_consistency(true);
    if let Some(most) = NonZeroU64::new(MAX_PIXELS as u64) {
        options.set_memory_limit(gif::MemoryLimit::Bytes(most));
    }
    let mut decoder = options.read_info(data).map_err(wrong)?;
    check_pixels(decoder.width().into(), decoder.height().into())?;
    let frame = decoder
        .next_frame_info()
        .map_err(wrong)?
        .ok_or_else(|| Error::damaged("the image is empty"))?;
    let size = (frame.width.into(), frame.height.into());
    let clear = frame.transparent.map(usize::from);
    let mut pixels = vec![0; decoder.buffer_size()];
    decoder.read_into_buffer(&mut pixels).map_err(wrong)?;
    let (colors, _) = decoder.palette().map_err(wrong)?.as_chunks::<3>();
    let known = colors.len().max(clear.map_or(0, |c| c + 1)); // some files have a transparent colour after the last one
    if pixels.iter().any(|c| usize::from(*c) >= known) {
        return Err(Error::damaged("the GIF file has a pixel without a colour"));
    }
    pack_pixels(size, &pixels, 1, |p| {
        let at = p.first().copied().map(usize::from);
        match at
            .filter(|at| Some(*at) != clear)
            .and_then(|at| colors.get(at))
        {
            Some([r, g, b]) => [*r, *g, *b, u8::MAX],
            None => [0; 4],
        }
    })
}
