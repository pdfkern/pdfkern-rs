//! What the shared documents of conformance.rs cannot hold.

use std::io::Write;
use std::process::Command;
use std::time::UNIX_EPOCH;

use flate2::{Compression, write::ZlibEncoder};
use pdfkern::{Cipher, Document, ErrorKind, ImageOptions, Permission, Protection, Source};

const IN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/conformance/in");

fn new() -> Document {
    let mut d = Document::new("P", "mm", "A4", IN);
    d.set_creation_date(UNIX_EPOCH);
    d.add_utf8_font("dejavu", "", "DejaVuSans.ttf");
    d.set_font("dejavu", "", 12.0);
    d.add_page();
    d
}

fn read(name: &str) -> Vec<u8> {
    std::fs::read(format!("{IN}/{name}")).unwrap()
}

/// Runs a program of poppler on a PDF. It gives the output, or None when the program reports an error.
fn tool(name: &str, pdf: &[u8], program: &str, args: &[&str]) -> Option<String> {
    let file = std::env::temp_dir().join(format!("pdfkern-{}-{name}.pdf", std::process::id()));
    std::fs::write(&file, pdf).unwrap();
    let mut command = Command::new(program);
    command.args(args).arg(&file);
    if program == "pdftotext" {
        command.arg("-");
    }
    let out = command.output();
    std::fs::remove_file(&file).unwrap();
    let out = out.unwrap();
    (out.status.success() && out.stderr.is_empty()).then(|| String::from_utf8(out.stdout).unwrap())
}

fn no_poppler() -> bool {
    let missing = Command::new("pdfinfo").arg("-v").output().is_err();
    if missing {
        eprintln!("skipped: poppler is not installed");
    }
    missing
}

#[test]
fn passwords_open_the_document() {
    if no_poppler() {
        return;
    }
    for (name, cipher, algorithm) in [
        ("aes", Cipher::Aes256, "AES-256"),
        ("rc4", Cipher::Rc4, "RC4"),
    ] {
        for user in ["", "user"] {
            let mut d = new();
            d.set_title("Üben (1)");
            d.cell(0.0, 10.0, r"Grüße (Привет) \ 𝔸𝔹 fin");
            d.ln(10.0);
            d.set_font("Helvetica", "B", 12.0);
            d.cell(0.0, 10.0, "Café – 5 €");
            d.set_protection(Protection {
                user_password: user.into(),
                owner_password: "owner".into(),
                permissions: Permission::PRINT | Permission::PRINT_IN_FULL,
                cipher,
            });
            let pdf = d.to_bytes().unwrap();
            for password in [["-upw", user], ["-opw", "owner"]] {
                let text = tool(name, &pdf, "pdftotext", &password).unwrap();
                assert!(
                    text.contains(r"Grüße (Привет) \ 𝔸𝔹 fin") && text.contains("Café – 5 €"),
                    "{name}: {text}"
                );
                let info = tool(name, &pdf, "pdfinfo", &password).unwrap();
                let want =
                    format!("yes (print:yes copy:no change:no addNotes:no algorithm:{algorithm})");
                assert!(
                    info.contains("Üben (1)") && info.contains(&want),
                    "{name}: {info}"
                );
            }
            assert_eq!(
                tool(name, &pdf, "pdfinfo", &[]).is_some(),
                user.is_empty(),
                "{name}: no password"
            );
            assert!(
                tool(name, &pdf, "pdfinfo", &["-upw", "wrong"]).is_none() || user.is_empty(),
                "{name}: wrong one"
            );
            assert!(
                Source::open(pdf)
                    .unwrap_err()
                    .to_string()
                    .contains("encrypted")
            );
        }
    }
}

#[test]
fn a_password_can_have_other_letters() {
    if no_poppler() {
        return;
    }
    let mut d = new();
    d.set_protection(Protection {
        user_password: "täst".into(),
        owner_password: "o".into(),
        ..Protection::default()
    });
    let pdf = d.to_bytes().unwrap();
    assert!(tool("letters", &pdf, "pdfinfo", &["-upw", "täst"]).is_some());
    assert!(tool("letters", &pdf, "pdfinfo", &[]).is_none());
}

/// The same numbers in each run.
struct Random(u32);

