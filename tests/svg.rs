//! SVG in a document. Run it with `--all-features`.
#![cfg(feature = "svg")]

use std::process::Command;

use pdfkern::{Document, ErrorKind, Font, Template};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests");

fn font() -> Font {
    Font::from_bytes(std::fs::read(format!("{DIR}/conformance/in/DejaVuSans.ttf")).unwrap())
        .unwrap()
}

fn svg(inside: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="100">{inside}</svg>"#
    )
}

fn draw(template: &Template) -> Vec<u8> {
    let (w, h) = template.size();
    let mut d = Document::new("P", "pt", "", "");
    d.set_compression(false);
    d.add_page_size(w, h);
    d.use_template(template, 0.0, 0.0, 0.0, 0.0);
    d.to_bytes().unwrap()
}

fn count(data: &[u8], what: &str) -> usize {
    data.windows(what.len())
        .filter(|w| *w == what.as_bytes())
        .count()
}

/// Draws `all.svg` with poppler and looks at some points. The colours are those that resvg gives.
#[test]
fn a_viewer_shows_the_drawing() {
    if Command::new("pdftoppm").arg("-v").output().is_err() {
        eprintln!("skipped: poppler is not installed");
        return;
    }
    let text = std::fs::read_to_string(format!("{DIR}/svg/all.svg")).unwrap();
    let template = Template::from_svg(&text, &[("DejaVu", "", &font())]).unwrap();
    assert_eq!(template.size(), (300.0, 225.0));
    let file = std::env::temp_dir().join(format!("pdfkern-{}-svg.pdf", std::process::id()));
    std::fs::write(&file, draw(&template)).unwrap();
    let out = Command::new("pdftoppm")
        .args(["-r", "96"])
        .arg(&file)
        .output()
        .unwrap();
    std::fs::remove_file(&file).unwrap();
    assert!(out.status.success() && out.stderr.is_empty());
    let pixels = out.stdout.strip_prefix(b"P6\n400 300\n255\n").unwrap();
    for (what, x, y, want) in [
        ("a gradient in a clipping", 16, 30, [255, 250, 0]),
        ("outside of the clipping", 5, 5, [255, 255, 255]),
        ("the first shape of a clipping", 104, 30, [255, 165, 0]),
        ("the second one", 160, 50, [255, 165, 0]),
        ("outside of both", 170, 15, [255, 255, 255]),
        ("a clipping in a clipping", 130, 40, [102, 66, 77]),
        ("a group with opacity", 335, 40, [128, 128, 255]),
        ("one shape of it", 300, 40, [255, 128, 128]),
        ("a blur", 49, 158, [0, 128, 0]),
        ("the hole of a path", 240, 138, [255, 255, 255]),
        ("colours that multiply", 262, 160, [128, 128, 0]),
        ("a mask", 80, 220, [188, 188, 255]),
        ("a pattern", 115, 215, [0, 128, 128]),
        ("an SVG in an SVG", 360, 215, [128, 128, 0]),
        ("cut off", 360, 235, [255, 255, 255]),
    ] {
        let got = &pixels[3 * (400 * y + x)..][..3];
        assert!(
            got.iter()
                .zip(want)
                .all(|(a, b): (&u8, i32)| (i32::from(*a) - b).abs() <= 24),
            "{what}: {got:?} is not {want:?}"
        );
    }
}

#[test]
fn a_drawing_stays_sharp_and_is_stored_once() {
    let shape = r#"<circle cx="50" cy="50" r="40" fill="teal" opacity="0.5"/>"#;
    let template = Template::from_svg(&svg(&shape.repeat(3)), &[]).unwrap();
    let pdf = draw(&template);
    assert_eq!(count(&pdf, "/Subtype /Image"), 0);
    assert_eq!(count(&pdf, "/ca 0.5"), 1);

    let mut d = Document::new("P", "mm", "A4", "");
    for _ in 0..3 {
        d.add_page();
        d.use_template(&template, 10.0, 10.0, 50.0, 0.0);
    }
    assert_eq!(count(&d.to_bytes().unwrap(), "/Matrix"), 1);
    assert!(draw(&template) == pdf); // another document has the same
}

