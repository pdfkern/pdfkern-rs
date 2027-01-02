use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

use crate::document::{Document, Page, Resource};
use crate::error::Error;
use crate::object::{Dict, Num as N, Ref, Value, append_value, array, dict, get, name, set};
use crate::output::Writer;
use crate::source::Source;

/// A page of an existing PDF file, or a drawing of [`Document::create_template`]. [`Document::use_template`] draws it.
///
/// It is cheap to clone.
#[derive(Clone)]
pub struct Template(Arc<Inner>);

impl std::fmt::Debug for Template {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Template({:?})", self.size())
    }
}

struct Inner {
    /// Left, bottom, right, top, in points.
    rect: [f64; 4],
    rotate: i64,
    k: f64,
    kind: Kind,
}

enum Kind {
    /// The index of a page.
    Imported(Source, usize),
    /// With the identity of its document.
    Drawn(Page, Arc<()>),
    #[cfg(feature = "svg")]
    Svg(crate::svg::Drawing),
    /// The drawing failed.
    None,
}

impl PartialEq for Template {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Template {}

impl Hash for Template {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}

impl Document {
    /// Makes a drawing of the size of the page, which [`use_template`](Self::use_template) can draw many times. It is
    /// stored once.
    ///
    /// In the function, all that draws goes to the template. It cannot start pages or set bookmarks and page boxes, and its
    /// links are lost. What the function sets, such as colours, margins and headers, ends with it. Unless it calls
    /// [`set_alpha`](Self::set_alpha), the drawing has the transparency of the moment of `use_template`.
    ///
    /// ```
    /// # let mut pdf = pdfkern::Document::new("P", "mm", "A4", "");
    /// let red = pdfkern::Color::rgb(200, 40, 40);
    /// let logo = pdf.create_template(|pdf| {
    ///     pdf.set_fill_color(red);
    ///     pdf.circle(20.0, 20.0, 8.0, "F");
    /// });
    /// for _ in 0..3 {
    ///     pdf.add_page();
    ///     pdf.use_template(&logo, 0.0, 0.0, 0.0, 0.0);
    /// }
    /// # pdf.to_bytes().unwrap();
    /// ```
    pub fn create_template(&mut self, draw: impl FnOnce(&mut Document)) -> Template {
        self.create_template_custom((0.0, 0.0), (self.setup.w, self.setup.h), draw)
    }

    /// [`create_template`](Self::create_template) for a part of the page: the rectangle of a size with its top-left corner
    /// at a point. What is drawn outside of it is cut off.
    pub fn create_template_custom(
        &mut self,
        (x, y): (f64, f64),
        (w, h): (f64, f64),
        draw: impl FnOnce(&mut Document),
    ) -> Template {
        let k = self.k;
        let template = |rect, kind| {
            Template(Arc::new(Inner {
                rect,
                rotate: 0,
                k,
                kind,
            }))
        };
        let failed = || template([0.0; 4], Kind::None);
        if self.error.is_some() {
            return failed();
        }
        if self.closed || !(w > 0.0 && h > 0.0) || (w + h).is_infinite() {
            self.set_error(format!("a template of {w} x {h} is not possible"));
            return failed();
        }
        let (state, setup, nested) = (
            self.state.clone(),
            self.setup,
            std::mem::take(&mut self.nested),
        );
        let hooks = std::mem::take(&mut self.hooks);
        let (layer, onto) = (self.layer.take(), self.drawn.replace(Page::default()));
        (self.setup.w, self.setup.h) = (x + w, y + h);
        (self.setup.x, self.setup.y) = (setup.left, setup.top);
        self.state.alpha = None;
        self.put_state();
        draw(self);
        self.end_layer();
        if self.nested != 0 {
            self.set_error("a template does not end its clipping or transformation");
        }
        (self.state, self.setup, self.nested, self.layer) = (state, setup, nested, layer);
        self.hooks = hooks;
        let drawn = std::mem::replace(&mut self.drawn, onto);
        match drawn {
            Some(page) if self.error.is_none() => template(
                [x * k, 0.0, (x + w) * k, h * k],
                Kind::Drawn(page, self.identity.clone()),
            ),
            _ => failed(),
        }
    }

