use std::sync::Arc;

use crate::attach::Attachment;
use crate::document::Document;
use crate::error::Error;
use crate::object::{Dict, Ref, Value, dict, get, name, set, text_string};
use crate::output::Writer;

#[derive(Clone, Copy, Default)]
pub(crate) struct LinkTarget {
    /// The first page is 1. 0 is none.
    page: usize,
    /// Points from the bottom of the page.
    y: f64,
}

pub(crate) struct PageLink {
    /// In points.
    pub rect: [f64; 4],
    pub goal: Goal,
}

/// What a link opens.
pub(crate) enum Goal {
    /// The place of a number of `add_link`.
    Link(usize),
    Url(String),
    File(Arc<Attachment>),
}

pub(crate) struct Bookmark {
    text: String,
    level: usize,
    target: LinkTarget,
}

impl Document {
    /// A place of a page. Without a value it is the current y or the current page.
    fn target(&self, y: Option<f64>, page: Option<usize>) -> LinkTarget {
        let page = page.unwrap_or(self.number);
        let y = y.unwrap_or(self.setup.y);
        let found = page.checked_sub(1).and_then(|i| self.pages.get(i));
        LinkTarget {
            page,
            y: found.map_or(self.setup.h * self.k, |p| p.h) - y * self.k,
        }
    }

    /// Makes a link to a place in the document. [`set_link`](Self::set_link) sets the place.
    pub fn add_link(&mut self) -> usize {
        self.links.push(LinkTarget::default());
        self.links.len()
    }

    /// Sets where a link of [`add_link`](Self::add_link) goes: a y of a page. Without a y it is the current one, and
    /// without a page the current page. -1 is a real value here: use None for the current y.
    pub fn set_link(&mut self, link: usize, y: impl Into<Option<f64>>, page: Option<usize>) {
        // a page that cannot be is an error when the document is written
        let target = self.target(y.into(), page);
        match link.checked_sub(1).and_then(|i| self.links.get_mut(i)) {
            Some(link) => *link = target,
            None => self.set_error(format!("the link {link} does not exist")),
        }
    }

    /// Makes a rectangle of the page a link of [`add_link`](Self::add_link).
    pub fn link(&mut self, x: f64, y: f64, w: f64, h: f64, link: usize) {
        self.put_link(x, y, w, h, link, "");
    }

    /// Makes a rectangle of the page a link to a web address.
    pub fn link_string(&mut self, x: f64, y: f64, w: f64, h: f64, url: &str) {
        self.put_link(x, y, w, h, 0, url);
    }

    pub(crate) fn put_link(&mut self, x: f64, y: f64, w: f64, h: f64, link: usize, url: &str) {
        if !self.on_page("a link") {
            return;
        }
        let goal = if !url.is_empty() {
            Goal::Url(url.into())
        } else if (1..=self.links.len()).contains(&link) {
            Goal::Link(link)
        } else {
            return self.set_error(format!("the link {link} does not exist"));
        };
        self.put_goal(goal, x, y, w, h);
    }

    pub(crate) fn put_file(&mut self, file: Arc<Attachment>, x: f64, y: f64, w: f64, h: f64) {
        self.put_goal(Goal::File(file), x, y, w, h);
    }

    fn put_goal(&mut self, goal: Goal, x: f64, y: f64, w: f64, h: f64) {
        let (k, height) = (self.k, self.setup.h);
        let rect = [x * k, (height - y - h) * k, (x + w) * k, (height - y) * k];
        if let Some(page) = self.page() {
            page.links.push(PageLink { rect, goal });
        }
    }

    /// Adds an entry to the outline of the document. It goes to a y of the current page, or to the current y without one. The
    /// level starts at 0, and is at most one more than the one before.
    ///
    /// -1 is a real value here: use None for the current y.
    pub fn bookmark(&mut self, txt: &str, level: usize, y: impl Into<Option<f64>>) {
        if !self.on_page("a bookmark") {
            return;
        }
        if self.drawn.is_some() {
            return self.set_error("a template cannot have a bookmark");
        }
        let most = self.bookmarks.last().map_or(0, |b| b.level + 1);
        if level > most {
            return self.set_error(format!(
                "a bookmark of the level {level} is not possible here, at most {most}"
            ));
        }
        self.bookmarks.push(Bookmark {
            text: txt.into(),
            level,
            target: self.target(y.into(), None),
        });
    }

