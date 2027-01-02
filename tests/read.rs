//! What a program reads of existing PDF files. The files in `encrypted` are made by qpdf.

use std::time::UNIX_EPOCH;

use pdfkern::{
    Cipher, Document, ErrorKind, Font, Image, ImageOptions, Permission, Protection, Source,
};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests");

fn read(name: &str) -> Vec<u8> {
    std::fs::read(format!("{DIR}/{name}")).unwrap()
}

fn has(data: &[u8], what: &str) -> bool {
    data.windows(what.len()).any(|w| w == what.as_bytes())
}

/// Checks what all files in `encrypted` have.
fn check(source: &Source) {
    assert_eq!(source.info("Title").unwrap().unwrap(), "Üben (1)");
    assert_eq!(source.info("Author").unwrap(), None);
    assert_eq!(source.page_count(), 1);
    assert_eq!(
        source.page_box(1, "media").unwrap(),
        Some([0.0, 0.0, 200.0, 100.0])
    );
    assert_eq!(
        source.page_box(1, "TrimBox").unwrap(),
        Some([10.0, 10.0, 190.0, 90.0])
    );
    assert_eq!(source.page_box(1, "crop").unwrap(), None);
    assert!(source.page_box(1, "other").is_err() && source.page_box(2, "media").is_err());
    assert!(has(&source.page_content(1).unwrap(), "(Secret text) Tj"));
    let images = source.page_images(1).unwrap();
    let [image] = images.as_slice() else {
        panic!("{images:?}")
    };
    assert_eq!(
        (image.name.as_str(), image.width, image.height),
        ("I1", 2, 1)
    );
    assert_eq!((image.color_space.as_str(), image.bits), ("DeviceRGB", 8));
    assert_eq!(image.data().unwrap(), [255, 0, 0, 0, 255, 0]);
    assert_eq!(image.mask.as_ref().unwrap().data().unwrap(), [255, 128]);
    assert_eq!(
        source.page_forms(1).unwrap(),
        [("T1".to_string(), b"0 0 5 5 re f".to_vec())]
    );
}

#[test]
fn both_passwords_open_every_encryption() {
    for name in [
        "rc4-40",
        "rc4-128",
        "rc4-v4",
        "aes-128",
        "aes-128-plain-metadata",
        "aes-256-r5",
        "aes-256",
    ] {
        let data = read(&format!("encrypted/{name}.pdf"));
        for password in ["user", "owner"] {
            let source = Source::open_with_password(data.clone(), password)
                .unwrap_or_else(|e| panic!("{name}, {password}: {e}"));
            check(&source);
            assert!(source.is_encrypted());
            assert!(source.permissions().contains(Permission::PRINT), "{name}");
            assert!(!source.permissions().contains(Permission::MODIFY), "{name}");

            // a new document has its pages without the protection
            let mut d = Document::new("P", "pt", "", "");
            let page = d.import_page(&source, 1).unwrap();
            d.add_page_size(200.0, 100.0);
            d.use_template(&page, 0.0, 0.0, 0.0, 0.0);
            let copy = Source::open(d.to_bytes().unwrap()).unwrap();
            let forms = copy.page_forms(1).unwrap();
            assert!(has(&forms[0].1, "(Secret text) Tj"), "{name}");
        }
        for password in ["", "wrong", "User"] {
            let e = Source::open_with_password(data.clone(), password).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::WrongPassword, "{name}");
        }
        assert_eq!(Source::open(data).unwrap_err().kind(), ErrorKind::Encrypted);
    }
}

#[test]
fn own_documents_open_again() {
    for cipher in [Cipher::Rc4, Cipher::Aes256] {
        for user in ["", "täst", "пароль"] {
            let mut d = Document::new("P", "mm", "A4", "");
            d.set_title("Привет");
            d.set_font("Helvetica", "", 12.0);
            d.add_page();
            d.cell(0.0, 10.0, "text");
            d.set_protection(Protection {
                user_password: user.into(),
                owner_password: "owner".into(),
                permissions: Permission::COPY,
                cipher,
            });
            let pdf = d.to_bytes().unwrap();
            for password in [user, "owner"] {
                let source = Source::open_with_password(pdf.clone(), password).unwrap();
                assert_eq!(source.info("Title").unwrap().unwrap(), "Привет");
                assert!(has(&source.page_content(1).unwrap(), "<74657874>"));
                let allowed = source.permissions();
                assert!(allowed.contains(Permission::COPY) && !allowed.contains(Permission::PRINT));
            }
        }
    }
}

#[test]
fn a_file_without_encryption_takes_any_password() {
    let pdf = Document::new("P", "mm", "A4", "").to_bytes().unwrap();
    let source = Source::open_with_password(pdf, "any").unwrap();
    assert!(!source.is_encrypted() && source.permissions().contains(Permission::MODIFY));
    assert_eq!(source.version(), "1.7");
}

#[test]
fn a_damaged_encrypted_pdf_is_no_panic() {
    let mut seed = 1u64;
    let mut next = |n: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    for file in std::fs::read_dir(format!("{DIR}/encrypted")).unwrap() {
        let data = std::fs::read(file.unwrap().path()).unwrap();
        for _ in 0..300 {
            let mut data = data.clone();
            for _ in 0..1 + next(4) {
                let at = next(data.len());
                data[at] = next(256) as u8;
            }
            if let Ok(source) = Source::open_with_password(data, "user") {
                let _ = (source.info("Title"), source.page_content(1));
                for image in source.page_images(1).unwrap_or_default() {
                    let _ = image.data();
                }
                let _ = source.page_forms(1);
                let _ = source.page_box(1, "trim");
            }
        }
    }
}