impl Random {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as usize % n
    }

    /// Changes some of the first `within` bytes, and cuts the file now and then.
    fn damage(&mut self, data: &[u8], changes: usize, within: usize) -> Vec<u8> {
        let mut out = data.to_vec();
        if self.next(4) == 0 {
            out.truncate(1 + self.next(data.len()));
        }
        for _ in 0..changes {
            let end = out.len().min(1 + self.next(within));
            let at = self.next(end);
            out[at] = self.next(256) as u8;
        }
        out
    }
}

fn draw_with_font(data: Vec<u8>) {
    let mut d = Document::new("", "", "", "");
    d.add_page();
    d.add_utf8_font_from_bytes("x", "", data);
    d.set_font("x", "", 10.0);
    d.multi_cell(
        50.0,
        5.0,
        "Grüße AV Привет 𝔸 مُحَمَّد سلام שָׁלוֹם น้ำ",
        "",
        "",
        false,
    );
    let _ = d.to_bytes();
}

#[test]
fn a_damaged_font_is_no_panic() {
    let mut random = Random(7);
    for (name, rounds) in [
        ("DejaVuSans.ttf", 150),
        ("NotoSansArabic-Light.ttf", 300),
        ("NotoSansHebrew-Light.ttf", 300),
        ("NotoSansThai-Light.ttf", 300),
    ] {
        let font = read(name);
        // The place and size of the table with the kerning and the places of the marks.
        let gpos = (12..12 + 16 * 30)
            .step_by(16)
            .find(|at| &font[*at..at + 4] == b"GPOS")
            .unwrap();
        let number = |at: usize| u32::from_be_bytes(font[at..at + 4].try_into().unwrap()) as usize;
        let (start, size) = (number(gpos + 8), number(gpos + 12));
        for round in 0..rounds {
            draw_with_font(if round % 2 == 0 {
                let within = if round % 4 == 0 { 400 } else { font.len() };
                random.damage(&font, 40, within)
            } else {
                let mut data = font.clone();
                for _ in 0..60 {
                    data[start + random.next(size.min(3000))] = random.next(256) as u8;
                }
                data
            });
        }
    }
}

#[test]
fn a_damaged_image_is_no_panic() {
    let mut random = Random(11);
    let files = std::fs::read_dir(IN)
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap());
    let mut files: Vec<_> = files
        .filter(|f| [".png", ".jpg", ".gif"].iter().any(|e| f.ends_with(e)))
        .collect();
    files.sort();
    assert!(files.len() > 15);
    for name in files {
        let data = read(&name);
        for round in 0..300 {
            let changes = 1 + random.next(4);
            let mut data = random.damage(&data, changes, data.len());
            if round % 2 == 0 && name.ends_with(".png") {
                mend_png(&mut data);
            }
            let mut d = Document::new("", "", "", "");
            d.add_page();
            d.register_image_reader("x", data.as_slice());
            d.image("x", 10.0, 10.0, 20.0, 0.0, ImageOptions::default());
            let _ = d.to_bytes();
        }
    }
}

/// Makes the check sums right, so that the damage is found later than there.
fn mend_png(data: &mut [u8]) {
    let mut at = 8;
    while let Some(size) = data.get(at..at + 4) {
        let size = u32::from_be_bytes(size.try_into().unwrap()) as usize;
        let Some(chunk) = data.get_mut(at + 4..at + 12 + size) else {
            return;
        };
        let (body, sum) = chunk.split_at_mut(4 + size);
        let mut crc = flate2::Crc::new();
        crc.update(body);
        sum.copy_from_slice(&crc.sum().to_be_bytes());
        at += 12 + size;
    }
}

#[test]
fn a_damaged_pdf_is_no_panic() {
    let mut random = Random(13);
    let files = std::fs::read_dir(IN)
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap());
    let mut files: Vec<_> = files
        .filter(|f| f.ends_with(".pdf") && !f.starts_with("bad-"))
        .collect();
    files.sort();
    assert!(files.len() > 8);
    let mut opened = 0;
    for name in files {
        let data = read(&name);
        for _ in 0..1000 {
            let changes = 1 + random.next(3);
            let Ok(source) = Source::open(random.damage(&data, changes, data.len())) else {
                continue;
            };
            opened += 1;
            let mut d = Document::new("", "", "", "");
            for n in 1..=source.page_count().min(5) {
                let page = d.import_page(&source, n).unwrap(); // the file was checked before
                d.add_page();
                d.use_template(&page, 0.0, 0.0, 0.0, 0.0);
            }
            let _ = d.to_bytes();
        }
    }
    assert!(opened > 1000, "only {opened} files were opened");
}

