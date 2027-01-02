# Changelog

## Unreleased

- `save` no longer destroys an existing file when the document has an error or the disk is full. It writes a temporary
  file in the same folder and renames it. So the file loses its old owner and group, and gets a new inode: other hard
  links keep the old content. Saving fails, with the old file kept, for a file of another user in a sticky folder and for
  a file that is a mount point of its own.

## 0.1.0

The first version: a port of pdfkern-go 0.2.6 with all of its features. The README lists what has another name.