#[test]
fn documents_share_fonts_and_images() {
    fn send<T: Send + Sync>(_: &T) {}
    let png = read("conformance/in/rgba.png");
    let font = Font::from_bytes(read("conformance/in/DejaVuSans.ttf")).unwrap();
    let image = Image::from_bytes(png.clone()).unwrap();
    send(&(&font, &image));
    let make = |shared: bool| {
        let mut d = Document::new("P", "mm", "A4", "");
        d.set_creation_date(UNIX_EPOCH);
        if shared {
            d.add_font("dejavu", "", &font);
            let info = d.add_image("a", &image).unwrap();
            assert!((info.width() * d.get_conversion_ratio() - image.size().0 as f64).abs() < 1e-9);
            d.add_image("b", &image);
        } else {
            d.add_utf8_font_from_bytes("dejavu", "", read("conformance/in/DejaVuSans.ttf"));
            d.register_image_reader("a", png.as_slice());
            d.register_image_reader("b", png.as_slice());
        }
        d.set_font("dejavu", "", 12.0);
        d.add_page();
        d.cell(0.0, 10.0, "AV Привет");
        d.image("a", 10.0, 50.0, 20.0, 0.0, ImageOptions::default());
        d.image("b", 50.0, 50.0, 20.0, 0.0, ImageOptions::default());
        d.to_bytes().unwrap()
    };
    let want = make(false);
    assert!(make(true) == want && make(true) == want);
}

#[test]
fn missing_characters_can_be_hidden() {
    let mut d = Document::new("P", "pt", "", "");
    d.set_compression(false);
    d.add_page();
    d.set_font("Helvetica", "", 12.0);
    let (with, without) = (d.get_string_width("a漢b"), d.get_string_width("ab"));
    assert!(with > without);
    d.hide_missing_characters(true);
    assert_eq!(d.get_string_width("a漢b"), without);
    d.text(10.0, 10.0, "a漢b");
    d.multi_cell(100.0, 10.0, "漢漢 漢", "", "", false);
    assert!(has(&d.to_bytes().unwrap(), "[<6162>] TJ"));
}

#[test]
fn a_font_shrinks_until_the_text_fits() {
    let mut d = Document::new("P", "mm", "A4", "");
    d.add_page();
    d.set_font("Helvetica", "", 20.0);
    assert!(d.shrink_font_to_fit("short", 100.0, 8.0) && d.get_font_size().0 == 20.0);
    d.set_word_spacing(1.0);
    assert!(d.shrink_font_to_fit("a much longer text", 30.0, 2.0));
    assert!((29.99..=30.0).contains(&d.get_string_width("a much longer text")));
    assert!(!d.shrink_font_to_fit("a much longer text", 1.0, 5.0));
    assert_eq!(d.get_font_size().0, 5.0);
}

/// Files with rare ways to name their encryption. qpdf reads them too.
#[test]
fn a_stream_can_choose_its_encryption() {
    for (name, password) in [
        ("cf-reference", ""),
        ("crypt-filter", ""),
        ("crypt-filter-reference", ""),
        ("euro", "€uro"),
    ] {
        let source =
            Source::open_with_password(read(&format!("encrypted/{name}.pdf")), password).unwrap();
        let content = source.page_content(1).unwrap();
        assert_eq!(content.trim_ascii(), b"0 0 1 rg 10 10 50 50 re f", "{name}");
        assert_eq!(
            source.info("Title").unwrap().as_deref(),
            Some("Secret title")
        );
    }
}

/// Many names for one form must not fill the memory.
#[test]
fn forms_have_a_limit() {
    let names: String = (0..3_000).map(|i| format!("/F{i} 4 0 R")).collect();
    let form = " ".repeat(200_000);
    let objects = [
        "<</Type/Catalog/Pages 2 0 R>>".into(),
        "<</Type/Pages/Kids[3 0 R]/Count 1>>".into(),
        format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 9 9]/Resources<</XObject<<{names}>>>>>>"),
        format!("<</Subtype/Form/BBox[0 0 9 9]/Length 200000>>stream\n{form}\nendstream"),
    ];
    let (mut file, mut table) = ("%PDF-1.4\n".to_string(), String::new());
    for (i, object) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", file.len());
        file += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let at = file.len();
    file += &format!(
        "xref\n0 5\n0000000000 65535 f \n{table}trailer\n<</Size 5/Root 1 0 R>>\nstartxref\n{at}\n%%EOF"
    );
    let e = Source::open(file.into_bytes())
        .unwrap()
        .page_forms(1)
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::TooLarge);
}

#[test]
fn a_text_needs_a_real_width() {
    for (width, smallest) in [
        (-5.0, 1.0),
        (0.0, 0.0),
        (9.0, f64::NAN),
        (f64::INFINITY, 1.0),
    ] {
        let mut d = Document::new("P", "mm", "A4", "");
        d.set_font("Helvetica", "", 12.0);
        assert!(!d.shrink_font_to_fit("text", width, smallest));
        assert!(d.to_bytes().is_err(), "{width} {smallest}");
    }
}

/// The filter of an object stream that refers into the same stream once waited for itself.
#[test]
fn an_object_stream_cannot_need_itself() {
    for name in ["own-filter", "own-filter-plain"] {
        let source = Source::open_with_password(read(&format!("encrypted/{name}.pdf")), "");
        let e = source.and_then(|s| s.page_content(1)).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Damaged, "{name}: {e}");
    }
}
