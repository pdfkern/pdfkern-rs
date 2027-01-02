use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::attach::Attachment;
use crate::crypt::Sealer;
use crate::document::{Document, Page, Resource};
use crate::error::Error;
use crate::filter::pack;
use crate::object::{Dict, Ref, Value, append_value, array, dict, get, name, put, set, string};
use crate::source::{Reading, Source, SourceData};

/// Writes the objects of a file.
pub(crate) struct Writer<'a> {
    pub doc: &'a Document,
    out: BufWriter<&'a mut dyn Write>,
    at: u64,
    /// Of the object with the number of the index plus 1.
    offsets: Vec<u64>,
    seal: Option<Sealer>,
    /// The fonts, images, ... that have a number.
    done: HashMap<Resource, Ref>,
    /// The attachments, by their address.
    files: HashMap<*const Attachment, Ref>,
    /// The objects of a source, by its address and their number there.
    copied: HashMap<(usize, i64), Ref>,
    todo: Vec<(Source, i64, Ref)>,
    /// What was read of the sources, by their address.
    reads: HashMap<usize, Rc<Reading<Arc<SourceData>>>>,
    error: Option<Error>,
}

impl Writer<'_> {
    fn write(&mut self, b: &[u8]) {
        if self.error.is_none() {
            self.at += b.len() as u64;
            self.error = self.out.write_all(b).err().map(Error::from);
        }
    }

    /// Encrypts a string or a stream of an object when the document is protected.
    fn sealed<'b>(&mut self, r: Ref, data: &'b [u8]) -> Cow<'b, [u8]> {
        match self.seal.as_ref().map(|seal| seal.seal(r.0, data)) {
            None => data.into(),
            Some(Ok(data)) => data.into(),
            Some(Err(e)) => {
                self.error.get_or_insert(e);
                Cow::default()
            }
        }
    }

    /// The number of an object that `put` writes later.
    pub fn alloc(&mut self) -> Ref {
        self.offsets.push(0);
        Ref(self.offsets.len())
    }

    /// Writes an object, whose end is still missing.
    fn begin(&mut self, r: Ref, v: &Value) {
        if let Some(offset) = r.0.checked_sub(1).and_then(|i| self.offsets.get_mut(i)) {
            *offset = self.at;
        }
        let mut b = format!("{} 0 obj\n", r.0).into_bytes();
        append_value(&mut b, v, &mut |s| self.sealed(r, s).into_owned());
        self.write(&b);
    }

    pub fn put(&mut self, r: Ref, v: impl Into<Value>) {
        self.begin(r, &v.into());
        self.write(b"\nendobj\n");
    }

    fn put_stream(&mut self, r: Ref, mut d: Dict, data: &[u8]) {
        let data = self.sealed(r, data);
        set(&mut d, "Length", data.len());
        self.begin(r, &d.into());
        self.write(b"\nstream\n");
        self.write(&data);
        self.write(b"\nendstream\nendobj\n");
    }

    pub fn add(&mut self, v: impl Into<Value>) -> Ref {
        let r = self.alloc();
        self.put(r, v);
        r
    }

    /// Adds a stream that is packed as `d` says.
    pub fn add_packed(&mut self, d: Dict, data: &[u8]) -> Ref {
        let r = self.alloc();
        self.put_stream(r, d, data);
        r
    }

    /// Packs data and adds it.
    pub fn add_stream(&mut self, mut d: Dict, data: Cow<'_, [u8]>) -> Ref {
        if self.doc.plain {
            return self.add_packed(d, &data);
        }
        set(&mut d, "Filter", name("FlateDecode"));
        self.add_packed(d, &pack(&data))
    }

    /// A value of a source for this file. The objects that it refers to are written by `copy_rest`.
    pub fn copy(&mut self, s: &Source, v: &Value) -> Value {
        match v {
            Value::SrcRef(n) => {
                let key = (Arc::as_ptr(&s.0).addr(), *n);
                if let Some(r) = self.copied.get(&key) {
                    return Value::Ref(*r);
                }
                let r = self.alloc();
                self.copied.insert(key, r);
                self.todo.push((s.clone(), *n, r));
                Value::Ref(r)
            }
            Value::Dict(d) => Value::Dict(self.copy_dict(s, d)),
            Value::Array(list) => Value::Array(list.iter().map(|v| self.copy(s, v)).collect()),
            v => v.clone(),
        }
    }

    fn copy_dict(&mut self, s: &Source, d: &Dict) -> Dict {
        d.iter()
            .map(|(k, v)| (k.clone(), self.copy(s, v)))
            .collect()
    }

    pub fn reading(&mut self, s: &Source) -> Rc<Reading<Arc<SourceData>>> {
        let read = self.reads.entry(Arc::as_ptr(&s.0).addr());
        read.or_insert_with(|| Rc::new(Reading::new(s.0.clone())))
            .clone()
    }

    fn copy_rest(&mut self) -> Result<(), Error> {
        while self.error.is_none()
            && let Some((source, n, r)) = self.todo.pop()
        {
            let reading = self.reading(&source);
            let v = reading.object(n);
            match v.map_err(|e| e.within(format_args!("object {n} of the imported file")))? {
                Value::Dict(d)
                    if ["Page", "Pages", "Catalog"]
                        .iter()
                        .any(|t| *get(&d, "Type") == name(t)) =>
                {
                    self.put(r, Value::Null); // a way back to the whole file
                }
                Value::Stream(d, packed) => {
                    reading.scan(packed.range.len())?; // streams can lie in each other
                    let d = self.copy_dict(&source, &d);
                    self.put_stream(r, d, &source.0.bytes(&packed));
                }
                v => {
                    let v = self.copy(&source, &v);
                    self.put(r, v);
                }
            }
        }
        Ok(())
    }

    /// Writes a font, an image, ... once.
    pub fn resource(&mut self, v: &Resource) -> Result<Ref, Error> {
        if let Some(r) = self.done.get(v) {
            return Ok(*r);
        }
        let doc = self.doc;
        let r = match v {
            Resource::Font(i) => doc.all_fonts.get(*i).map(|f| f.write(self)),
            Resource::Picture(i) => doc.pictures.get(*i).map(|p| p.write(self)),
            Resource::Template(t) => Some(t.write(self).map_err(|e| e.within("import a page"))?),
            Resource::Alpha(a) => Some(a.write(self)),
            Resource::Gradient(g) => Some(g.write(self)),
            Resource::Spot(i) => doc.spots.get(*i).map(|s| s.write(self)),
            Resource::Layer(i) => doc.layers.get(*i).map(|l| l.write(self)),
        };
        let r = r.ok_or_else(|| Error::new("a page uses something that does not exist"))?;
        self.done.insert(v.clone(), r);
        Ok(r)
    }

    /// Writes an attachment once.
    pub fn file(&mut self, file: &Arc<Attachment>) -> Ref {
        if let Some(r) = self.files.get(&Arc::as_ptr(file)) {
            return *r;
        }
        let r = file.write(self);
        self.files.insert(Arc::as_ptr(file), r);
        r
    }

    /// Writes what a page draws with.
    pub fn resources(&mut self, p: &Page) -> Result<Dict, Error> {
        let mut kinds: [(&str, Dict); 6] = [
            "Font",
            "XObject",
            "ExtGState",
            "Shading",
            "ColorSpace",
            "Properties",
        ]
        .map(|k| (k, Dict::new()));
        for (id, v) in &p.resources {
            let r = self.resource(v)?;
            let kind = match v {
                Resource::Font(_) => "Font",
                Resource::Picture(_) | Resource::Template(_) => "XObject",
                Resource::Alpha(_) => "ExtGState",
                Resource::Gradient(_) => "Shading",
                Resource::Spot(_) => "ColorSpace",
                Resource::Layer(_) => "Properties",
            };
            if let Some((_, d)) = kinds.iter_mut().find(|(k, _)| *k == kind) {
                set(d, id, r);
            }
        }
        Ok(kinds
            .into_iter()
            .filter(|(_, d)| !d.is_empty())
            .map(|(k, d)| (k.into(), d.into()))
            .collect())
    }
}

