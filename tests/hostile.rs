//! Small files must not take much memory or time. One test, because the memory is counted for the whole program.

use std::io::Write;
use std::time::{Duration, Instant};

use flate2::{Compression, write::ZlibEncoder};
use pdfkern::{Document, Error, Source};

#[global_allocator]
static MEMORY: peak_alloc::PeakAlloc = peak_alloc::PeakAlloc;

const CATALOG: &str = "<</Type/Catalog/Pages 2 0 R>>";
const ONE_PAGE: &str = "<</Type/Pages/Kids[3 0 R]/Count 1/MediaBox[0 0 300 300]>>";

fn pack(data: &[u8]) -> Vec<u8> {
    let mut w = ZlibEncoder::new(Vec::new(), Compression::default());
    w.write_all(data).unwrap();
    w.finish().unwrap()
}

/// A PDF of the objects, numbered from 1. The first is the catalog.
fn file(objects: &[&str]) -> Vec<u8> {
    let (mut b, mut table) = (String::from("%PDF-1.4\n"), String::new());
    for (i, o) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", b.len());
        b += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
    }
    let (size, start) = (objects.len() + 1, b.len());
    b += &format!(
        "xref\n0 {size}\n0000000000 65535 f \n{table}trailer\n<</Size {size}/Root 1 0 R>>\n"
    );
    (b + &format!("startxref\n{start}\n%%EOF\n")).into_bytes()
}

/// Ends a PDF with a cross-reference stream as object `n`.
fn xref_stream(mut b: Vec<u8>, n: usize, d: &str, rows: &[u8]) -> Vec<u8> {
    let (start, size) = (b.len(), rows.len());
    b.extend(
        format!(
            "{n} 0 obj\n<</Type/XRef/Root 1 0 R/Filter/FlateDecode{d}/Length {size}>>\nstream\n"
        )
        .bytes(),
    );
    b.extend(rows);
    b.extend(format!("\nendstream\nendobj\nstartxref\n{start}\n%%EOF\n").bytes());
    b
}

/// A PDF whose objects 1 to `n` are in the object stream 900.
fn object_stream(filter: &str, starts: impl Fn(usize) -> usize, n: usize, body: &str) -> Vec<u8> {
    let head: String = (0..n)
        .map(|i| format!("{} {} ", i + 1, starts(i)))
        .collect();
    let data = pack((head.clone() + body).as_bytes());
    let mut b = b"%PDF-1.5\n".to_vec();
    let at = b.len() as u8;
    let (first, size) = (head.len(), data.len());
    b.extend(
        format!(
            "900 0 obj\n<</Type/ObjStm/N {n}/First {first}/Filter{filter}/Length {size}>>\nstream\n"
        )
        .bytes(),
    );
    b.extend(data);
    b.extend(b"\nendstream\nendobj\n");
    let mut rows = [2, 0, 0, 3, 0x84, 0].repeat(n);
    rows.extend([1, 0, 0, 0, at, 0]);
    xref_stream(
        b,
        901,
        &format!("/W[1 4 1]/Index[1 {n} 900 1]"),
        &pack(&rows),
    )
}

/// Zeros, packed.
fn zeros(mb: usize) -> Vec<u8> {
    let mut w = ZlibEncoder::new(Vec::new(), Compression::fast());
    for _ in 0..mb {
        w.write_all(&[0; 1 << 20]).unwrap();
    }
    w.finish().unwrap()
}

/// A PDF with a page that uses 20,000 objects. Each has all the later ones in a string or a comment.
fn nested(before: &str, after: &str) -> Vec<u8> {
    const N: usize = 20_000;
    let (mut b, mut table) = (String::from("%PDF-1.4\n"), String::new());
    let refs: String = (0..N).map(|i| format!("{} 0 R ", i + 4)).collect();
    let page = format!("<</Type/Page/Resources<</A[{refs}]>>>>");
    for (i, o) in [CATALOG, ONE_PAGE, &page].iter().enumerate() {
        table += &format!("{:010} 00000 n \n", b.len());
        b += &format!("{} 0 obj{o}endobj\n", i + 1);
    }
    for i in 0..N {
        table += &format!("{:010} 00000 n \n", b.len());
        b += &format!("{} 0 obj{before}", i + 4);
    }
    b += after;
    let (size, start) = (N + 4, b.len() + 1);
    b += &format!("\nxref\n0 {size}\n0000000000 65535 f \n{table}trailer\n<</Root 1 0 R>>\n");
    (b + &format!("startxref\n{start}\n%%EOF\n")).into_bytes()
}

