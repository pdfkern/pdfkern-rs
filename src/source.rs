use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::{Deref, Range};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use crate::crypt::{Method, Opener, Permission};
use crate::error::Error;
use crate::filter::MAX_UNPACKED;
use crate::lexer::{Lexer, MAX_DEPTH, integer};
use crate::object::{Dict, Packed, Value, get, name, set};

/// An existing PDF file whose pages can be drawn in a new document. See
/// [`Document::import_page`](crate::Document::import_page).
///
/// It does not change and is cheap to clone, so many documents and threads may use it at the same time.
///
/// ```
/// use pdfkern::{Document, Source};
///
/// let mut letter = Document::new("P", "mm", "A4", "");
/// letter.add_page();
/// let source = Source::open(letter.to_bytes()?)?;
/// assert_eq!(source.page_count(), 1);
///
/// let mut pdf = Document::new("P", "mm", "A4", "");
/// let page = pdf.import_page(&source, 1)?;
/// pdf.add_page();
/// pdf.use_template(&page, 0.0, 0.0, 0.0, 0.0);
/// pdf.to_bytes()?;
/// # Ok::<(), pdfkern::Error>(())
/// ```
#[derive(Clone)]
pub struct Source(pub(crate) Arc<SourceData>);

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Source({} pages)", self.page_count())
    }
}

pub(crate) struct SourceData {
    file: Arc<[u8]>,
    /// Where the PDF starts in the file.
    start: usize,
    xref: HashMap<i64, Place>,
    root: Value,
    /// The dictionary of document information.
    pub info: Value,
    /// Undoes the encryption.
    opener: Option<Opener>,
    pub pages: Vec<SourcePage>,
    groups: Mutex<Groups>,
}

/// One use of a source: to open it, or to copy from it in one document. A small file can name or contain its objects so
/// that they are read again and again, so there is a limit for the work.
pub(crate) struct Reading<S> {
    source: S,
    /// The bytes that were read, again or not, without the data of streams.
    scanned: Cell<usize>,
    /// The size of the streams that were unpacked. Each page starts at 0.
    pub unpacked: Cell<usize>,
    /// The output of filters that was only the input of another one.
    pub wasted: Cell<usize>,
    /// The sizes of the streams that were searched for their end, by their place.
    ends: RefCell<HashMap<usize, usize>>,
    /// The filters of a stream are read.
    in_crypt: Cell<bool>,
    /// An object stream is read.
    in_group: Cell<bool>,
    /// The object streams that were used.
    used: RefCell<HashSet<i64>>,
    /// Their unpacked size.
    grouped: Cell<usize>,
}

impl<S: Deref<Target = SourceData>> Deref for Reading<S> {
    type Target = SourceData;

    fn deref(&self) -> &SourceData {
        &self.source
    }
}

#[derive(Default)]
struct Groups {
    /// The object streams that were read.
    known: HashMap<i64, Arc<Group>>,
    /// The size of their contents.
    unpacked: usize,
}

/// An unpacked object stream.
struct Group {
    data: Vec<u8>,
    /// Where each object starts and ends.
    parts: HashMap<i64, Range<usize>>,
}

/// Where an object is.
#[derive(Clone, Copy)]
enum Place {
    /// At a byte of the file.
    At(i64),
    /// In an object stream.
    In(i64),
    Free,
}

pub(crate) struct SourcePage {
    /// The number of its object.
    pub number: Option<i64>,
    pub media: [f64; 4],
    pub crop: Option<[f64; 4]>,
    pub contents: Value,
    pub resources: Arc<Value>,
    pub group: Value,
    /// Left, bottom, right, top.
    pub rect: [f64; 4],
    pub rotate: i64,
}

fn syntax(place: impl std::fmt::Display) -> Error {
    Error::damaged(format!("syntax error in {place}"))
}

fn find(data: &[u8], what: &[u8]) -> Option<usize> {
    data.windows(what.len()).position(|w| w == what)
}

impl Source {
    /// Reads a PDF file.
    pub fn open_file(path: impl AsRef<Path>) -> Result<Source, Error> {
        let path = path.as_ref();
        let wrong = |e: Error| e.within(path.display());
        let data = std::fs::read(path).map_err(|e| wrong(e.into()))?;
        Source::open(data).map_err(wrong)
    }