impl Document {
    /// Draws the last footer. [`output`](Self::output) calls it.
    pub fn close(&mut self) {
        if self.closed || self.error.is_some() {
            return;
        }
        if self.drawn.is_some() {
            return self.set_error("a template cannot finish the document");
        }
        if self.pages.is_empty() {
            self.add_page();
        }
        self.last = true;
        self.end_page();
        self.closed = true;
    }

    /// Writes the document to a file. The document goes into a temporary file in the same folder, which then takes the
    /// name, so that after an error a file that was there before stays as it is. The new file has the permissions of the
    /// old one, but not its owner and group, and other hard links keep the old content. A target that is not a regular
    /// file, and a file in a folder where no file can be made, is written directly. Saving fails, and keeps the old file,
    /// for a file of another user in a sticky folder and for a file that is a mount point of its own.
    ///
    /// See [`output`](Self::output).
    pub fn save(&mut self, path: impl AsRef<Path>) -> Result<(), Error> {
        self.close();
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        let path = path.as_ref();
        let at = |e: io::Error| Error::from(e).within(path.display());
        let (file, names) = create_output(path).map_err(at)?;
        let Some((temp, to)) = names else {
            return self.output(file);
        };
        let temp = Temp(temp);
        let mut file = file; // declared after the guard, so that it closes first
        self.output(&mut file)?;
        // Without this a power cut after the rename can leave an empty file, and a drop loses an error that the system
        // gives only when it writes to the disk.
        ignore_unsupported(file.sync_all()).map_err(at)?;
        drop(file); // Windows renames only a closed file
        std::fs::rename(&temp.0, &to).map_err(at)
    }