    /// Takes a page of a PDF file, the first one being 1. What several pages share is stored once.
    ///
    /// Links, notes and form fields of the page are not taken.
    pub fn import_page(&mut self, source: &Source, page: usize) -> Result<Template, Error> {
        let Some((index, p)) = page
            .checked_sub(1)
            .and_then(|i| Some((i, source.0.pages.get(i)?)))
        else {
            return Err(Error::new(format!(
                "there is no page {page}, the file has {}",
                source.page_count()
            )));
        };
        let template = self
            .imports
            .entry((Arc::as_ptr(&source.0).addr(), index))
            .or_insert_with(|| {
                let kind = Kind::Imported(source.clone(), index);
                Template(Arc::new(Inner {
                    rect: p.rect,
                    rotate: p.rotate,
                    k: self.k,
                    kind,
                }))
            });
        Ok(template.clone())
    }

    /// [`import_page`](Self::import_page) for a file, which is read once for the document.
    pub fn import_page_from_file(
        &mut self,
        path: impl AsRef<Path>,
        page: usize,
    ) -> Result<Template, Error> {
        let path = path.as_ref();
        let source = match self.sources.get(path) {
            Some(source) => source.clone(),
            None => {
                let source = Source::open_file(path)?;
                self.sources.insert(path.into(), source.clone());
                source
            }
        };
        self.import_page(&source, page)
            .map_err(|e| e.within(path.display()))
    }

    /// Draws a page of [`import_page`](Self::import_page) or a drawing of [`create_template`](Self::create_template) with
    /// its top-left corner at (x, y). Without a width and a height it keeps its size; when only one is 0, it follows from
    /// the other.
    pub fn use_template(&mut self, template: &Template, x: f64, y: f64, mut w: f64, mut h: f64) {
        if !self.on_page("a template") {
            return;
        }
        match &template.0.kind {
            Kind::None => return self.set_error("the template was not drawn"),
            Kind::Drawn(_, owner) if !Arc::ptr_eq(owner, &self.identity) => {
                return self.set_error("the template belongs to another document");
            }
            _ => {}
        }
        let (width, height) = template.size_in(self.k);
        if w == 0.0 && h == 0.0 {
            (w, h) = (width, height);
        } else if w == 0.0 {
            w = h * width / height;
        } else if h == 0.0 {
            h = w * height / width;
        }
        // The page expects the state in which every page starts, not the colours and lines of this document.
        let k = self.k;
        let (sx, sy, x, y) = (
            N(w / width),
            N(h / height),
            N(x * k),
            N((self.setup.h - y - h) * k),
        );
        let id = self.resource(Resource::Template(template.clone()));
        self.put(format_args!(
            "q 0 g 0 G 1 w 0 J 0 j 10 M [] 0 d {sx} 0 0 {sy} {x} {y} cm /{id} Do Q\n"
        ));
    }
}

impl Template {
    /// Reads an SVG, for the feature `svg` of this crate. Every document can draw the template, and stores it once. A pixel
    /// of the SVG is 1/96 inch, and [`size`](Self::size) is in points.
    ///
    /// Paths, lines, gradients, clippings, images and opacity stay sharp in any size. PDF has no filters, such as blur: an
    /// element with a filter, a mask, a pattern, or a gradient that repeats or is partly transparent becomes a picture.
    ///
    /// A text becomes outlines, which a reader cannot search. `fonts` has the family, the style as in
    /// [`add_font`](Document::add_font), and the font. A text without a font here is an error, and so are an image that is
    /// not in the SVG itself and a damaged SVG. A bold or italic text takes the regular font of its family when that style is
    /// not in `fonts`.
    ///
    /// Use it only for an SVG that you trust, such as a chart of your own program. resvg has no limit for references between
    /// elements: a small file that is made to do harm can take very long or end the program with a stack overflow. Elements and attributes that SVG does not have are left out.
    ///
    /// ```
    /// use pdfkern::{Document, Template};
    ///
    /// let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="96" height="48">
    ///     <circle cx="24" cy="24" r="20" fill="teal"/></svg>"#;
    /// let chart = Template::from_svg(svg, &[])?;
    /// assert_eq!(chart.size(), (72.0, 36.0));
    /// let mut pdf = Document::new("P", "mm", "A4", "");
    /// pdf.add_page();
    /// pdf.use_template(&chart, 20.0, 20.0, 100.0, 0.0);
    /// pdf.to_bytes()?;
    /// # Ok::<(), pdfkern::Error>(())
    /// ```
    #[cfg(feature = "svg")]
    pub fn from_svg(svg: &str, fonts: &[(&str, &str, &crate::Font)]) -> Result<Template, Error> {
        let drawing = crate::svg::Drawing::parse(svg, fonts).map_err(|e| e.within("SVG"))?;
        let (width, height) = drawing.size();
        Ok(Template(Arc::new(Inner {
            rect: [0.0, 0.0, width, height],
            rotate: 0,
            k: 1.0,
            kind: Kind::Svg(drawing),
        })))
    }

