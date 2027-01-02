use std::io::Write;
use std::ops::Deref;

use flate2::write::ZlibEncoder;
use flate2::{Compression, Decompress, FlushDecompress, Status};

use crate::error::Error;
use crate::lexer::unhex;
use crate::object::{Dict, Value, get};
use crate::source::{Reading, SourceData};

/// The largest size of one unpacked stream of a source file.
pub(crate) const MAX_UNPACKED: usize = 256 << 20;

/// Compresses data for a FlateDecode stream.
pub(crate) fn pack(data: &[u8]) -> Vec<u8> {
    let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
    let _ = z.write_all(data); // a Vec does not fail
    z.finish().unwrap_or_default()
}

impl<S: Deref<Target = SourceData>> Reading<S> {
    /// Undoes the filters of a stream.
    pub fn unpack(&self, d: &Dict, packed: &[u8]) -> Result<Vec<u8>, Error> {
        match self.unpack_image(d, packed)? {
            (data, None) => Ok(data),
            (_, Some(filter)) => Err(unknown(filter)),
        }
    }

    /// Undoes the filters of a stream up to one that is a format for images, and returns its name.
    pub fn unpack_image(
        &self,
        d: &Dict,
        packed: &[u8],
    ) -> Result<(Vec<u8>, Option<&'static str>), Error> {
        let params = self.list(get(d, "DecodeParms"))?;
        let filters = self.list(get(d, "Filter"))?;
        if filters.len() > 10 {
            return Err(Error::damaged("a stream has too many filters"));
        }
        if filters.is_empty() {
            // many names can refer to one stream
            self.unpacked.set(self.unpacked.get() + packed.len());
            if self.unpacked.get() > MAX_UNPACKED {
                return Err(Error::too_large("the streams are too large"));
            }
        }
        let mut data = packed.to_vec();
        for (i, filter) in filters.iter().enumerate() {
            let parms = match params.get(i) {
                Some(v) => self.dict(v)?.unwrap_or_default(),
                None => Dict::new(),
            };
            let filter = self.resolve(filter)?;
            if i + 1 == filters.len()
                && let Some(format) = image_format(&filter)
            {
                return Ok((data, Some(format)));
            }
            let Value::Name(filter) = &*filter else {
                return Err(Error::damaged("a filter has no name"));
            };
            data = match filter.as_slice() {
                b"FlateDecode" | b"Fl" => self.unpredict(inflate(&data)?, &parms)?,
                b"ASCIIHexDecode" | b"AHx" => unhex(before(&data, b">"))?,
                b"ASCII85Decode" | b"A85" => {
                    let text = data.trim_ascii();
                    unascii85(before(text.strip_prefix(b"<~").unwrap_or(text), b"~>"))?
                }
                _ => return Err(unknown(&String::from_utf8_lossy(filter))),
            };
            self.unpacked.set(self.unpacked.get() + data.len());
            if i + 1 < filters.len() {
                self.wasted.set(self.wasted.get() + data.len()); // the next filter may cut it off
            }
            if self.unpacked.get().max(self.wasted.get()) > MAX_UNPACKED {
                return Err(Error::too_large("the streams are too large"));
            }
        }
        Ok((data, None))
    }

    /// Undoes the row filters that a Flate stream may have.
    fn unpredict(&self, mut data: Vec<u8>, parms: &Dict) -> Result<Vec<u8>, Error> {
        let number = |key, standard| match self.resolve(get(parms, key)).as_deref() {
            Ok(Value::Int(n)) => *n,
            _ => standard,
        };
        let predictor = number("Predictor", 1);
        if predictor == 1 {
            return Ok(data);
        }
        let (colors, bits, columns) = (
            number("Colors", 1),
            number("BitsPerComponent", 8),
            number("Columns", 1),
        );
        if predictor < 10
            || !(1..=32).contains(&colors)
            || !(1..=16).contains(&bits)
            || !(1..=1 << 24).contains(&columns)
        {
            return Err(Error::unsupported(format!(
                "the predictor {predictor} is not supported"
            )));
        }
        let size = ((colors * bits * columns + 7) / 8) as usize;
        let step = (colors * bits / 8).max(1) as usize;
        let mut out = Vec::with_capacity(data.len());
        let first = vec![0; size.min(data.len())];
        for row in data.chunks_mut(size + 1) {
            let Some((filter, row)) = row.split_first_mut().filter(|(_, row)| !row.is_empty())
            else {
                break;
            };
            let above = out
                .len()
                .checked_sub(size)
                .and_then(|at| out.get(at..))
                .unwrap_or(&first);
            unfilter_row(*filter, row, above, step)?;
            out.extend_from_slice(row);
        }
        Ok(out)
    }
}

/// The name of a filter that is a format for images.
pub(crate) fn image_format(filter: &Value) -> Option<&'static str> {
    let Value::Name(filter) = filter else {
        return None;
    };
    Some(match filter.as_slice() {
        b"DCTDecode" | b"DCT" => "DCTDecode",
        b"JPXDecode" => "JPXDecode",
        b"CCITTFaxDecode" | b"CCF" => "CCITTFaxDecode",
        b"JBIG2Decode" => "JBIG2Decode",
        _ => return None,
    })
}

