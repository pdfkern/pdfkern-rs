# pdfkern

Make PDF files in Rust: text in any TrueType font, tables, images, drawings, and pages of existing PDF files, with
encryption. This crate has no unsafe code of its own, but crates that it uses have some, such as zlib-rs. It is the Rust port of
[pdfkern-go](https://github.com/pdfkern/pdfkern-go). For valid input both make the same documents; only the packing of
the data differs. A few damaged images are an error in one of them and not in the other. The methods have the names of
FPDF and `gofpdf`.

```sh
cargo add pdfkern
```

```rust,no_run
use pdfkern::Document;

fn main() -> Result<(), pdfkern::Error> {
    let mut pdf = Document::new("P", "mm", "A4", "fonts");
    pdf.add_utf8_font("dejavu", "", "DejaVuSans.ttf");
    pdf.set_font("dejavu", "", 14.0);
    pdf.add_page();
    pdf.cell(0.0, 10.0, "Grüße, Привет");
    pdf.save("hello.pdf") // also has every error from before
}
```

The document keeps its first error, and later calls do nothing. So it is enough to look at the result of `save`, `output`
or `to_bytes`. `error` gives the error earlier, and `clear_error` forgets it. `kind` of an error tells for example an
encrypted file from a damaged one.

`save` writes a temporary file and then renames it, so that after an error a file that was there before stays as it
is. The new file keeps its permissions, but not its owner and group, and other hard links keep the old content.
Saving fails, and keeps the old file, for a file of another user in a sticky folder (such as `/tmp`) and for a file that
is a mount point of its own (such as a single file in a container). A file in a folder where no file can be made is written directly, and an error can destroy it. On Windows,
which is not tested, a file that another program holds open may not be replaced.

## Fill in an existing PDF

```rust,no_run
# use pdfkern::{Document, Permission, Protection};
# fn fill_in(mut pdf: Document, name: &str, secret: String) -> Result<(), pdfkern::Error> {
let page = pdf.import_page_from_file("certificate.pdf", 1)?;
let (width, height) = page.size();
pdf.add_page_size(width, height);
pdf.use_template(&page, 0.0, 0.0, 0.0, 0.0); // 0 keeps the size
pdf.text(60.0, 140.0, name);
pdf.set_protection(Protection { owner_password: secret, permissions: Permission::PRINT, ..Protection::default() });
# Ok(())
# }
```

`Source::open` reads a PDF from memory. The result is cheap to clone and can be shared by many documents and threads.

## Read an existing PDF

```rust,no_run
# use pdfkern::Source;
# fn main() -> Result<(), pdfkern::Error> {
let source = Source::open_with_password(std::fs::read("report.pdf")?, "secret")?;
println!("{:?} {:?}", source.info("Title")?, source.page_box(1, "media")?);
let operators = source.page_content(1)?;
for image in source.page_images(1)? {
    println!("{} {}x{} {} bytes", image.name, image.width, image.height, image.data()?.len());
}
# Ok(())
# }
```

An encrypted file opens with one of its two passwords, or with "" when everybody may read it. The kind of the error is
`WrongPassword` for another one. `permissions` tells what the author allows; the library does not enforce it.

## SVG

The feature `svg` (`cargo add pdfkern --features svg`) needs Rust 1.89. `Template::from_svg` makes a template that every
document can draw with `use_template`. Shapes, gradients, clippings and texts stay sharp in any size. PDF has no filters,
so what has a blur, a mask or a pattern becomes a picture. Texts need their fonts and become outlines. An unknown element
is left out without an error. Use it only for SVG that you trust: a file that is made to do harm can take very long or end
the program.

## Many documents

`Font::from_bytes` and `Image::from_bytes` read a file once, for `add_font` and `add_image` of many documents, also in
several threads.

## Tables

```rust
use pdfkern::{CellStyle, Color, Document, Run, TableCell};

let mut pdf = Document::new("P", "mm", "A4", "");
pdf.set_font("Helvetica", "", 11.0);
pdf.add_page();

let mut table = pdf.new_table(&[0.0, 0.0, 25.0]); // widths; the columns with 0 share the rest by their text
let bold = CellStyle { style: "B".into(), ..CellStyle::default() };
table.header_style =
    CellStyle { fill: Some(Color::rgb(40, 60, 90)), color: Some(Color::rgb(255, 255, 255)), ..bold.clone() };
table.columns =
    vec![CellStyle::default(), CellStyle::default(), CellStyle { align: "R".into(), ..CellStyle::default() }];
table.stripe = Some(Color::rgb(238, 242, 248));
table.add_header(["Item", "Description", "Price"]); // on every page
table.add_row(["Paper".into(), "A4, white".into(), TableCell::from(4.5)]);
let new = Run { text: "new".into(), style: "B".into(), ..Run::default() };
table.add_row([TableCell::from("Ink"), vec![Run { text: "Black, ".into(), ..Run::default() }, new].into(), 12.into()]);
let sum = TableCell { text: "Sum".into(), col_span: 2, ..TableCell::default() };
table.add_styled_row(bold, [sum, 16.5.into()]);
table.draw(&mut pdf);
# pdf.to_bytes().unwrap();
```

A TrueType font needs `add_utf8_font` for "B" too before a header can be bold. `row_span` joins rows. A row goes to the
next page as a whole when it fits there, and is cut between two lines when it is higher than a page.

## Headers and footers

```rust
# let mut pdf = pdfkern::Document::new("P", "mm", "A4", "");
pdf.alias_nb_pages("{nb}");
pdf.set_footer_func(|pdf| {
    pdf.set_y(-15.0);
    pdf.set_font("Helvetica", "", 8.0);
    let text = format!("Page {} of {{nb}}", pdf.page_no());
    pdf.cell(0.0, 10.0, &text);
});
pdf.add_page();
# assert!(pdf.to_bytes().is_ok());
```

## What it does

| | |
| --- | --- |
| Text | `text`, `cell`, `multi_cell`, `write`, kerning, justified text, underline, strike out, small text above or below the line, the number of pages |
| Other scripts | Arabic letters are joined, Hebrew and Arabic run from right to left, also mixed with English; Thai, Hebrew and Arabic marks are on their letters, Hebrew ones also when the font does not place them |
| Fonts | TrueType, with only the used glyphs in the file; the 14 standard fonts; fallback fonts, also for one family |
| Tables | text that breaks in the cell, repeated headers, joined rows and columns, several fonts and colours in a cell, page breaks |
| Images | PNG, JPEG and GIF, with transparency; equal images are stored once |
| Drawing | lines, rectangles, circles, arcs, polygons, curves, gradients, clipping also with text, rotation, scaling, skew, mirror, transparency, spot colours |
| Templates | a drawing that is stored once and used many times |
| Pages | headers, footers, automatic page breaks, links, bookmarks, layers, page boxes for the print, going back to a page |
| Files | attachments, for the document or a place on a page |
| Existing PDFs | draws their pages, turned and cropped as a viewer shows them; opens encrypted ones with a password; reads page boxes, contents, images and document information |
| SVG | as vectors, with the feature `svg` |
| Protection | AES-256, or 40-bit RC4 to match old files |

A damaged font, image or PDF is an error, not a panic. Files that unpack to very much data, or whose parts
repeat or overlap too much, are refused.

## What it does not do

HTML, forms, signatures and PDF/A. The standard fonts have no kerning. It does not shape Indic scripts, has no colour
emoji, and takes no fonts with PostScript outlines (most `.otf` files). Arabic needs a font with the presentation forms
of Unicode, such as Noto Sans Arabic. A Thai line can end inside a word. An Arabic word that is longer than its line can
stick out a little. Table cells hold text, not images or other tables. It cannot import damaged files, or a page with
several content streams that are packed with LZW. Layers of an imported page are all shown. A PNG that is interlaced,
has one transparent colour, or has alpha with 16 bits is unpacked as a whole: one of 10,000 x 10,000 pixels with 16 bits
and alpha takes about 800 MB of memory.

## What is different from pdfkern-go

pdfkern-go cannot open encrypted files or read more of a PDF than its pages, has no SVG, `Font` and `Image`, and neither
`shrink_font_to_fit` nor `hide_missing_characters`.

The names are in snake_case, and functions such as the one of `set_header_func` get the document as their argument.
Colours are a `Color`, points are tuples, and `transform` takes an array of six numbers.

| Go | Rust |
| --- | --- |
| `Cellf`, `Writef`, `SetErrorf` | `cell`, `write`, `set_error` with `format!` |
| `Ok`, `Err` | `error` |
| `OutputFileAndClose`, `OutputAndClose` | `save`, and `output` |
| `Image`, `ImageOptions` | `image`, with `ImageOptions` |
| `RegisterImageOptions`, `RegisterImageOptionsReader` | `register_image`, `register_image_reader` |
| `PointToUnitConvert` | `point_convert` |
| `UseTemplateScaled` | `use_template`, which has a size |
| `SetPageBoxRec` | `set_page_box` |
| `SetHeaderFuncMode(f, true)` | `set_header_func`, with `set_home_xy` at the end of the function |
| `table.Draw()` | `table.draw(&mut pdf)` |
| `RGB` | `Color::rgb`, whose parts are 0 to 255 |
| the `isUTF8` arguments | not there: all texts are UTF-8 |
| the image type arguments | not there: the file shows its type |
| `nil` for a header, footer or page break function | `clear_header_func`, `clear_footer_func`, `clear_accept_page_break_func` |
| a y, x, page, height or right margin of -1 in `SetLink`, `Bookmark`, `Image`, `Ln` and `SetMargins` | `None`; the numbers can stay as they are, such as `ln(5.0)`, but a page is `Some(2)` |
| `AllowNegativePosition` | not there: a negative x is one |
| `PageBox`, `SizeType`, `PointType`, `TransformMatrix` | tuples, numbers and arrays |

Take care with old calls that have a -1: they still compile, but it is a real value here. `ln(-1.0)` moves up,
`image` draws at x = -1, `set_link` and `bookmark` go to y = -1, and `set_margins` reports an error.

## Tests

`tests/conformance` holds documents as lists of calls, and the PDF files that the Go library makes of them.
`tests/conformance.rs` makes the same calls and compares the results: each byte must be the same, except for the packed
streams, which are compared unpacked. `PDFKERN_CONFORMANCE` can name another folder with such documents. Do not edit
these files. The program `conformance` of pdfkern-go writes them.

Some tests need [poppler](https://poppler.freedesktop.org) (`pdftotext` and `pdfinfo`) and are skipped without it.

```sh
cargo test
PDFKERN_CONFORMANCE=/path/to/folder cargo test --test conformance
```

MIT License. The fonts in `tests/conformance/in` have their own licences.
