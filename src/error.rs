use std::fmt;
use std::io;
use std::sync::Arc;

/// What went wrong, for a program that does something about it. The text of an [`Error`] says more.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// Reading or writing failed. [`source`](std::error::Error::source) has the error of the system.
    Io,
    /// A PDF file is encrypted, and it was opened without a password.
    Encrypted,
    /// A PDF file is encrypted, and the password is not one of it.
    WrongPassword,
    /// A font, an image or a PDF file is damaged, or it is a file of another type.
    Damaged,
    /// A font, an image or a PDF file uses something that this library does not read.
    Unsupported,
    /// An image or a PDF file is larger than this library takes, perhaps only after it is unpacked, or its
    /// parts repeat or overlap too much.
    TooLarge,
    /// All else, such as a call with a wrong value, or an error that the program gave to
    /// [`set_error`](crate::Document::set_error).
    Other,
}

/// Why a document could not be made, or a file could not be read.
#[derive(Clone, Debug)]
pub struct Error {
    kind: ErrorKind,
    text: String,
    source: Option<Arc<io::Error>>,
}

impl Error {
    fn of(kind: ErrorKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            source: None,
        }
    }

    pub(crate) fn new(text: impl Into<String>) -> Self {
        Self::of(ErrorKind::Other, text)
    }

    pub(crate) fn encrypted(text: impl Into<String>) -> Self {
        Self::of(ErrorKind::Encrypted, text)
    }

    pub(crate) fn wrong_password() -> Self {
        Self::of(
            ErrorKind::WrongPassword,
            "the password does not open the file",
        )
    }

    pub(crate) fn damaged(text: impl Into<String>) -> Self {
        Self::of(ErrorKind::Damaged, text)
    }

    pub(crate) fn unsupported(text: impl Into<String>) -> Self {
        Self::of(ErrorKind::Unsupported, text)
    }

    pub(crate) fn too_large(text: impl Into<String>) -> Self {
        Self::of(ErrorKind::TooLarge, text)
    }

    /// What went wrong.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The same error with the place where it happened before it.
    pub(crate) fn within(mut self, place: impl fmt::Display) -> Self {
        self.text = format!("{place}: {}", self.text);
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|e| e as _)
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self {
            kind: ErrorKind::Io,
            text: e.to_string(),
            source: Some(Arc::new(e)),
        }
    }
}

impl From<String> for Error {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<&str> for Error {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}