#[test]
fn equal_documents_have_equal_bytes() {
    let draw = || {
        let mut d = new();
        for font in ["Times", "Helvetica", "Courier", "dejavu"] {
            d.set_font(font, "", 10.0);
            d.cell(0.0, 10.0, "text");
        }
        d.image(
            format!("{IN}/rgba.png"),
            10.0,
            50.0,
            20.0,
            0.0,
            ImageOptions::default(),
        );
        let pdf = d.to_bytes().unwrap();
        assert_eq!(
            pdf,
            d.to_bytes().unwrap(),
            "the second output of a document"
        );
        let mut out = Vec::new();
        d.output(&mut out).unwrap();
        assert_eq!(pdf, out);

        let source = Source::open(pdf).unwrap();
        let mut d = Document::new("", "", "", "");
        d.set_creation_date(UNIX_EPOCH);
        let page = d.import_page(&source, 1).unwrap();
        d.add_page();
        d.use_template(&page, 0.0, 0.0, 0.0, 0.0);
        (out, d.to_bytes().unwrap())
    };
    let first = draw();
    for _ in 0..10 {
        assert!(first == draw());
    }
}

#[test]
fn the_first_error_stays_until_it_is_cleared() {
    let mut d = new();
    assert!(d.error().is_none());
    d.set_font("unknown", "", 12.0);
    let first = d.error().unwrap().to_string();
    assert!(first.contains("unknown"), "{first}");
    d.set_error("another one");
    let (page, x) = (d.page_no(), d.get_x());
    d.add_page();
    d.cell(20.0, 10.0, "nothing");
    assert_eq!((d.page_no(), d.get_x()), (page, x));
    assert_eq!(d.to_bytes().unwrap_err().to_string(), first);
    assert_eq!(d.output(&mut Vec::new()).unwrap_err().to_string(), first);
    let file = std::env::temp_dir().join(format!("pdfkern-{}-error.pdf", std::process::id()));
    assert_eq!(d.save(&file).unwrap_err().to_string(), first);
    assert!(!file.exists());

    d.clear_error();
    d.cell(20.0, 10.0, "text");
    assert!(d.get_x() > x);
    d.save(&file).unwrap();
    let saved = std::fs::read(&file);
    std::fs::remove_file(&file).unwrap();
    assert_eq!(saved.unwrap(), d.to_bytes().unwrap());
}

/// A file that cannot be written is an error of the output, with the cause.
#[test]
fn page_sizes_have_names() {
    let mut d = Document::new("", "pt", "", "");
    assert_eq!(d.get_page_size(), d.get_page_size_str("a4"));
    assert!(d.error().is_none());
    assert_eq!(d.get_page_size_str(""), (0.0, 0.0));
    assert!(d.error().is_some());
    assert_eq!(
        Document::new("", "pt", "B7", "").get_page_size(),
        (595.28, 841.89)
    );
}

#[test]
fn what_a_template_sets_ends_with_it() {
    let mut d = new();
    d.set_header_func(|d| d.cell(0.0, 10.0, "outer"));
    d.create_template(|d| {
        d.set_left_margin(50.0);
        d.set_header_func(|d| d.set_error("the header of the template"));
        d.set_accept_page_break_func(|_| false);
    });
    d.set_y(-1.0);
    d.cell(0.0, 30.0, "next page");
    assert_eq!((d.page_no(), d.get_margins().0), (2, d.get_margins().2));
    d.to_bytes().unwrap();
}

#[test]
fn a_table_without_cells_is_empty() {
    let mut d = new();
    let y = d.get_y();
    let mut t = d.new_table(&[]);
    for _ in 0..3 {
        t.add_row([""; 0]);
    }
    t.draw(&mut d);
    assert_eq!(d.get_y(), y);
    d.to_bytes().unwrap();
}