    /// Reads a PDF from memory. An encrypted or a damaged file is an error, also an encrypted one that needs no password:
    /// see [`open_with_password`](Self::open_with_password).
    pub fn open(data: impl Into<Arc<[u8]>>) -> Result<Source, Error> {
        Source::read(data.into(), None)
    }

    /// [`open`](Self::open) for an encrypted PDF. Either of its two passwords opens it, and an empty one opens a file that
    /// everybody may read. With another password the error has the kind
    /// [`WrongPassword`](crate::ErrorKind::WrongPassword). A file that is not encrypted opens with any password.
    ///
    /// The letters of the password are taken as they are given, as in [`Protection`](crate::Protection).
    ///
    /// It reads RC4 and AES with keys of 40 to 256 bits. Pages of the file can be imported, and then have the protection of
    /// the new document: look at [`permissions`](Self::permissions) when it matters what the author allows.
    ///
    /// ```
    /// use pdfkern::{Document, ErrorKind, Protection, Source};
    ///
    /// let mut pdf = Document::new("P", "mm", "A4", "");
    /// pdf.set_protection(Protection { user_password: "secret".into(), ..Protection::default() });
    /// let bytes = pdf.to_bytes()?;
    /// assert_eq!(Source::open_with_password(bytes.clone(), "secret")?.page_count(), 1);
    /// let wrong = Source::open_with_password(bytes, "other").unwrap_err();
    /// assert_eq!(wrong.kind(), ErrorKind::WrongPassword);
    /// # Ok::<(), pdfkern::Error>(())
    /// ```
    pub fn open_with_password(data: impl Into<Arc<[u8]>>, password: &str) -> Result<Source, Error> {
        Source::read(data.into(), Some(password))
    }

    fn read(file: Arc<[u8]>, password: Option<&str>) -> Result<Source, Error> {
        let head = file.get(..1024).unwrap_or(&file);
        let start = find(head, b"%PDF-").ok_or_else(|| Error::damaged("not a PDF file"))?;
        let s = SourceData {
            file,
            start,
            xref: HashMap::new(),
            root: Value::Null,
            info: Value::Null,
            opener: None,
            pages: Vec::new(),
            groups: Mutex::default(),
        };
        let mut r = Reading::new(Box::new(s));
        r.read_xref(password)
            .map_err(|e| e.within("read the PDF"))?;
        r.source.pages = r.read_pages().map_err(|e| e.within("read the pages"))?;
        Ok(Source(r.source.into()))
    }

    /// The number of pages.
    pub fn page_count(&self) -> usize {
        self.0.pages.len()
    }

    /// Whether the file is encrypted.
    pub fn is_encrypted(&self) -> bool {
        self.0.opener.is_some()
    }

    /// What the author allows a reader who has not the owner password. A file without encryption allows all.
    pub fn permissions(&self) -> Permission {
        self.0
            .opener
            .as_ref()
            .map_or(Permission::ALL, |o| o.permissions)
    }

    /// The version of PDF that the file starts with, such as "1.7".
    pub fn version(&self) -> String {
        let after = self.0.data().get(5..).unwrap_or_default();
        let version = after
            .iter()
            .take(8)
            .take_while(|c| c.is_ascii_digit() || **c == b'.');
        version.map(|c| char::from(*c)).collect()
    }
}

impl SourceData {
    fn data(&self) -> &[u8] {
        self.file.get(self.start..).unwrap_or_default()
    }

    /// The packed data of a stream, without its encryption.
    pub fn bytes(&self, packed: &Packed) -> Cow<'_, [u8]> {
        let data = self.data().get(packed.range.clone()).unwrap_or_default();
        match (&self.opener, packed.sealed) {
            (Some(opener), Some((n, generation, method))) => {
                opener.open(method, n, generation, data).into()
            }
            _ => data.into(),
        }
    }

    /// A lexer at a byte of the file, if there is one.
    fn lexer(&self, offset: i64) -> Option<Lexer<'_>> {
        let pos = usize::try_from(offset)
            .ok()
            .filter(|at| *at < self.data().len())?;
        Some(Lexer::new(self.data(), pos))
    }
}