    /// The document as bytes. See [`output`](Self::output).
    pub fn to_bytes(&mut self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        self.output(&mut out)?;
        Ok(out)
    }

    /// Writes the document, or returns its first error. No page can be added afterwards.
    pub fn output(&mut self, mut out: impl Write) -> Result<(), Error> {
        self.close();
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        let mut info = dict([("CreationDate", string(pdf_date(self.created)))]);
        if let Some(modified) = self.modified {
            set(&mut info, "ModDate", string(pdf_date(modified)));
        }
        info.extend(self.info.clone());
        let mut w = Writer {
            doc: self,
            out: BufWriter::with_capacity(64 << 10, &mut out),
            at: 0,
            offsets: Vec::new(),
            seal: None,
            done: HashMap::new(),
            files: HashMap::new(),
            copied: HashMap::new(),
            todo: Vec::new(),
            reads: HashMap::new(),
            error: None,
        };
        let written = w.document(info);
        if let Some(e) = w.error.take() {
            return Err(e.within("write the document"));
        }
        drop(w);
        written.inspect_err(|e| self.set_error(e.clone()))
    }
}

/// The temporary file of [`Document::save`], which goes away with this also after a panic.
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        // Nothing is there after the rename, and after an error that one says more than this.
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Drops the error of a file system that cannot do what was asked, such as a sync on some network shares.
fn ignore_unsupported(result: io::Result<()>) -> io::Result<()> {
    match result {
        // macOS says ENOTSUP, which is not of the kind `Unsupported` on all versions of Rust.
        Err(e)
            if e.kind() == io::ErrorKind::Unsupported
                || cfg!(target_vendor = "apple") && e.raw_os_error() == Some(45) =>
        {
            Ok(())
        }
        result => result,
    }
}