    /// The width and the height of the page as a viewer shows it, in the unit of the document that made the template.
    pub fn size(&self) -> (f64, f64) {
        self.size_in(self.0.k)
    }

    /// `size` in a unit of `k` points.
    fn size_in(&self, k: f64) -> (f64, f64) {
        let Inner {
            rect: [left, bottom, right, top],
            rotate,
            ..
        } = self.0.as_ref();
        let (width, height) = ((right - left) / k, (top - bottom) / k);
        if rotate % 180 == 0 {
            (width, height)
        } else {
            (height, width)
        }
    }

    pub(crate) fn write(&self, w: &mut Writer<'_>) -> Result<Ref, Error> {
        let [left, bottom, right, top] = self.0.rect;
        let matrix = match self.0.rotate {
            90 => [0.0, -1.0, 1.0, 0.0, -bottom, right],
            180 => [-1.0, 0.0, 0.0, -1.0, right, top],
            270 => [0.0, 1.0, -1.0, 0.0, top, -left],
            _ => [1.0, 0.0, 0.0, 1.0, -left, -bottom],
        };
        let mut form = dict([
            ("Type", name("XObject")),
            ("Subtype", name("Form")),
            ("BBox", array(self.0.rect)),
            ("Matrix", array(matrix)),
        ]);
        let (source, page) = match &self.0.kind {
            Kind::Imported(source, index) => (source, source.0.pages.get(*index)),
            Kind::Drawn(page, _) => {
                set(&mut form, "Resources", w.resources(page)?);
                return Ok(w.add_stream(form, w.doc.finish(&page.content)));
            }
            #[cfg(feature = "svg")]
            Kind::Svg(drawing) => return Ok(drawing.write(w)),
            Kind::None => return Err(Error::new("the template was not drawn")),
        };
        let page = page.ok_or_else(|| Error::new("the page does not exist"))?;
        let reading = w.reading(source);
        reading.unpacked.set(0);
        let resources = match &*page.resources {
            Value::Null => Dict::new().into(),
            v => w.copy(source, v),
        };
        set(&mut form, "Resources", resources);
        if page.group != Value::Null {
            set(&mut form, "Group", w.copy(source, &page.group));
        }
        // pages can share these, and each has its own copy
        let mut copied = Vec::new();
        append_value(&mut copied, &form.clone().into(), &mut |s| s.to_vec());
        reading.scan(copied.len())?;
        let contents = reading.contents(&page.contents)?;
        if let Some((d, packed)) = contents.single() {
            // it can stay packed
            for key in ["Filter", "DecodeParms"] {
                match get(d, key) {
                    Value::Null => {}
                    v => set(&mut form, key, w.copy(source, v)),
                }
            }
            return Ok(w.add_packed(form, &reading.bytes(packed)));
        }
        let all = reading.join(&contents)?;
        Ok(w.add_stream(form, all.into()))
    }
}