impl Reading<Box<SourceData>> {
    /// Reads the tables of all revisions, the newest first.
    fn read_xref(&mut self, password: Option<&str>) -> Result<(), Error> {
        const MARKER: &[u8] = b"startxref";
        let data = self.data();
        let at = data.windows(MARKER.len()).rposition(|w| w == MARKER);
        let at = at.ok_or_else(|| Error::damaged("startxref is missing"))?;
        let mut next = VecDeque::from([Lexer::new(data, at + MARKER.len()).value(0)?]);
        let mut seen = HashSet::new();
        let (mut encrypt, mut id) = (Value::Null, Value::Null);
        while let Some(offset) = next.pop_front() {
            let Value::Int(offset) = offset else {
                return Err(Self::lost_table());
            };
            if self.lexer(offset).is_none() {
                return Err(Self::lost_table());
            }
            if !seen.insert(offset) {
                continue;
            }
            let trailer = self.read_section(offset)?;
            if password.is_none() && *get(&trailer, "Encrypt") != Value::Null {
                return Err(Error::encrypted("the file is encrypted"));
            }
            for (v, key) in [
                (&mut self.source.root, "Root"),
                (&mut self.source.info, "Info"),
                (&mut encrypt, "Encrypt"),
                (&mut id, "ID"),
            ] {
                if *v == Value::Null {
                    *v = get(&trailer, key).clone();
                }
            }
            match get(&trailer, "Prev") {
                Value::Null => {}
                v => next.push_back(v.clone()),
            }
        }
        if let Some(password) = password
            && encrypt != Value::Null
        {
            let damaged = || Error::damaged("the encryption of the file is damaged");
            let Value::Dict(d) = self.resolve_all(&encrypt, 4)? else {
                return Err(damaged());
            };
            let id = match self.list(&id)?.first() {
                Some(v) => self.resolve(v)?.into_owned(),
                None => Value::Null,
            };
            let id = if let Value::Str(id) = id {
                id
            } else {
                Vec::new()
            };
            self.source.opener = Some(Opener::new(&d, &id, password)?);
        }
        Ok(())
    }

    fn lost_table() -> Error {
        Error::damaged("the cross-reference table is not where the file says")
    }

    /// Keeps the newest place of an object. A file cannot have many more objects than bytes: a small one that says so
    /// would fill the memory.
    fn add(&mut self, n: i64, place: Place) -> Result<(), Error> {
        if !self.xref.contains_key(&n) {
            if self.xref.len() > self.data().len() + 100_000 {
                return Err(Error::too_large("the cross-reference table is too large"));
            }
            self.source.xref.insert(n, place);
        }
        Ok(())
    }

    /// Reads one cross-reference table or stream and returns its trailer.
    fn read_section(&mut self, offset: i64) -> Result<Dict, Error> {
        let file = self.file.clone();
        let data = file.get(self.start..).unwrap_or_default();
        let mut l = Lexer::new(
            data,
            usize::try_from(offset).map_err(|_| Self::lost_table())?,
        );
        let begin = l.pos;
        let trailer = self.read_table(&mut l);
        let counted = self.scan(l.read(begin));
        let trailer = trailer?;
        counted.map(|()| trailer)
    }

    fn read_table(&mut self, l: &mut Lexer<'_>) -> Result<Dict, Error> {
        l.skip_space();
        if !l.has("xref") {
            return self.read_xref_stream(l.pos as i64);
        }
        let wrong = || syntax("the cross-reference table");
        let mut free = Vec::new();
        loop {
            let first = l.value(0)?;
            if first == Value::Keyword(b"trailer".to_vec()) {
                break;
            }
            let (Value::Int(from @ 0..), Value::Int(count @ 0..)) = (first, l.value(0)?) else {
                return Err(wrong());
            };
            for i in 0..count {
                let n = from.wrapping_add(i);
                l.skip_space();
                let at = integer(l.word()).ok_or_else(wrong)?;
                l.skip_space();
                l.word();
                l.skip_space();
                match l.word() {
                    b"n" => self.add(n, Place::At(at))?,
                    b"f" => free.push(n),
                    _ => return Err(wrong()),
                }
            }
        }
        let Value::Dict(trailer) = l.value(0)? else {
            return Err(Error::damaged("the trailer is missing"));
        };
        // A file for old and new programs marks what the old ones cannot read as free, and gives its place in a stream.
        if let Value::Int(at) = get(&trailer, "XRefStm") {
            self.read_xref_stream(*at)?;
        }
        for n in free {
            self.add(n, Place::Free)?;
        }
        Ok(trailer)
    }