    /// Writes the outline and returns its root.
    pub(crate) fn write_bookmarks(&self, w: &mut Writer<'_>, pages: &[Ref]) -> Ref {
        let root = w.alloc();
        // the entries that are open, from the root to the last one: each waits for what comes below it
        let mut open = vec![Entry::new(root, dict([("Type", name("Outlines"))]))];
        let refs: Vec<Ref> = self.bookmarks.iter().map(|_| w.alloc()).collect();
        let mut done: Vec<(Ref, Dict)> = Vec::with_capacity(refs.len() + 1);
        for (b, r) in self.bookmarks.iter().zip(refs) {
            let mut item = dict([("Title", text_string(&b.text))]);
            if let Some(dest) = b.target.destination(pages) {
                set(&mut item, "Dest", dest);
            }
            while open.len() > b.level + 1
                && let Some(mut e) = open.pop()
            {
                if open.len() == b.level + 1 {
                    set(&mut e.item, "Next", r);
                    set(&mut item, "Prev", e.r);
                }
                done.push((e.r, e.item));
            }
            if let Some(above) = open.last_mut() {
                set(&mut item, "Parent", above.r);
                if *get(&above.item, "First") == Value::Null {
                    set(&mut above.item, "First", r);
                }
                set(&mut above.item, "Last", r);
                above.count += 1;
                // negative: the entries below are closed
                set(
                    &mut above.item,
                    "Count",
                    if above.r == root {
                        above.count
                    } else {
                        -above.count
                    },
                );
            }
            open.push(Entry::new(r, item));
        }
        done.extend(open.into_iter().map(|e| (e.r, e.item)));
        // in the order of their numbers, with the root at the end
        done.sort_by_key(|(r, _)| if *r == root { usize::MAX } else { r.0 });
        for (r, item) in done {
            w.put(r, item);
        }
        root
    }

    /// The links of a page.
    pub(crate) fn write_links(
        &self,
        w: &mut Writer<'_>,
        links: &[PageLink],
        pages: &[Ref],
    ) -> Result<Vec<Value>, Error> {
        let mut list = Vec::new();
        for l in links {
            let rect = crate::object::array(l.rect);
            let mut a = dict([
                ("Type", name("Annot")),
                ("Subtype", name("Link")),
                ("Rect", rect.clone()),
                ("Border", crate::object::array([0i64; 3])),
                ("F", Value::Int(4)),
            ]);
            match &l.goal {
                Goal::File(file) => {
                    let look = dict([
                        ("Type", name("XObject")),
                        ("Subtype", name("Form")),
                        ("BBox", rect),
                    ]);
                    let look = w.add_stream(look, (&[]).into()); // nothing
                    set(&mut a, "Subtype", name("FileAttachment"));
                    set(&mut a, "Contents", text_string(&file.description));
                    set(&mut a, "T", text_string(&file.filename));
                    set(&mut a, "AP", dict([("N", look.into())]));
                    set(&mut a, "FS", w.file(file));
                }
                Goal::Url(url) => {
                    set(
                        &mut a,
                        "A",
                        dict([("S", name("URI")), ("URI", crate::object::string(url))]),
                    );
                }
                Goal::Link(link) => {
                    let target = link
                        .checked_sub(1)
                        .and_then(|i| self.links.get(i))
                        .copied()
                        .unwrap_or_default();
                    let dest = target.destination(pages).ok_or_else(|| {
                        Error::new(format!(
                            "the link {link} goes to page {}, which does not exist",
                            target.page
                        ))
                    })?;
                    set(&mut a, "Dest", dest);
                }
            }
            list.push(a.into());
        }
        Ok(list)
    }
}

/// An entry of the outline that can still get entries below it.
struct Entry {
    r: Ref,
    item: Dict,
    count: i64,
}

impl Entry {
    fn new(r: Ref, item: Dict) -> Entry {
        Entry { r, item, count: 0 }
    }
}

impl LinkTarget {
    /// None when the page does not exist.
    fn destination(self, pages: &[Ref]) -> Option<Value> {
        let page = pages.get(self.page.checked_sub(1)?)?;
        Some(Value::Array(vec![
            Value::Ref(*page),
            name("XYZ"),
            Value::Int(0),
            self.y.into(),
            Value::Null,
        ]))
    }
}