#[test]
fn a_gif_that_ends_too_early_is_an_error() {
    // one pixel of a picture of two, and both
    for (data, right) in [
        (b"\x02\x02\x44\x01\0", false),
        (b"\x02\x02\x44\x0A\0", true),
    ] {
        let mut gif = b"GIF89a\x02\0\x01\0\x80\0\0\xFF\0\0\0\xFF\0,\0\0\0\0\x02\0\x01\0\0".to_vec();
        gif.extend(data);
        gif.push(b';');
        let mut d = new();
        let info = d.register_image_reader("gif", gif.as_slice());
        assert_eq!(info.is_some(), right, "{:?}", d.error());
    }
}

#[test]
fn a_writer_that_fails_is_an_error() {
    struct Full;
    impl std::io::Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("the disk is full"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let e = new().output(&mut Full).unwrap_err();
    assert!(e.to_string().contains("the disk is full"));
    assert!(std::error::Error::source(&e).is_some());
}

#[test]
fn many_threads_share_a_source() {
    fn send<T: Send>(_: &T) {}
    send(&new());
    let source = Source::open_file(format!("{IN}/own.pdf")).unwrap();
    let draw = |source: &Source| {
        let mut d = Document::new("", "", "", "");
        d.set_creation_date(UNIX_EPOCH);
        let page = d.import_page(source, 1).unwrap();
        d.add_page();
        d.use_template(&page, 0.0, 0.0, 0.0, 0.0);
        d.to_bytes().unwrap()
    };
    let want = draw(&source);
    std::thread::scope(|s| {
        let threads: Vec<_> = (0..8).map(|_| s.spawn(|| draw(&source.clone()))).collect();
        for t in threads {
            assert!(t.join().unwrap() == want);
        }
    });
}

/// A PDF of the objects, numbered from 1. The first is the catalog.
fn file(objects: &[&str]) -> Vec<u8> {
    let (mut b, mut table) = (String::from("%PDF-1.4\n"), String::new());
    for (i, o) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", b.len());
        b += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
    }
    let (size, start) = (objects.len() + 1, b.len());
    b += &format!("xref\n0 {size}\n0000000000 65535 f \n{table}trailer\n<</Root 1 0 R>>\n");
    (b + &format!("startxref\n{start}\n%%EOF\n")).into_bytes()
}

#[test]
fn an_imported_page_repeats_content_and_keeps_its_size() {
    let data = file(&[
        "<</Type/Catalog/Pages 2 0 R>>",
        "<</Type/Pages/Kids[3 0 R]/Count 1/MediaBox[0 0 300 300]>>",
        "<</Type/Page/Contents[4 0 R 5 0 R 4 0 R]>>",
        "<</Length 15>>\nstream\n1 0 0 1 50 0 cm\nendstream",
        "<</Length 8>>\nstream\n1 0 0 rg\nendstream",
    ]);
    let source = Source::open(data).unwrap();
    let page = new().import_page(&source, 1).unwrap(); // in mm
    assert!((page.size().0 - 300.0 / 72.0 * 25.4).abs() < 1e-9);
    let mut d = Document::new("P", "pt", "", "");
    d.set_compression(false);
    d.add_page_size(300.0, 300.0);
    d.use_template(&page, 0.0, 0.0, 0.0, 0.0);
    let out = d.to_bytes().unwrap();
    for want in [
        "1 0 0 1 50 0 cm\n1 0 0 rg\n1 0 0 1 50 0 cm\n",
        "1 0 0 1 0 0 cm /X1 Do",
    ] {
        assert!(
            out.windows(want.len()).any(|w| w == want.as_bytes()),
            "{want:?}"
        );
    }
}

#[test]
fn a_letter_that_a_standard_font_lacks_is_a_question_mark() {
    let mut d = new();
    d.set_font("Helvetica", "", 12.0);
    let width = d.get_string_width("?");
    for letter in ["中", "\u{FFFD}", "\u{2603}", "\u{81}"] {
        assert_eq!(d.get_string_width(letter), width, "{letter:?}");
    }
}