    fn read_xref_stream(&mut self, offset: i64) -> Result<Dict, Error> {
        let Value::Stream(d, mut packed) = self.object_at(offset)?.0 else {
            return Err(Self::lost_table());
        };
        packed.sealed = None; // this stream never is
        if !matches!(get(&d, "Type"), Value::Name(n) if n == b"XRef") {
            return Err(Self::lost_table());
        }
        let data = self.unpack_direct(&d, &packed)?;
        let Value::Array(w) = get(&d, "W") else {
            return Err(Error::damaged("the cross-reference stream has no widths"));
        };
        let &[
            Value::Int(a @ 0..=7),
            Value::Int(b @ 0..=7),
            Value::Int(c @ 0..=7),
        ] = w.as_slice()
        else {
            return Err(Error::damaged(
                "the cross-reference stream has wrong widths",
            ));
        };
        let size = (a + b + c) as usize;
        if size == 0 {
            return Err(Error::damaged(
                "the cross-reference stream has wrong widths",
            ));
        }
        let mut rows = data.chunks_exact(size);
        let whole = [Value::Int(0), get(&d, "Size").clone()];
        let index = match get(&d, "Index") {
            Value::Array(index) => index.as_slice(),
            _ => &whole,
        };
        for part in index.as_chunks().0 {
            let [Value::Int(from), Value::Int(count)] = *part else {
                return Err(Error::damaged(
                    "the cross-reference stream has a wrong index",
                ));
            };
            for i in 0..count {
                let Some(mut row) = rows.next() else { break };
                let mut field = |width: i64, standard| {
                    let (bytes, rest) = row.split_at_checked(width as usize).unwrap_or_default();
                    row = rest;
                    if width == 0 {
                        standard
                    } else {
                        bytes.iter().fold(0, |v, c| v << 8 | i64::from(*c))
                    }
                };
                let n = from.wrapping_add(i);
                match (field(a, 1), field(b, 0)) {
                    (0, _) => self.add(n, Place::Free)?,
                    (1, at) => self.add(n, Place::At(at))?,
                    // An object stream cannot have the number 0, which is always free.
                    (2, 0) => self.add(n, Place::At(0))?,
                    (2, group) => self.add(n, Place::In(group))?,
                    _ => {}
                }
            }
        }
        Ok(d)
    }
}

impl<S: Deref<Target = SourceData>> Reading<S> {
    pub fn new(source: S) -> Self {
        Self {
            source,
            scanned: Cell::new(0),
            unpacked: Cell::new(0),
            wasted: Cell::new(0),
            ends: RefCell::default(),
            in_crypt: Cell::new(false),
            in_group: Cell::new(false),
            used: RefCell::default(),
            grouped: Cell::new(0),
        }
    }

    /// Counts bytes that were read.
    pub fn scan(&self, n: usize) -> Result<(), Error> {
        self.scanned.set(self.scanned.get() + n);
        let size = self.data().len() + self.grouped.get();
        if self.scanned.get() > size.saturating_mul(10).saturating_add(8 << 20) {
            return Err(Error::too_large(
                "the objects of the file repeat or overlap too much",
            ));
        }
        Ok(())
    }

    /// Reads "12 0 obj ..." at a byte of the file and returns the value, without encryption, and its number.
    fn object_at(&self, offset: i64) -> Result<(Value, i64), Error> {
        let mut l = self
            .lexer(offset)
            .ok_or_else(|| Error::damaged("an object is outside the file"))?;
        let begin = l.pos;
        let mut data = 0;
        let object = self.read_object(&mut l, offset, &mut data);
        let counted = self.scan(l.read(begin) - data);
        let (mut v, n, generation) = object?;
        counted?;
        if let Some(opener) = &self.opener {
            opener.open_strings(n, generation, &mut v);
        }
        if let Value::Stream(d, packed) = &mut v {
            self.take_crypt(d, packed, (n, generation))?;
        }
        Ok((v, n))
    }

    /// Finds out how a stream is encrypted, and removes the filter Crypt, which can say so. An unencrypted file can have it
    /// too.
    fn take_crypt(
        &self,
        d: &mut Dict,
        packed: &mut Packed,
        (n, generation): (i64, i64),
    ) -> Result<(), Error> {
        if self.in_group.get() {
            check_direct(d)?; // the group is locked while it is read
        }
        let Some(opener) = &self.opener else {
            if first_is_crypt(get(d, "Filter")) {
                self.remove_crypt(d)?;
            }
            return Ok(());
        };
        let mut method = opener.streams;
        if opener.plain_metadata && *get(d, "Type") == name("Metadata") {
            method = Method::Plain;
        }
        if self.in_group.get() {
            if first_is_crypt(get(d, "Filter")) {
                method = opener.method(get(&self.remove_crypt(d)?, "Name"))?;
            }
        } else if !self.in_crypt.replace(true) {
            // The filter may be a reference, even to this stream: what is read for it is not looked at again.
            let is_crypt = self
                .resolve(get(d, "Filter"))
                .map(|filter| first_is_crypt(&filter));
            let parms = is_crypt.and_then(|yes| yes.then(|| self.remove_crypt(d)).transpose());
            self.in_crypt.set(false);
            if let Some(parms) = parms? {
                method = opener.method(get(&parms, "Name"))?;
            }
        }
        packed.sealed = Some((n, generation, method));
        Ok(())
    }

