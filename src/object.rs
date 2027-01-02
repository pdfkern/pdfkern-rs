use std::collections::BTreeMap;
use std::fmt;
use std::io::Write;
use std::ops::Range;

use crate::crypt::Method;
use crate::lexer::is_delimiter;

/// A value of a PDF file.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Value {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    /// A number of a [`Source`](crate::Source), which keeps all its decimals.
    Exact(f64),
    /// /Name
    Name(Vec<u8>),
    /// (text)
    Str(Vec<u8>),
    Array(Vec<Value>),
    Dict(Dict),
    /// A reference to an object of the document that is written.
    Ref(Ref),
    /// A reference to an object of a source. It is never written.
    SrcRef(i64),
    /// A stream of a source: its data is a part of the file, still packed. It is never written.
    Stream(Dict, Packed),
    /// A word that is no value: obj, stream, xref, ... It is never written.
    Keyword(Vec<u8>),
}

/// The packed data of a stream of a source, as it is in the file.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Packed {
    pub range: Range<usize>,
    /// The number and the generation of the object and how the data is encrypted, when it is.
    pub sealed: Option<(i64, i64, Method)>,
}

/// The entries in the order of writing.
pub(crate) type Dict = BTreeMap<Vec<u8>, Value>;

/// The number of an object of the document that is written.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Ref(pub usize);

impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Value::Int(v)
    }
}

impl From<usize> for Value {
    fn from(v: usize) -> Self {
        Value::Int(v as i64)
    }
}

impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Value::Real(v)
    }
}

impl From<Ref> for Value {
    fn from(v: Ref) -> Self {
        Value::Ref(v)
    }
}

impl From<Dict> for Value {
    fn from(v: Dict) -> Self {
        Value::Dict(v)
    }
}

impl From<Vec<Value>> for Value {
    fn from(v: Vec<Value>) -> Self {
        Value::Array(v)
    }
}

pub(crate) fn name(s: impl AsRef<[u8]>) -> Value {
    Value::Name(s.as_ref().to_vec())
}

pub(crate) fn string(s: impl AsRef<[u8]>) -> Value {
    Value::Str(s.as_ref().to_vec())
}

pub(crate) fn array<T: Into<Value>>(items: impl IntoIterator<Item = T>) -> Value {
    Value::Array(items.into_iter().map(Into::into).collect())
}

pub(crate) fn dict<const N: usize>(entries: [(&str, Value); N]) -> Dict {
    entries
        .into_iter()
        .map(|(k, v)| (k.as_bytes().to_vec(), v))
        .collect()
}

pub(crate) fn set(d: &mut Dict, key: &str, v: impl Into<Value>) {
    d.insert(key.as_bytes().to_vec(), v.into());
}

/// The value of a key, null when there is none.
pub(crate) fn get<'a>(d: &'a Dict, key: &str) -> &'a Value {
    static NULL: Value = Value::Null;
    d.get(key.as_bytes()).unwrap_or(&NULL)
}

/// Writes `v`. `seal` encrypts the strings.
pub(crate) fn append_value(b: &mut Vec<u8>, v: &Value, seal: &mut dyn FnMut(&[u8]) -> Vec<u8>) {
    match v {
        Value::Bool(v) => put(b, format_args!("{v}")),
        Value::Int(v) => put(b, format_args!("{v}")),
        Value::Real(v) => put(b, format_args!("{}", Num(*v))),
        Value::Exact(v) if v.is_infinite() => b.extend(if *v > 0.0 { b"+Inf" } else { b"-Inf" }),
        Value::Exact(v) => put(b, format_args!("{v}")),
        Value::Name(n) => append_name(b, n),
        Value::Ref(r) => put(b, format_args!("{} 0 R", r.0)),
        Value::Str(s) => append_string(b, &seal(s)),
        Value::Array(list) => {
            b.push(b'[');
            for (i, item) in list.iter().enumerate() {
                if i > 0 {
                    b.push(b' ');
                }
                append_value(b, item, seal);
            }
            b.push(b']');
        }
        Value::Dict(d) => {
            b.extend(b"<<");
            for (key, item) in d {
                append_name(b, key);
                b.push(b' ');
                append_value(b, item, seal);
                b.push(b'\n');
            }
            b.extend(b">>");
        }
        Value::Null | Value::SrcRef(_) | Value::Stream(..) | Value::Keyword(_) => b.extend(b"null"),
    }
}

/// Adds a formatted text.
pub(crate) fn put(b: &mut Vec<u8>, text: fmt::Arguments<'_>) {
    let _ = b.write_fmt(text); // a Vec does not fail
}

/// A number with at most 5 decimals. PDF has no exponents.
pub(crate) struct Num(pub f64);

impl fmt::Display for Num {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.0.is_finite() {
            return f.write_str("0");
        }
        let text = format!("{:.5}", self.0);
        let text = text.trim_end_matches('0').trim_end_matches('.');
        f.write_str(if text == "-0" { "0" } else { text })
    }
}

fn append_name(b: &mut Vec<u8>, name: &[u8]) {
    b.push(b'/');
    for &c in name {
        if c <= b' ' || c > b'~' || c == b'#' || is_delimiter(c) {
            put(b, format_args!("#{c:02X}"));
        } else {
            b.push(c);
        }
    }
}

fn append_string(b: &mut Vec<u8>, s: &[u8]) {
    b.push(b'(');
    for &c in s {
        match c {
            b'(' | b')' | b'\\' => b.extend([b'\\', c]),
            b'\r' => b.extend(b"\\r"), // a plain one is read as \n
            _ => b.push(c),
        }
    }
    b.push(b')');
}

/// A text for a reader of the document: a title, an author or a bookmark.
pub(crate) fn text_string(s: &str) -> Value {
    if s.is_ascii() {
        return string(s);
    }
    let mut out = vec![0xFE, 0xFF];
    out.extend(utf16_be(s));
    Value::Str(out)
}

pub(crate) fn utf16_be(s: &str) -> impl Iterator<Item = u8> {
    s.encode_utf16().flat_map(u16::to_be_bytes)
}