#[test]
fn errors_have_a_kind() {
    let open = |data: &[u8]| Source::open(data.to_vec()).map(|_| ()).unwrap_err();
    assert_eq!(open(b"no PDF").kind(), ErrorKind::Damaged);
    let mut d = new();
    d.set_protection(Protection {
        owner_password: "secret".into(),
        ..Protection::default()
    });
    assert_eq!(open(&d.to_bytes().unwrap()).kind(), ErrorKind::Encrypted);

    let mut d = new();
    d.register_image("no such file.png");
    assert_eq!(d.error().unwrap().kind(), ErrorKind::Io);
    d.clear_error();
    d.set_link(7, 0.0, None);
    assert_eq!(d.error().unwrap().kind(), ErrorKind::Other);

    // packed data that is damaged or ends too early, in PNG files of each way to read them
    for (color, interlaced) in [(0, 0), (2, 0), (4, 0), (6, 0), (6, 1)] {
        for packed in [
            &b"\x78\x9C\xFF\xFF\xFF\xFF"[..],
            b"\x78\x9C\x03\x00\x00\x00\x00\x01",
            b"\x78\x9C\x01\x01\x00\xFE\xFF\x00\x00\x01\x00\x01", // ends in the first row
        ] {
            let mut png = b"\x89PNG\r\n\x1A\n".to_vec();
            let head = [0, 0, 0, 9, 0, 0, 0, 9, 8, color, 0, 0, interlaced];
            for (kind, data) in [(b"IHDR", &head[..]), (b"IDAT", packed), (b"IEND", b"")] {
                png.extend((data.len() as u32).to_be_bytes());
                png.extend([kind, data, &[0; 4]].concat());
            }
            mend_png(&mut png);
            d.clear_error();
            d.register_image_reader(&format!("{color}{interlaced}{packed:?}"), png.as_slice());
            let e = d.error().unwrap();
            assert_eq!(e.kind(), ErrorKind::Damaged, "{color} {interlaced}: {e}");
        }
    }
}

#[test]
fn functions_can_be_cleared() {
    let mut d = new();
    d.set_header_func(|d| {
        d.bookmark("header", 0, 0.0);
        d.clear_header_func(); // also while it runs
    });
    d.set_footer_func(|d| d.set_error("the footer ran"));
    d.set_accept_page_break_func(|_| false);
    d.clear_footer_func();
    d.clear_accept_page_break_func();
    d.add_page();
    d.add_page();
    d.set_y(290.0);
    d.cell(10.0, 10.0, "on a new page");
    assert_eq!(d.page_no(), 4);
    let out = d.to_bytes().unwrap();
    assert_eq!(out.windows(6).filter(|w| w == b"/Title").count(), 1);
}

#[test]
fn a_protection_hides_its_passwords() {
    let p = Protection {
        user_password: "secret".into(),
        owner_password: "secret".into(),
        ..Protection::default()
    };
    let text = format!("{p:?}");
    assert!(
        text.starts_with("Protection") && !text.contains("secret"),
        "{text}"
    );
}

#[test]
fn a_page_does_not_depend_on_earlier_documents() {
    let source = Source::open(file(&[
        "<</Type/Catalog/Pages 2 0 R>>",
        "<</Kids[3 0 R 4 0 R]/MediaBox[0 0 300 300]>>",
        "<</Type/Page/Contents 5 0 R>>",
        "<</Type/Page/Contents 5 0 R/Resources<</A 6 0 R>>>>",
        "<</Length 26>>\nstream\n1 0 0 rg 100 50 40 20 re f\nendstream",
        &format!("({})", "x".repeat(100_000)),
    ]))
    .unwrap();
    let draw = |number| {
        let mut d = Document::new("", "", "", "");
        d.set_creation_date(UNIX_EPOCH);
        let page = d.import_page(&source, number).unwrap();
        d.add_page();
        d.use_template(&page, 0.0, 0.0, 0.0, 0.0);
        d.to_bytes().unwrap()
    };
    let first = draw(1);
    for _ in 0..300 {
        draw(2); // together much more than the limit of one document
    }
    assert!(first == draw(1), "the page has changed");
}

#[test]
fn a_far_length_of_a_stream_is_not_read() {
    for (comment, want) in [(10, "q endstream Q"), (200, "q ")] {
        let source = Source::open(file(&[
            "<</Type/Catalog/Pages 2 0 R>>",
            "<</Kids[3 0 R]/MediaBox[0 0 300 300]>>",
            "<</Type/Page/Contents 4 0 R>>",
            "<</Length 5 0 R>>\nstream\nq endstream Q\nendstream",
            &format!("%{}\n13", "x".repeat(comment)),
        ]))
        .unwrap();
        let mut d = Document::new("", "", "", "");
        let page = d.import_page(&source, 1).unwrap();
        d.add_page();
        d.use_template(&page, 0.0, 0.0, 0.0, 0.0);
        let out = d.to_bytes().unwrap();
        let want = format!("\nstream\n{want}\nendstream");
        assert!(
            out.windows(want.len()).any(|w| w == want.as_bytes()),
            "{want:?}"
        );
    }
}