    /// Removes the first filter of a stream and returns its parameters.
    fn remove_crypt(&self, d: &mut Dict) -> Result<Dict, Error> {
        let mut filters = self.list(get(d, "Filter"))?.into_owned();
        let mut params = self.list(get(d, "DecodeParms"))?.into_owned();
        filters.remove(0);
        let first = if params.is_empty() {
            Value::Null
        } else {
            params.remove(0)
        };
        let first = self.dict(&first)?.unwrap_or_default();
        let first = first
            .into_iter()
            .map(|(k, v)| Ok((k, self.resolve(&v)?.into_owned())))
            .collect::<Result<Dict, Error>>()?;
        set(d, "Filter", Value::Array(filters));
        set(d, "DecodeParms", Value::Array(params));
        Ok(first)
    }

    /// `data` gets the size of a stream that was not searched.
    fn read_object(
        &self,
        l: &mut Lexer<'_>,
        offset: i64,
        data: &mut usize,
    ) -> Result<(Value, i64, i64), Error> {
        l.skip_space();
        let n = integer(l.word());
        l.skip_space();
        let generation = integer(l.word()).unwrap_or_default();
        l.skip_space();
        let (Some(n), true) = (n, l.has("obj")) else {
            return Err(Error::damaged(format!("no object at byte {offset}")));
        };
        let d = match l.value(0)? {
            Value::Keyword(word) if word == b"endobj" => return Ok((Value::Null, n, generation)),
            Value::Keyword(_) => return Err(syntax(format_args!("object {n}"))),
            Value::Dict(d) => d,
            v => return Ok((v, n, generation)),
        };
        l.skip_space();
        if !l.has("stream") {
            return Ok((Value::Dict(d), n, generation));
        }
        let stream = |d, range| {
            let packed = Packed {
                range,
                sealed: None,
            };
            Ok((Value::Stream(d, packed), n, generation))
        };
        if !l.has("\r\n") && !l.has("\n") {
            l.has("\r");
        }
        let begin = l.pos;
        let size = self
            .length(get(&d, "Length"))
            .and_then(|size| usize::try_from(size).ok());
        if let Some(size) = size.filter(|size| *size <= l.rest().len()) {
            l.pos += size;
            l.skip_space();
            if l.has("endstream") {
                *data = size;
                return stream(d, begin..begin + size);
            }
            l.far = l.far.max(l.pos); // perhaps a long comment
            l.pos = begin;
        }
        // the length is wrong, or in an object stream
        let known = self.ends.borrow().get(&begin).copied();
        let size = match known {
            Some(size) => {
                *data = size;
                size
            }
            None => {
                let size = find(l.rest(), b"endstream")
                    .ok_or_else(|| Error::damaged("a stream does not end"))?;
                self.ends.borrow_mut().insert(begin, size);
                size
            }
        };
        l.pos += size;
        stream(d, begin..begin + size)
    }

    /// The length of a stream. It does not use `resolve`, because the length may refer to the stream itself.
    fn length(&self, v: &Value) -> Option<i64> {
        match v {
            Value::Int(n) => Some(*n),
            Value::SrcRef(n) => {
                let Some(Place::At(offset)) = self.xref.get(n) else {
                    return None;
                };
                let mut l = self.lexer(*offset)?;
                l.data = l.data.get(..l.pos + 100).unwrap_or(l.data); // an object with a number is short
                for _ in 0..2 {
                    // the number and the generation
                    l.skip_space();
                    l.word();
                }
                l.skip_space();
                if !l.has("obj") {
                    return None;
                }
                l.skip_space();
                integer(l.word())
            }
            _ => None,
        }
    }