/// A PNG that says it is 200,000,000 pixels wide.
fn wide_png() -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8], data: &[u8]| {
        let body = [kind, data].concat();
        let mut sum = flate2::Crc::new();
        sum.update(&body);
        b.extend((data.len() as u32).to_be_bytes());
        b.extend(body);
        b.extend(sum.sum().to_be_bytes());
    };
    chunk(
        b"IHDR",
        &[
            &200_000_000u32.to_be_bytes()[..],
            &[0, 0, 0, 1, 8, 6, 0, 0, 0],
        ]
        .concat(),
    );
    chunk(b"IDAT", &pack(&[0; 1000]));
    chunk(b"IEND", b"");
    b
}

/// A font in which each second glyph is all outlines.
fn repeating_font() -> Vec<u8> {
    let mut font = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/conformance/in/DejaVuSans.ttf"
    ))
    .unwrap();
    let number = |at: usize| u32::from_be_bytes(font[at..at + 4].try_into().unwrap());
    let table = |tag: &[u8]| {
        let at = (12..)
            .step_by(16)
            .find(|at| &font[*at..at + 4] == tag)
            .unwrap();
        (number(at + 8) as usize, number(at + 12))
    };
    let ((loca, size), (_, outlines)) = (table(b"loca"), table(b"glyf"));
    for g in 0..size as usize / 4 {
        font[loca + 4 * g..][..4].copy_from_slice(&(g as u32 % 2 * outlines).to_be_bytes());
    }
    font
}

/// A picture of 25 megapixels with a hole.
fn large_png() -> Vec<u8> {
    let mut b = Vec::new();
    let mut encoder = png::Encoder::new(&mut b, 5000, 5000);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    let mut rows = writer.stream_writer().unwrap();
    for y in 0..5000u32 {
        let row: Vec<u8> = (0..5000u32)
            .flat_map(|x| [x as u8, y as u8, 90, if x + y == 0 { 0 } else { 255 }])
            .collect();
        rows.write_all(&row).unwrap();
    }
    rows.finish().unwrap();
    writer.finish().unwrap();
    b
}

fn open(data: Vec<u8>) -> Result<(), Error> {
    Source::open(data).map(|_| ())
}

/// Draws all pages of a PDF.
fn import(data: Vec<u8>) -> Result<(), Error> {
    let mut d = Document::new("", "", "", "");
    let source = Source::open(data)?;
    for number in 1..=source.page_count() {
        let page = d.import_page(&source, number)?;
        d.add_page();
        d.use_template(&page, 0.0, 0.0, 0.0, 0.0);
    }
    d.output(std::io::sink())
}

fn image(data: &[u8]) -> Result<(), Error> {
    let mut d = Document::new("", "", "", "");
    d.register_image_reader("x", data);
    d.error().cloned().map_or(Ok(()), Err)
}

fn font(data: Vec<u8>) -> Result<(), Error> {
    let mut d = Document::new("", "", "", "");
    d.add_utf8_font_from_bytes("x", "", data);
    d.error().cloned().map_or(Ok(()), Err)
}

