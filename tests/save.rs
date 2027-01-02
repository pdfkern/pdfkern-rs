//! `save` over what is already there.

use std::fs;
use std::path::{Path, PathBuf};

use pdfkern::Document;

/// A folder of its own, which the test removes at the end.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pdfkern-{}-save-{name}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    dir
}

fn document() -> Document {
    Document::new("", "", "", "")
}

fn files(dir: &Path) -> usize {
    fs::read_dir(dir).unwrap().count()
}

#[test]
fn an_error_keeps_the_old_file() {
    let dir = folder("error");
    let file = dir.join("x.pdf");
    fs::write(&file, "old").unwrap();
    for path in [&file, &dir.join("new.pdf")] {
        // A link without set_link: only the output finds that.
        let mut d = document();
        d.add_page();
        let link = d.add_link();
        d.link(0.0, 0.0, 10.0, 10.0, link);
        assert!(d.error().is_none());
        assert!(d.save(path).is_err());
    }
    assert_eq!(fs::read(&file).unwrap(), b"old");
    assert_eq!(files(&dir), 1);
    fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn save_keeps_permissions_and_links() {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = folder("unix");
    let (file, link, dangling) = (dir.join("x.pdf"), dir.join("link"), dir.join("dangling"));
    let save = |path: &Path| {
        document().save(path).unwrap();
        assert!(fs::read(path).unwrap().starts_with(b"%PDF-"));
    };
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    let set = |path: &Path, mode: u32| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let is_link = |path: &Path| fs::symlink_metadata(path).unwrap().is_symlink();

    // A new file has the permissions that the umask gives.
    save(&file);
    fs::write(dir.join("plain"), "").unwrap();
    assert_eq!(mode(&file), mode(&dir.join("plain")));

    // An old file keeps its permissions, also through a link.
    set(&file, 0o604);
    symlink("x.pdf", &link).unwrap();
    save(&link);
    assert_eq!(mode(&file), 0o604);
    assert!(is_link(&link));
    symlink("target.pdf", &dangling).unwrap();
    save(&dangling);
    assert!(is_link(&dangling));
    assert_eq!(files(&dir), 5);

    document().save("/dev/null").unwrap();
    // /dev/fd/n of a pipe and of a regular file, as /dev/stdout that a shell redirects.
    let (mut read, write) = std::io::pipe().unwrap();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        read.read_to_end(&mut out).unwrap();
        out
    });
    document()
        .save(format!("/dev/fd/{}", write.as_raw_fd()))
        .unwrap();
    drop(write);
    assert!(reader.join().unwrap().starts_with(b"%PDF-"));
    let open = fs::File::create(dir.join("fd")).unwrap();
    document()
        .save(format!("/dev/fd/{}", open.as_raw_fd()))
        .unwrap();

    // A folder that takes no new file: the file itself is written. Root may write all.
    set(&dir, 0o500);
    if fs::File::create(dir.join("probe")).is_err() {
        save(&file);
        assert!(document().save(dir.join("new.pdf")).is_err());
        // A file that may not be written stays.
        set(&dir, 0o700);
        set(&file, 0o400);
        assert!(document().save(&file).is_err());
    }
    set(&dir, 0o700);
    fs::remove_dir_all(&dir).unwrap();
}