    /// `unpack` for the streams that tell where the objects are. Their filters must not refer to objects.
    fn unpack_direct(&self, d: &Dict, packed: &Packed) -> Result<Vec<u8>, Error> {
        check_direct(d)?;
        self.unpack(d, &self.bytes(packed))
    }

    /// Reads an object by its number. An object that is not in the file is null.
    pub fn object(&self, n: i64) -> Result<Value, Error> {
        let group = match self.xref.get(&n) {
            None | Some(Place::Free) => return Ok(Value::Null),
            Some(Place::At(offset)) => {
                let (v, found) = self.object_at(*offset)?;
                if found != n {
                    return Err(Error::damaged(format!(
                        "object {n} is not where the file says"
                    )));
                }
                return Ok(v);
            }
            Some(Place::In(n)) => {
                let group = self.group(*n)?;
                if self.used.borrow_mut().insert(*n) {
                    self.grouped.set(self.grouped.get() + group.data.len());
                }
                group
            }
        };
        let Some(part) = group.parts.get(&n) else {
            return Ok(Value::Null);
        };
        self.scan(part.len())?;
        let data = group.data.get(..part.end).unwrap_or_default();
        match Lexer::new(data, part.start).value(0) {
            Ok(Value::Keyword(_)) => Err(syntax(format_args!("object {n}"))),
            v => v.map_err(|e| e.within(format_args!("object {n}"))),
        }
    }

    fn group(&self, n: i64) -> Result<Arc<Group>, Error> {
        let mut groups = self.groups.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(g) = groups.known.get(&n) {
            return Ok(g.clone());
        }
        let g = Arc::new(self.read_group(n, groups.unpacked)?);
        groups.unpacked += g.data.len();
        groups.known.insert(n, g.clone());
        Ok(g)
    }

    /// Reads an object stream.
    fn read_group(&self, n: i64, unpacked: usize) -> Result<Group, Error> {
        let none = || Error::damaged(format!("object {n} is no object stream"));
        let Some(Place::At(offset)) = self.xref.get(&n) else {
            return Err(none());
        };
        let before = self.in_group.replace(true);
        let object = self.object_at(*offset);
        self.in_group.set(before);
        let Value::Stream(d, packed) = object?.0 else {
            return Err(none());
        };
        let data = self.unpack_direct(&d, &packed)?;
        if unpacked + data.len() > MAX_UNPACKED {
            return Err(Error::too_large("the object streams are too large"));
        }
        let wrong = || syntax(format_args!("object stream {n}"));
        let number = |key| {
            if let Value::Int(v) = get(&d, key) {
                *v
            } else {
                0
            }
        };
        let first = usize::try_from(number("First")).map_err(|_| wrong())?;
        let mut head = Lexer::new(data.get(..first).ok_or_else(wrong)?, 0);
        let mut parts = HashMap::new();
        let mut starts = vec![data.len()];
        for _ in 0..number("N") {
            let (Ok(Value::Int(n)), Ok(Value::Int(at))) = (head.value(0), head.value(0)) else {
                return Err(wrong());
            };
            let at = usize::try_from(at)
                .ok()
                .filter(|at| *at <= data.len() - first)
                .ok_or_else(wrong)?;
            parts.insert(n, first + at..first + at);
            starts.push(first + at);
        }
        // Each object ends where the next one starts. Two at the same place would let a small file repeat a large object.
        starts.sort_unstable();
        for part in parts.values_mut() {
            let mut next = starts
                .iter()
                .skip(starts.partition_point(|at| *at < part.start) + 1);
            match next.next() {
                Some(end) if *end == part.start => {
                    return Err(Error::damaged(format!(
                        "two objects of object stream {n} are at the same place"
                    )));
                }
                Some(end) => part.end = *end,
                None => {} // it is empty, at the end of the data
            }
        }
        Ok(Group { data, parts })
    }