/// Opens the file that [`Document::save`] writes. When that is a temporary file, it comes with its name and the one that
/// it gets at the end; else `path` itself is open.
fn create_output(path: &Path) -> io::Result<(File, Option<(PathBuf, PathBuf)>)> {
    let mut old = None;
    let to = match std::fs::metadata(path) {
        Ok(m) if m.is_file() => {
            File::options().write(true).open(path)?; // a file that may not be written is not replaced
            old = Some(m.permissions());
            std::fs::canonicalize(path).ok()
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.as_os_str().is_empty() => {
            // not a link to a file that is not there
            std::fs::symlink_metadata(path)
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                .then(|| path.to_path_buf())
        }
        _ => None,
    };
    if let Some(to) = to.filter(|to| to.file_name().is_some()) {
        let random = getrandom::u64().map_err(|e| io::Error::other(e.to_string()))?;
        let temp = to.with_file_name(format!(".pdfkern-{random:016x}"));
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if let Some(p) = &mut old {
            p.set_mode(p.mode() & 0o777);
            options.mode(p.mode());
        }
        match options.open(&temp) {
            Ok(file) => {
                if let Some(p) = old {
                    // The umask took bits away; a file system without permissions refuses.
                    let _ = file.set_permissions(p);
                }
                return Ok((file, Some((temp, to))));
            }
            // Only these errors allow to write the old file itself: after another one, such as a full disk, it must
            // stay. /dev/fd on macOS gives "not found".
            Err(e)
                if old.is_none()
                    || !matches!(
                        e.kind(),
                        io::ErrorKind::PermissionDenied
                            | io::ErrorKind::NotFound
                            | io::ErrorKind::ReadOnlyFilesystem
                    ) =>
            {
                return Err(e);
            }
            Err(_) => {}
        }
    }
    Ok((File::create(path)?, None))
}

impl Writer<'_> {
    fn document(&mut self, info: Dict) -> Result<(), Error> {
        let info = Value::Dict(info);
        let mut sum = Sha256::new();
        let mut text = Vec::new();
        append_value(&mut text, &info, &mut |s| s.to_vec());
        sum.update(text);
        for p in &self.doc.pages {
            sum.update(&p.content);
        }
        let id: Vec<u8> = sum.finalize().iter().copied().take(16).collect();
        let mut version = "1.7";
        if let Some(protection) = &self.doc.protection {
            let seal = Sealer::new(protection, &id)?;
            if !seal.is_rc4() {
                version = "2.0";
            }
            self.seal = Some(seal);
        }
        self.write(format!("%PDF-{version}\n%").as_bytes());
        self.write(b"\xE2\xE3\xCF\xD3\n");
        let root = self.pages()?;
        self.copy_rest()?;
        let id = Value::Str(id);
        let mut trailer = dict([
            ("Root", root.into()),
            ("Info", self.add(info).into()),
            ("ID", Value::Array(vec![id.clone(), id])),
        ]);
        if let Some(seal) = self.seal.take() {
            set(&mut trailer, "Encrypt", self.add(seal.dict)); // which itself is not encrypted
        }
        set(&mut trailer, "Size", self.offsets.len() + 1);
        let mut b = Vec::new();
        put(
            &mut b,
            format_args!("xref\n0 {}\n0000000000 65535 f \n", self.offsets.len() + 1),
        );
        for at in &self.offsets {
            put(&mut b, format_args!("{at:010} 00000 n \n"));
        }
        b.extend(b"trailer\n");
        append_value(&mut b, &trailer.into(), &mut |s| s.to_vec());
        put(&mut b, format_args!("\nstartxref\n{}\n%%EOF\n", self.at));
        self.write(&b);
        if let Err(e) = self.out.flush() {
            self.error.get_or_insert(e.into());
        }
        Ok(())
    }

    /// Writes the pages and all that they use, and returns the catalog.
    fn pages(&mut self) -> Result<Ref, Error> {
        let doc = self.doc;
        let parent = self.alloc();
        let pages: Vec<Ref> = doc.pages.iter().map(|_| self.alloc()).collect();
        for (p, r) in doc.pages.iter().zip(&pages) {
            let resources = self.resources(p)?;
            let contents = self.add_stream(Dict::new(), doc.finish(&p.content));
            let mut o = dict([
                ("Type", name("Page")),
                ("Parent", parent.into()),
                ("MediaBox", array([0.0, 0.0, p.w, p.h])),
                ("Resources", resources.into()),
                ("Contents", contents.into()),
            ]);
            for (kind, rect) in &p.boxes {
                set(&mut o, kind, array(*rect));
            }
            let links = doc.write_links(self, &p.links, &pages)?;
            if !links.is_empty() {
                set(&mut o, "Annots", links);
            }
            self.put(*r, o);
        }
        let kids = array(pages.iter().copied());
        self.put(
            parent,
            dict([
                ("Type", name("Pages")),
                ("Kids", kids),
                ("Count", pages.len().into()),
            ]),
        );
        let mut catalog = dict([("Type", name("Catalog")), ("Pages", parent.into())]);
        if !doc.bookmarks.is_empty() {
            set(&mut catalog, "Outlines", doc.write_bookmarks(self, &pages));
            set(&mut catalog, "PageMode", name("UseOutlines"));
        }
        doc.write_extras(self, &mut catalog, pages.first())?;
        Ok(self.add(catalog))
    }
}