#[test]
fn a_place_can_be_the_current_one() {
    let draw = |x: Option<f64>, y: Option<f64>, h: Option<f64>, right: Option<f64>| {
        let mut d = new();
        d.set_margins(20.0, 10.0, right);
        d.set_xy(30.0, 40.0);
        d.bookmark("here", 0, y);
        let link = d.add_link();
        d.set_link(link, y, Some(1));
        d.link(1.0, 1.0, 5.0, 5.0, link);
        d.image(
            format!("{IN}/rgba.png"),
            x,
            50.0,
            20.0,
            0.0,
            ImageOptions::default(),
        );
        d.cell(0.0, 7.0, "a cell");
        d.ln(h);
        d.cell(0.0, 7.0, "below");
        d.to_bytes().unwrap()
    };
    let same = draw(Some(30.0), Some(40.0), Some(7.0), Some(20.0));
    assert!(draw(None, None, None, None) == same);
    assert!(draw(Some(-5.0), None, None, None) != same);
}

#[test]
fn a_negative_right_margin_is_an_error() {
    let mut d = new();
    d.set_margins(-5.0, -6.0, None); // the others may be negative, as in the Go library
    assert!(d.error().is_none());
    let before = d.get_margins();
    d.set_margins(10.0, 10.0, -1.0);
    assert_eq!(d.error().unwrap().kind(), ErrorKind::Other);
    assert_eq!(d.get_margins(), before);
}

/// The rows of a PNG with an alpha channel keep their filters. An image is opaque if all its alpha values are 255 without
/// them.
#[test]
fn filtered_alpha() {
    let image = |width: u8, rows: &[u8]| {
        let mut packed = ZlibEncoder::new(Vec::new(), Compression::default());
        packed.write_all(rows).unwrap();
        let packed = packed.finish().unwrap();
        let mut png = b"\x89PNG\r\n\x1A\n".to_vec();
        let height = (rows.len() / (1 + 2 * usize::from(width))) as u8;
        let head = [0, 0, 0, width, 0, 0, 0, height, 8, 4, 0, 0, 0];
        for (kind, data) in [(b"IHDR", &head[..]), (b"IDAT", &packed), (b"IEND", b"")] {
            png.extend((data.len() as u32).to_be_bytes());
            png.extend([kind, data, &[0; 4]].concat());
        }
        mend_png(&mut png);
        let mut d = Document::new("", "", "", "");
        d.register_image_reader("x", png.as_slice());
        d.add_page();
        d.image("x", 0.0, 0.0, 0.0, 0.0, ImageOptions::default());
        d.to_bytes()
    };
    // the value of a pixel; 0 outside of the image
    let alpha = |x: i32, y: i32, hole: i32| -> i32 {
        match (x, y) {
            _ if x < 0 || y < 0 => 0,
            _ if y * 3 + x == hole => 254,
            _ => 255,
        }
    };
    for first in 0..5 {
        // the filter of the first row
        for hole in -1..15 {
            let mut rows = Vec::new();
            for y in 0..5 {
                let filter = (first + y) % 5;
                rows.push(filter as u8);
                for x in 0..3 {
                    let (a, b, c) = (
                        alpha(x - 1, y, hole),
                        alpha(x, y - 1, hole),
                        alpha(x - 1, y - 1, hole),
                    );
                    let (pa, pb, pc) = ((b - c).abs(), (a - c).abs(), (a + b - 2 * c).abs());
                    let guess = match filter {
                        0 => 0,
                        1 => a,
                        2 => b,
                        3 => (a + b) / 2,
                        _ if pa <= pb && pa <= pc => a,
                        _ if pb <= pc => b,
                        _ => c,
                    };
                    rows.extend([x as u8, (alpha(x, y, hole) - guess) as u8]);
                }
            }
            let out = image(3, &rows).unwrap();
            let opaque = !out.windows(6).any(|w| w == b"/SMask");
            assert_eq!(opaque, hole < 0, "first filter {first}, hole {hole}");
        }
    }
    // also after a row that is not opaque
    let e = image(1, &[0, 1, 2, 5, 1, 2]).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Damaged, "{e}");
}
