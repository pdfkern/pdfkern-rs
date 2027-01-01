#![doc = include_str!("../README.md")]

mod attach;
mod core_widths;
mod crypt;
mod document;
mod draw;
mod error;
mod filter;
mod font;
mod image;
mod lexer;
mod link;
mod object;
mod output;
mod paint;
mod script;
mod sfnt;
mod source;
mod table;
mod template;
mod text;

pub use attach::Attachment;
pub use crypt::{Cipher, Permission, Protection};
pub use document::Document;
pub use error::{Error, ErrorKind};
pub use image::{ImageInfo, ImageOptions};
pub use paint::Color;
pub use source::Source;
pub use table::{CellStyle, Run, Table, TableCell};
pub use template::Template;