    /// Follows references to the value.
    pub fn resolve<'a>(&self, v: &'a Value) -> Result<Cow<'a, Value>, Error> {
        let mut v = Cow::Borrowed(v);
        for _ in 0..32 {
            let Value::SrcRef(n) = *v else { return Ok(v) };
            v = Cow::Owned(self.object(n)?);
        }
        Err(Error::damaged("references go in a circle"))
    }

    /// `resolve` also for what is in dictionaries, some levels deep.
    fn resolve_all(&self, v: &Value, levels: usize) -> Result<Value, Error> {
        let mut v = self.resolve(v)?.into_owned();
        if let (Value::Dict(d), 1..) = (&mut v, levels) {
            for v in d.values_mut() {
                *v = self.resolve_all(v, levels - 1)?;
            }
        }
        Ok(v)
    }

    /// The dictionary `v`, or nothing when it is null.
    pub fn dict(&self, v: &Value) -> Result<Option<Dict>, Error> {
        match self.resolve(v)?.into_owned() {
            Value::Null => Ok(None),
            Value::Dict(d) => Ok(Some(d)),
            _ => Err(Error::damaged("syntax error: want a dictionary")),
        }
    }

    /// The array `v`, or a list of the one value `v`.
    pub fn list<'a>(&self, v: &'a Value) -> Result<Cow<'a, [Value]>, Error> {
        Ok(match self.resolve(v)? {
            Cow::Borrowed(Value::Array(list)) => Cow::Borrowed(list.as_slice()),
            Cow::Owned(Value::Array(list)) => Cow::Owned(list),
            v if *v == Value::Null => Cow::Borrowed(&[]),
            v => Cow::Owned(vec![v.into_owned()]),
        })
    }

    /// Reads the streams of a page. It may use one many times: that one is read once.
    pub fn contents(&self, v: &Value) -> Result<Contents, Error> {
        let (mut read, mut streams) = (HashMap::new(), Vec::new());
        for v in self.list(v)?.iter() {
            let mut at = None;
            read.insert(at, v.clone());
            for _ in 0..32 {
                let Some(Value::SrcRef(n)) = read.get(&at) else {
                    break;
                };
                let n = *n;
                at = Some(n);
                if let Entry::Vacant(place) = read.entry(at) {
                    place.insert(self.object(n)?);
                }
            }
            match read.get(&at) {
                Some(Value::Stream(..)) => streams.push(at),
                Some(Value::SrcRef(_)) => {
                    return Err(Error::damaged("references go in a circle"));
                }
                _ => {}
            }
        }
        Ok(Contents { read, streams })
    }

    /// Unpacks the streams of a page, each once, and puts a line feed after each.
    pub fn join(&self, contents: &Contents) -> Result<Vec<u8>, Error> {
        let (mut all, mut unpacked) = (Vec::new(), HashMap::new());
        for n in &contents.streams {
            let data = match (unpacked.entry(n), contents.read.get(n)) {
                (Entry::Occupied(known), _) => known.into_mut(),
                (Entry::Vacant(place), Some(Value::Stream(d, packed))) => {
                    place.insert(self.unpack(d, &self.bytes(packed))?)
                }
                _ => continue,
            };
            if all.len() + data.len() > MAX_UNPACKED {
                return Err(Error::too_large("the content of a page is too large"));
            }
            all.extend_from_slice(data);
            all.push(b'\n');
        }
        Ok(all)
    }

    /// Collects the pages with what they inherit.
    fn read_pages(&self) -> Result<Vec<SourcePage>, Error> {
        let root = self.dict(&self.root)?.unwrap_or_default();
        let mut walk = Walk {
            s: self,
            seen: HashSet::new(),
            known: HashMap::new(),
            pages: Vec::new(),
        };
        walk.node(get(&root, "Pages"), &Default::default(), 0)?;
        if walk.pages.is_empty() {
            return Err(Error::damaged("the file has no pages"));
        }
        Ok(walk.pages)
    }

    fn read_page(&self, node: &Dict, attrs: &Inherited) -> Result<SourcePage, Error> {
        let [resources, media, crop, rotate] = attrs;
        let media = self.rect(media)?.unwrap_or([0.0, 0.0, 612.0, 792.0]);
        let mut rect = media;
        let crop = self.rect(crop)?;
        if let Some(crop) = crop {
            // the part of the page that a viewer shows
            let [l, b, r, t] = crop;
            let shown = [
                l.max(media[0]),
                b.max(media[1]),
                r.min(media[2]),
                t.min(media[3]),
            ];
            if shown[0] < shown[2] && shown[1] < shown[3] {
                rect = shown;
            }
        }
        let rotate = match *self.resolve(rotate)? {
            Value::Int(n) => n.rem_euclid(360),
            _ => 0,
        };
        Ok(SourcePage {
            number: None,
            media,
            crop,
            contents: get(node, "Contents").clone(),
            resources: resources.clone(),
            group: get(node, "Group").clone(),
            rect,
            rotate,
        })
    }

    pub fn rect(&self, v: &Value) -> Result<Option<[f64; 4]>, Error> {
        if *self.resolve(v)? == Value::Null {
            return Ok(None);
        }
        let wrong = || Error::damaged("a page box has no four numbers");
        let list = self.list(v)?;
        if list.len() != 4 {
            return Err(wrong());
        }
        let mut b = [0.0; 4];
        for (to, v) in b.iter_mut().zip(list.iter()) {
            *to = match *self.resolve(v)? {
                Value::Int(n) => n as f64,
                Value::Exact(n) => n,
                _ => return Err(wrong()),
            };
        }
        let [x0, y0, x1, y1] = b;
        if x0 == x1 || y0 == y1 {
            return Err(Error::damaged("a page has no size"));
        }
        Ok(Some([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]))
    }
}