fn unknown(filter: &str) -> Error {
    Error::unsupported(format!("the filter {filter} is not supported"))
}

/// What comes before the first `end`.
fn before<'a>(data: &'a [u8], end: &[u8]) -> &'a [u8] {
    let at = data.windows(end.len()).position(|w| w == end);
    at.and_then(|at| data.get(..at)).unwrap_or(data)
}

/// The packed data of a zlib stream: what comes after its head.
pub(crate) fn after_head(data: &[u8]) -> Result<&[u8], Error> {
    match data {
        [method, flags, packed @ ..]
            if method & 15 == 8
                && method >> 4 <= 7
                && flags & 0x20 == 0
                && u16::from_be_bytes([*method, *flags]) % 31 == 0 =>
        {
            Ok(packed)
        }
        _ => Err(damaged()),
    }
}

fn damaged() -> Error {
    Error::damaged("a packed stream is damaged")
}

/// Unpacks a zlib stream. A missing or wrong checksum is accepted, and so is a stream that ends too early: other readers
/// do the same.
fn inflate(data: &[u8]) -> Result<Vec<u8>, Error> {
    let packed = after_head(data)?;
    let mut z = Decompress::new(false);
    let mut out = Vec::new();
    loop {
        if out.len() == out.capacity() {
            let room = MAX_UNPACKED + 1 - out.len();
            out.reserve_exact(out.len().max(32 << 10).min(room));
        }
        let (read, written) = (z.total_in(), z.total_out());
        let rest = packed.get(read as usize..).unwrap_or_default();
        let status = z
            .decompress_vec(rest, &mut out, FlushDecompress::None)
            .map_err(|_| damaged())?;
        if out.len() > MAX_UNPACKED {
            return Err(Error::too_large("a stream is too large"));
        }
        let ended = status == Status::StreamEnd;
        if ended || z.total_in() == read && z.total_out() == written {
            let sum = packed
                .get(z.total_in() as usize..)
                .and_then(|rest| rest.get(..4));
            if out.is_empty() && !(ended && sum == Some(&[0, 0, 0, 1])) {
                return Err(damaged());
            }
            return Ok(out);
        }
    }
}

fn unascii85(text: &[u8]) -> Result<Vec<u8>, Error> {
    let wrong = || Error::damaged("an ASCII85 stream is damaged");
    let mut out = Vec::with_capacity(text.len() / 5 * 4 + 4);
    let (mut v, mut digits) = (0u32, 0);
    for &c in text {
        match c {
            0..=b' ' => continue,
            b'z' if digits == 0 => {
                out.extend([0; 4]);
                continue;
            }
            b'!'..=b'u' => v = v.wrapping_mul(85).wrapping_add(u32::from(c - b'!')),
            _ => return Err(wrong()),
        }
        digits += 1;
        if digits == 5 {
            out.extend(v.to_be_bytes());
            (v, digits) = (0, 0);
        }
    }
    if digits == 1 {
        return Err(wrong());
    }
    if digits > 1 {
        for _ in digits..5 {
            v = v.wrapping_mul(85).wrapping_add(84);
        }
        out.extend(v.to_be_bytes().iter().take(digits - 1));
    }
    Ok(out)
}

/// Undoes the PNG filter of a row. `above` is the row before it and at least as long, `step` the bytes of a pixel.
#[expect(
    clippy::indexing_slicing,
    reason = "all indexes are below the length of the row"
)]
pub(crate) fn unfilter_row(
    filter: u8,
    row: &mut [u8],
    above: &[u8],
    step: usize,
) -> Result<(), Error> {
    let above = &above[..row.len()];
    match filter {
        0 => {}
        1 => {
            for i in step..row.len() {
                row[i] = row[i].wrapping_add(row[i - step]);
            }
        }
        2 => {
            for (c, up) in row.iter_mut().zip(above) {
                *c = c.wrapping_add(*up);
            }
        }
        3 => {
            for i in 0..row.len() {
                let left = if i >= step { row[i - step] } else { 0 };
                row[i] = row[i].wrapping_add(((u16::from(left) + u16::from(above[i])) / 2) as u8);
            }
        }
        4 => {
            for i in 0..row.len() {
                let (left, corner) = if i >= step {
                    (row[i - step], above[i - step])
                } else {
                    (0, 0)
                };
                row[i] = row[i].wrapping_add(paeth(left, above[i], corner));
            }
        }
        _ => {
            return Err(Error::damaged(format!(
                "the row filter {filter} does not exist"
            )));
        }
    }
    Ok(())
}

fn paeth(left: u8, up: u8, corner: u8) -> u8 {
    let (l, u, c) = (i16::from(left), i16::from(up), i16::from(corner));
    let p = l + u - c;
    let (dl, du, dc) = ((p - l).abs(), (p - u).abs(), (p - c).abs());
    if dl <= du && dl <= dc {
        left
    } else if du <= dc {
        up
    } else {
        corner
    }
}
