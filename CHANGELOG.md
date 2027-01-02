# Changelog

## Unreleased

- `save` no longer destroys an existing file when the document has an error or the disk is full. It writes a temporary
  file in the same folder and renames it. So the file gets a new owner (the user of the program) and a new inode: other
  hard links keep the old content. Change nothing unless you rely on these.

## 0.1.0

The first version: a port of pdfkern-go 0.2.6 with all of its features. The README lists what has another name.