/// The filters of a stream that tells where objects are must not refer to objects.
fn check_direct(d: &Dict) -> Result<(), Error> {
    fn refers(v: &Value) -> bool {
        match v {
            Value::SrcRef(_) => true,
            Value::Array(list) => list.iter().any(refers),
            Value::Dict(d) => d.values().any(refers),
            _ => false,
        }
    }
    if refers(get(d, "Filter")) || refers(get(d, "DecodeParms")) {
        return Err(Error::damaged(
            "the filter of an object stream is a reference",
        ));
    }
    Ok(())
}

/// Reports a stream whose first filter is Crypt.
fn first_is_crypt(filter: &Value) -> bool {
    let first = match filter {
        Value::Array(list) => list.first(),
        v => Some(v),
    };
    matches!(first, Some(Value::Name(n)) if n == b"Crypt")
}

/// The streams of a page.
pub(crate) struct Contents {
    /// What was read, by the number of the object. None is an entry of the list itself.
    read: HashMap<Option<i64>, Value>,
    streams: Vec<Option<i64>>,
}

impl Contents {
    /// The stream, when there is only one.
    pub fn single(&self) -> Option<(&Dict, &Packed)> {
        match self.streams.as_slice() {
            [n] => match self.read.get(n) {
                Some(Value::Stream(d, packed)) => Some((d, packed)),
                _ => None,
            },
            _ => None,
        }
    }
}

const INHERITED: [&str; 4] = ["Resources", "MediaBox", "CropBox", "Rotate"];

/// The values of `INHERITED`. Many pages share one.
type Inherited = [Arc<Value>; 4];

struct Walk<'a, S> {
    s: &'a Reading<S>,
    seen: HashSet<i64>,
    /// What the references of `INHERITED` are. Many pages may refer to one object: read it once.
    known: HashMap<i64, Arc<Value>>,
    pages: Vec<SourcePage>,
}

impl<S: Deref<Target = SourceData>> Walk<'_, S> {
    fn node(&mut self, v: &Value, inherited: &Inherited, depth: usize) -> Result<(), Error> {
        if let Value::SrcRef(n) = v
            && !self.seen.insert(*n)
        {
            return Err(Error::damaged("the page tree goes in a circle"));
        }
        let node = self.s.dict(v)?;
        if depth > MAX_DEPTH {
            return Err(Error::damaged("the page tree is too deep"));
        }
        let Some(node) = node else {
            return Ok(());
        };
        let mut attrs = inherited.clone();
        for (attr, key) in attrs.iter_mut().zip(INHERITED) {
            match get(&node, key) {
                Value::Null => {}
                v => *attr = Arc::new(v.clone()),
            }
            if let Value::SrcRef(n) = **attr
                && key != "Resources"
            {
                if !self.known.contains_key(&n) {
                    self.known
                        .insert(n, Arc::new(self.s.resolve(attr)?.into_owned()));
                }
                if let Some(v) = self.known.get(&n) {
                    *attr = v.clone();
                }
            }
        }
        let kids = match get(&node, "Kids") {
            Value::Null => {
                let page = self.s.read_page(&node, &attrs);
                let mut page =
                    page.map_err(|e| e.within(format_args!("page {}", self.pages.len() + 1)))?;
                if let Value::SrcRef(n) = v {
                    page.number = Some(*n);
                }
                self.pages.push(page);
                return Ok(());
            }
            kids => self.s.list(kids)?,
        };
        for kid in kids.iter() {
            if !matches!(kid, Value::SrcRef(_)) {
                return Err(Error::damaged(
                    "the page tree has a page that is no reference",
                ));
            }
            self.node(kid, &attrs, depth + 1)?;
        }
        Ok(())
    }
}