#[test]
fn what_cannot_be_drawn_is_an_error() {
    let font = font();
    let fonts = [("dejavu", "", &font)];
    let text = |family: &str, s: &str| {
        svg(&format!(
            r#"<text y="20" font-family="{family}">{s}</text>"#
        ))
    };
    assert!(Template::from_svg(&text("dejavu", "a"), &fonts).is_ok());
    assert!(Template::from_svg(&text("'other', dejavu", "a"), &fonts).is_ok());
    for (svg, kind) in [
        (text("other", "a"), ErrorKind::Unsupported),
        (text("dejavu", "\u{13000}"), ErrorKind::Unsupported),
        (
            svg(r#"<image width="9" height="9" xlink:href="/etc/hosts"/>"#),
            ErrorKind::Unsupported,
        ),
        (
            svg(r#"<image width="9" height="9" xlink:href="data:text/html,a"/>"#),
            ErrorKind::Unsupported,
        ),
        (
            svg(r#"<g style="mix-blend-mode:plus-lighter"><path d="M0 0h9v9z"/></g>"#),
            ErrorKind::Unsupported,
        ),
        ("<svg".into(), ErrorKind::Damaged),
        (String::new(), ErrorKind::Damaged),
        ("<html/>".into(), ErrorKind::Damaged),
    ] {
        let e = Template::from_svg(&svg, &fonts).unwrap_err();
        assert_eq!(e.kind(), kind, "{svg}: {e}");
    }
}

#[test]
fn a_drawing_has_limits() {
    // a long path that cuts off many shapes
    let path = "<path d=\"M0 0".to_string() + &"L9 9 0 1".repeat(50_000) + "\"/>";
    let many = r#"<rect width="5" height="5" clip-path="url(#c)"/>"#.repeat(2_000);
    // many large blurs
    let blur = r#"<rect width="100" height="100" filter="url(#f)"/>"#.repeat(200);
    let deep = "<g opacity='0.9'>".repeat(10_000) + "<path/>" + &"</g>".repeat(10_000);
    let patterns: String = (0..8)
        .map(|i| {
            let fill = format!("<rect width='100' height='100' fill='url(#p{})'/>", i + 1);
            format!(
                "<pattern id='p{i}' width='100' height='100' patternUnits='userSpaceOnUse'>{}</pattern>",
                fill.repeat(2)
            )
        })
        .collect();
    let patterns = patterns
        + "<pattern id='p8' width='5' height='5'><path d='M0 0h1v1z'/></pattern>"
        + "<rect width='100' height='100' fill='url(#p0)'/>";
    let masks = "<use xlink:href='#p'/>".repeat(1_000);
    let masks = format!(
        "<mask id='m'><g id='p'>{path}</g>{masks}</mask><rect width='9' height='9' mask='url(#m)'/>"
    );
    let steps = "<feGaussianBlur stdDeviation='1'/>".repeat(400);
    let noise = "<feTurbulence baseFrequency='0.1'/><feMerge><feMergeNode/><feMergeNode in='SourceGraphic'/></feMerge>".repeat(50);
    for (inside, kind) in [
        (
            format!("<clipPath id='c'>{path}</clipPath>{many}"),
            ErrorKind::TooLarge,
        ),
        (
            format!("<filter id='f'><feGaussianBlur stdDeviation='1'/></filter>{blur}"),
            ErrorKind::TooLarge,
        ),
        (deep, ErrorKind::Damaged),
        (patterns, ErrorKind::TooLarge),
        (masks, ErrorKind::TooLarge),
        (
            format!("<filter id='f'>{steps}</filter>{blur}"),
            ErrorKind::TooLarge,
        ),
        (
            format!("<filter id='f'>{noise}</filter>{blur}"),
            ErrorKind::TooLarge,
        ),
    ] {
        let e = Template::from_svg(&svg(&inside), &[]).unwrap_err();
        assert_eq!(e.kind(), kind, "{e}");
    }
}

#[test]
fn a_damaged_svg_is_no_panic() {
    let text = std::fs::read_to_string(format!("{DIR}/svg/all.svg")).unwrap();
    let font = font();
    let mut seed = 1u64;
    let mut next = |n: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    for _ in 0..150 {
        let mut data = text.clone().into_bytes();
        for _ in 0..1 + next(3) {
            let at = next(data.len());
            data[at] = b"0123456789-.e \"<>#"[next(18)];
        }
        let text = String::from_utf8(data).unwrap_or_default();
        if let Ok(template) = Template::from_svg(&text, &[("dejavu", "", &font)]) {
            draw(&template);
        }
    }
}

/// One mask over many small paths, as in a map, is little work.
#[test]
fn a_large_map_is_drawn() {
    let paths = "<path d='M1 1h1v1z'/>".repeat(10_000);
    let map = format!(
        "<mask id='m'><rect width='99' height='99' fill='#fff'/></mask><g mask='url(#m)'>{paths}</g>"
    );
    Template::from_svg(&svg(&map), &[]).unwrap();
}
