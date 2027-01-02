# Changelog

## Unreleased

- `Source::open_with_password` opens encrypted PDF files: RC4 and AES, 40 to 256 bits. `ErrorKind::WrongPassword` is new.
  `Source::open` still refuses an encrypted file.
- A `Source` can be read: `version`, `info`, `permissions`, `is_encrypted`, `page_box`, `page_content`, `page_images` with
  their masks, and `page_forms`.
- `Font` and `Image` are read once and used by many documents, with `add_font` and `add_image`.
- `Template::from_svg` draws SVG, with the new feature `svg`, which needs Rust 1.89.
- `shrink_font_to_fit` makes a text fit in a width, and `hide_missing_characters` leaves out what no font has.
- `save` no longer destroys an existing file when the document has an error or the disk is full. It writes a temporary
  file in the same folder and renames it. So the file loses its old owner and group, and gets a new inode: other hard
  links keep the old content. Saving fails, with the old file kept, for a file of another user in a sticky folder and for
  a file that is a mount point of its own.

## 0.1.0

The first version: a port of pdfkern-go 0.2.6 with all of its features. The README lists what has another name.