/// A time as PDF has it, in UTC.
fn pdf_date(t: SystemTime) -> String {
    let seconds = match t.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs() as i64,
        Err(before) => {
            let before = before.duration();
            0i64.saturating_sub_unsigned(before.as_secs())
                .saturating_sub((before.subsec_nanos() > 0).into())
        }
    };
    let (days, second) = (seconds.div_euclid(86400), seconds.rem_euclid(86400));
    // the years start in March here, so that the day of a leap year is the last one
    let days = days + 719_468;
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let (year, month) = if month < 10 {
        (era * 400 + year, month + 3)
    } else {
        (era * 400 + year + 1, month - 9)
    };
    format!(
        "D:{year:04}{month:02}{day:02}{:02}{:02}{:02}Z",
        second / 3600,
        second / 60 % 60,
        second % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn dates() {
        for (seconds, want) in [
            (0, "D:19700101000000Z"),
            (951_782_399, "D:20000228235959Z"),
            (951_827_696, "D:20000229123456Z"),
            (1_735_689_599, "D:20241231235959Z"),
            (4_107_542_400, "D:21000301000000Z"),
        ] {
            assert_eq!(pdf_date(UNIX_EPOCH + Duration::from_secs(seconds)), want);
        }
        assert_eq!(
            pdf_date(UNIX_EPOCH - Duration::from_millis(500)),
            "D:19691231235959Z"
        );
        assert_eq!(
            pdf_date(UNIX_EPOCH - Duration::from_secs(60)),
            "D:19691231235900Z"
        );
    }

    #[test]
    fn only_an_unsupported_sync_is_ignored() {
        let sync = |e: io::Error| ignore_unsupported(Err(e)).is_ok();
        assert!(sync(io::ErrorKind::Unsupported.into()));
        assert_eq!(
            sync(io::Error::from_raw_os_error(45)),
            cfg!(target_vendor = "apple")
        );
        assert!(!sync(io::ErrorKind::StorageFull.into()));
    }

    #[test]
    fn the_temporary_file_goes_after_a_panic() {
        let path = std::env::temp_dir().join(format!("pdfkern-{}-panic", std::process::id()));
        assert!(File::create(&path).is_ok());
        let unwound = std::panic::catch_unwind(|| {
            let _temp = Temp(path.clone());
            std::panic::resume_unwind(Box::new(()));
        });
        assert!(unwound.is_err());
        assert!(!path.exists());
    }
}