#[test]
fn hostile_input_stays_small() {
    /// Runs it with a limit in MB. `want` is a part of the error.
    fn check(
        label: &str,
        limit: usize,
        want: Option<&str>,
        run: impl FnOnce() -> Result<(), Error>,
    ) {
        MEMORY.reset_peak_usage();
        let (before, start) = (MEMORY.current_usage(), Instant::now());
        let result = run();
        let (used, took) = ((MEMORY.peak_usage() - before) >> 20, start.elapsed());
        match (&result, want) {
            (Ok(()), None) => {}
            (Err(e), Some(want)) if e.to_string().contains(want) => {}
            _ => panic!("{label}: the result is {result:?}"),
        }
        assert!(
            used <= limit && took < Duration::from_secs(60),
            "{label}: {used} MB in {took:?}"
        );
    }

    // the memory of a stream is at most 256 MiB, and twice that while it grows
    let hex = |b: Vec<u8>| -> String { b.iter().map(|b| format!("{b:02x}")).collect() };
    let small = hex(zeros(30));
    let zeros = zeros(300);
    let data = xref_stream(b"%PDF-1.5\n".to_vec(), 1, "/W[1 2 1]/Size 5", &zeros);
    check("very large table", 520, Some("too large"), || open(data));
    let mut data = b"%PDF-1.5\n".to_vec();
    let mut table = String::new();
    let large = format!("<</Filter/FlateDecode/Length {}>>stream\n", zeros.len());
    for (i, (o, content)) in [
        (CATALOG, &[][..]),
        (ONE_PAGE, &[]),
        ("<</Type/Page/Contents[4 0 R 5 0 R]>>", &[]),
        (&large, &zeros),
        ("<</Length 3>>stream\n", b"q Q"),
    ]
    .iter()
    .enumerate()
    {
        table += &format!("{:010} 00000 n \n", data.len());
        data.extend(format!("{} 0 obj\n{o}", i + 1).bytes());
        data.extend(*content);
        if !content.is_empty() {
            data.extend(b"\nendstream");
        }
        data.extend(b"\nendobj\n");
    }
    let start = data.len();
    let end = format!("xref\n0 6\n0000000000 65535 f \n{table}trailer\n<</Root 1 0 R>>\n");
    data.extend(format!("{end}startxref\n{start}\n%%EOF\n").bytes());
    check("very large content", 520, Some("too large"), || {
        import(data)
    });

    let many = |s: &str| s.repeat(20_000);
    let data = file(&[
        CATALOG,
        ONE_PAGE,
        &format!("<</Type/Page/Contents[{}]>>", many("4 0 R ")),
        &format!("<</X[{}]/Length 1>>\nstream\nq\nendstream", many("0 ")),
    ]);
    check("one content many times", 200, None, || import(data));
    let page = "<</Type/Page/Contents[4 0 R]>>";
    let data = file(&[CATALOG, ONE_PAGE, page, "4 0 R"]);
    check("content in a circle", 200, Some("circle"), || import(data));
    let (filters, parms) = (many("/AHx "), many("5 0 R "));
    let data = file(&[
        CATALOG,
        ONE_PAGE,
        "<</Type/Page/Contents[4 0 R 4 0 R]>>",
        &format!("<</Filter[{filters}]/DecodeParms[{parms}]/Length 1>>\nstream\n>\nendstream"),
        &format!("<</X[{}]>>", many("0 ")),
    ]);
    check("many filters", 200, Some("too many filters"), || {
        import(data)
    });
    let data = nested("(", &many(")"));
    check("objects in strings", 200, Some("overlap"), || import(data));
    let data = nested("%", "\n0 ");
    check("objects in comments", 200, Some("overlap"), || import(data));

    let zeros = "0 ".repeat(200_000);
    let refs = |n: usize, from: usize| -> String {
        (0..n).map(|i| format!("{} 0 R ", i + from)).collect()
    };
    let (page, large) = (
        format!("<</Type/Page/Contents[{}]>>", refs(2000, 5)),
        format!("<</X[{zeros}]>>"),
    );
    let mut shared = vec![CATALOG, ONE_PAGE, &page, &large];
    let stream = "<</Filter/AHx/DecodeParms 4 0 R/Length 1>>\nstream\n>\nendstream";
    shared.resize(2004, stream);
    let data = file(&shared);
    check("one large parameter", 200, Some("overlap"), || import(data));

    let (pages, number) = (
        format!("<</Kids[{}]>>", refs(3000, 4)),
        format!("%{zeros}\n9"),
    );
    let mut leaves = vec![CATALOG, &pages, &number];
    leaves.resize(3003, "<</Type/Page/MediaBox[0 0 3 0 R 3 0 R]>>");
    let data = file(&leaves);
    check("one large box", 200, Some("overlap"), || open(data));
    let number = format!("9 %{zeros}");
    leaves[2] = &number;
    let data = file(&leaves);
    check("comment after a number", 200, Some("overlap"), || {
        open(data)
    });

    // what comes after > is cut off by the second filter
    let bomb = pack(&[b">".as_slice(), &vec![0; 32 << 20]].concat());
    let bomb = hex(bomb);
    let (page, size) = (
        format!("<</Type/Page/Contents[{}]>>", refs(40, 4)),
        bomb.len(),
    );
    let stream = format!("<</Filter[/AHx/Fl/AHx]/Length {size}>>\nstream\n{bomb}\nendstream");
    let mut bombs = vec![CATALOG, ONE_PAGE, &page];
    bombs.resize(43, &stream);
    let data = file(&bombs);
    check("output that is cut off", 200, Some("too large"), || {
        import(data)
    });

    let pages = format!("<</Kids[{}]>>", refs(40, 4));
    let mut cut = vec![CATALOG, &pages, &stream];
    cut.resize(43, "<</Type/Page/Contents[3 0 R 3 0 R]>>");
    let data = file(&cut);
    check("output for many pages", 200, Some("too large"), || {
        import(data)
    });

    // valid files whose pages share much
    let pages = format!("<</Kids[{}]>>", refs(10, 5));
    let size = small.len();
    let stream = format!("<</Filter[/AHx/Fl]/Length {size}>>\nstream\n{small}\nendstream");
    let mut large = vec![
        CATALOG,
        &pages,
        &stream,
        "<</Length 1>>\nstream\nq\nendstream",
    ];
    large.resize(14, "<</Type/Page/Contents[3 0 R 4 0 R]>>");
    let data = file(&large);
    check("300 MB in ten pages", 200, None, || import(data));

    let pages = format!("<</Kids[{}]>>", refs(500, 5));
    let background = "0 0 1 1 re f\n".repeat(8000);
    let size = background.len();
    let stream = format!("<</Length {size}>>\nstream\n{background}\nendstream");
    let mut shared = vec![
        CATALOG,
        &pages,
        &stream,
        "<</Length 1>>\nstream\nq\nendstream",
    ];
    shared.resize(504, "<</Type/Page/Contents[3 0 R 4 0 R]>>");
    let data = file(&shared);
    check("one background", 200, None, || import(data));
    let stream = format!("<<>>\nstream\n{background}\nendstream"); // its end has to be searched
    shared[2] = &stream;
    let data = file(&shared);
    check("one background without a length", 200, None, || {
        import(data)
    });

    let images = "/Image 5000 0 R ".repeat(1000); // a list for each page, packed to nearly nothing
    let mut body = format!("{CATALOG} ");
    let mut starts = vec![0, body.len()];
    body += &format!("<</Kids[{}]>> ", refs(800, 3));
    for _ in 0..800 {
        starts.push(body.len());
        body += &format!("<</Type/Page/Resources<</XObject<<{images}>>>>>> ");
    }
    let data = object_stream("/FlateDecode", |i| starts[i], starts.len(), &body);
    check("lists in an object stream", 200, None, || import(data));

    // each table is in the comment of the one before
    let mut data = String::from("%PDF-1.4\n");
    for i in 1..=20_000 {
        data += &format!("{:32}", format!("xref trailer<</Prev {}%", 9 + 32 * i));
    }
    data += "\n>>\nstartxref\n9\n";
    check("tables in comments", 200, Some("overlap"), || {
        open(data.into_bytes())
    });

    let data = file(&[CATALOG, "3 0 R", "<</Length 3 0 R>>\nstream\nx\nendstream"]);
    check("length refers to itself", 200, Some("dictionary"), || {
        open(data)
    });
    let data = object_stream(" 5 0 R", |i| 2 * i, 9, &"0 ".repeat(9));
    check(
        "filter refers to itself",
        200,
        Some("is a reference"),
        || open(data),
    );
    let rows = pack(&vec![0; 20_000_000]);
    let data = xref_stream(b"%PDF-1.5\n".to_vec(), 1, "/W[1 0 0]/Size 20000000", &rows);
    check("many entries", 200, Some("too large"), || open(data));
    let data = object_stream(
        "/FlateDecode",
        |_| 0,
        800,
        &format!("[{}]", "0 ".repeat(100_000)),
    );
    check("objects at one place", 200, Some("same place"), || {
        open(data)
    });

    let kids: String = (0..3000).map(|i| format!("{} 0 R ", i + 4)).collect();
    let (pages, array) = (
        format!("<</Rotate 3 0 R/Kids[{kids}]>>"),
        format!("[{}]", "0 ".repeat(200_000)),
    );
    let mut many = vec![CATALOG, &pages, &array];
    many.resize(3003, "<</Type/Page>>");
    let data = file(&many);
    check("one array, many pages", 200, None, || open(data));

    let data = wide_png();
    check("wide image", 200, Some("too large"), || image(&data));
    let data = repeating_font();
    check("font repeats outlines", 200, Some("damaged"), || font(data));
    let data = large_png();
    check("large transparent image", 30, None, || image(&data));
}
