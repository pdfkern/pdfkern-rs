use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use crate::attach::Attachment;
use crate::crypt::Protection;
use crate::error::Error;
use crate::font::UsedFont;
use crate::image::{ImageInfo, Picture};
use crate::link::{Bookmark, LinkTarget, PageLink};
use crate::object::{Dict, put, set, string, text_string};
use crate::paint::{Alpha, Gradient, Ink, Layer, SpotColor};
use crate::source::Source;
use crate::template::Template;

/// A width and a height in points by the name of the page size, upright.
fn size_of(name: &str) -> Option<(f64, f64)> {
    Some(match name.to_lowercase().as_str() {
        "a0" => (2383.94, 3370.39),
        "a1" => (1683.78, 2383.94),
        "a2" => (1190.55, 1683.78),
        "a3" => (841.89, 1190.55),
        "a4" => (595.28, 841.89),
        "a5" => (419.53, 595.28),
        "a6" => (297.64, 419.53),
        "letter" => (612.0, 792.0),
        "legal" => (612.0, 1008.0),
        "tabloid" => (792.0, 1224.0),
        _ => return None,
    })
}

/// The name in PDF of a rectangle of `set_page_box`.
pub(crate) fn page_box(kind: &str) -> Option<&'static str> {
    let lower = kind.to_lowercase();
    Some(match lower.strip_suffix("box").unwrap_or(&lower) {
        "trim" => "TrimBox",
        "bleed" => "BleedBox",
        "art" => "ArtBox",
        "crop" => "CropBox",
        _ => return None,
    })
}

/// What a header or a footer gets back as it was.
#[derive(Clone)]
pub(crate) struct State {
    /// The place in `all_fonts`.
    pub font: Option<usize>,
    pub family: String,
    pub style: String,
    /// In points.
    pub font_size: f64,
    pub line_width: f64,
    pub draw: Ink,
    pub fill: Ink,
    pub text: Ink,
    pub line_cap: u8,
    pub join: u8,
    pub dash: Vec<f64>,
    pub dash_phase: f64,
    /// None in a template: that of `use_template`.
    pub alpha: Option<Alpha>,
    pub no_kerning: bool,
    pub word_spacing: f64,
    /// 0 fills the letters, 1 draws their line, 2 both, 3 none; 4 more: they also clip.
    pub text_mode: u8,
    /// The thickness of the underline, times that of the font.
    pub underline: f64,
}

/// What a template gets back as it was, besides the state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Setup {
    pub w: f64,
    pub h: f64,
    pub x: f64,
    pub y: f64,
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub cell_margin: f64,
    pub last_height: f64,
    pub auto_break: bool,
    pub break_margin: f64,
}

type Function<T> = Box<dyn FnMut(&mut Document) -> T + Send>;

/// A function of the program. It is not here while it runs, and can set another one or clear itself then.
#[derive(Default)]
enum Hook<T = ()> {
    #[default]
    None,
    Runs,
    Set(Function<T>),
}

impl<T> Hook<T> {
    /// Takes the function out to run it.
    fn take(&mut self) -> Option<Function<T>> {
        match std::mem::replace(self, Hook::Runs) {
            Hook::Set(f) => Some(f),
            other => {
                *self = other;
                None
            }
        }
    }

    fn put_back(&mut self, f: Function<T>) {
        if matches!(self, Hook::Runs) {
            *self = Hook::Set(f);
        }
    }
}

/// The functions of the program.
#[derive(Default)]
pub(crate) struct Hooks {
    header: Hook,
    footer: Hook,
    accept_break: Hook<bool>,
}

/// Something that a page draws with.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum Resource {
    Font(usize),
    Picture(usize),
    Template(Template),
    Alpha(Alpha),
    Gradient(Gradient),
    Spot(usize),
    Layer(usize),
}

#[derive(Default)]
pub(crate) struct Page {
    /// In points.
    pub w: f64,
    pub h: f64,
    pub content: Vec<u8>,
    pub resources: BTreeMap<String, Resource>,
    pub links: Vec<PageLink>,
    pub boxes: Boxes,
}

/// The rectangles for the print, by their names in PDF.
type Boxes = BTreeMap<&'static str, [f64; 4]>;

/// A PDF document that is being made.
///
/// It keeps its first error: later calls do nothing, and [`output`](Self::output) returns it.
///
/// The position (0, 0) is the top-left corner of a page. All lengths are in the unit of the document, except font sizes,
/// which are in points.
///
/// ```
/// use pdfkern::Document;
///
/// let mut pdf = Document::new("P", "mm", "A4", "");
/// pdf.set_font("Helvetica", "B", 16.0);
/// pdf.add_page();
/// pdf.cell(0.0, 10.0, "Invoice 12");
/// pdf.ln(15.0);
/// pdf.set_font("Helvetica", "", 11.0);
/// pdf.multi_cell(0.0, 5.0, "Thank you for your order. This text breaks at the right margin.", "", "L", false);
/// let bytes = pdf.to_bytes()?;
/// assert!(bytes.starts_with(b"%PDF-"));
/// # Ok::<(), pdfkern::Error>(())
/// ```
pub struct Document {
    pub(crate) state: State,
    pub(crate) setup: Setup,
    pub(crate) hooks: Hooks,
    pub(crate) error: Option<Error>,
    /// Points in a unit.
    pub(crate) k: f64,
    unit: &'static str,
    pub(crate) font_dir: PathBuf,

    pub(crate) pages: Vec<Page>,
    /// The template that is being drawn, in the function of `create_template`.
    pub(crate) drawn: Option<Page>,
    /// Of the current page, or 0 before the first one.
    pub(crate) number: usize,
    pub(crate) closed: bool,
    /// The size of the pages of `add_page`.
    default_size: (f64, f64),
    /// The clippings and transformations that are not ended.
    pub(crate) nested: usize,
    /// Where the page starts below its header.
    pub(crate) home: f64,
    /// In the header or the footer: no automatic page break.
    pub(crate) in_header: bool,
    /// The footer is that of the last page.
    pub(crate) last: bool,
    /// `set_alpha` was called.
    pub(crate) uses_alpha: bool,

    pub(crate) fonts: HashMap<String, usize>,
    /// Also those that another font replaced.
    pub(crate) all_fonts: Vec<UsedFont>,
    pub(crate) fallback: Vec<String>,
    /// The fallback of single families, by the key of the family without a style.
    pub(crate) fallback_of: HashMap<String, Vec<String>>,
    pub(crate) tfpdf: bool,
    /// A character that no font has is not drawn.
    pub(crate) hide_missing: bool,
    pub(crate) alias: String,
    pub(crate) images: HashMap<OsString, ImageInfo>,
    pub(crate) pictures: Vec<Arc<Picture>>,
    /// The places in `pictures`, by the hash of the file.
    pub(crate) picture_of: HashMap<[u8; 32], usize>,
    /// By the address of the source and the page.
    pub(crate) imports: HashMap<(usize, usize), Template>,
    pub(crate) sources: HashMap<PathBuf, Source>,
    /// The numbers of the resources.
    ids: HashMap<Resource, usize>,

    pub(crate) spots: Vec<SpotColor>,
    pub(crate) layers: Vec<Layer>,
    /// The layer that is open.
    pub(crate) layer: Option<usize>,
    pub(crate) layer_pane: bool,
    /// Of the next pages.
    boxes: Boxes,
    pub(crate) attachments: Vec<Arc<Attachment>>,
    pub(crate) script: String,
    pub(crate) xmp: Vec<u8>,
    pub(crate) zoom: &'static str,
    pub(crate) layout: &'static str,

    pub(crate) links: Vec<LinkTarget>,
    pub(crate) bookmarks: Vec<Bookmark>,
    pub(crate) info: Dict,
    pub(crate) created: SystemTime,
    pub(crate) modified: Option<SystemTime>,
    /// No compression.
    pub(crate) plain: bool,
    pub(crate) protection: Option<Protection>,
    /// Tells this document from others.
    pub(crate) identity: Arc<()>,
}

impl Document {
    /// Starts a document.
    ///
    /// The orientation is "P" (portrait) or "L" (landscape), the unit "pt", "mm", "cm" or "in", and the size "A0" to
    /// "A6", "Letter", "Legal" or "Tabloid". When empty they are "P", "mm" and "A4". `font_dir` is the folder of
    /// [`add_utf8_font`](Self::add_utf8_font).
    pub fn new(
        orientation: &str,
        unit: &str,
        size: &str,
        font_dir: impl Into<PathBuf>,
    ) -> Document {
        let mut error = None;
        let (k, unit) = match unit.to_lowercase().as_str() {
            "pt" | "point" => (1.0, "pt"),
            "" | "mm" => (72.0 / 25.4, "mm"),
            "cm" => (72.0 / 2.54, "cm"),
            "in" | "inch" => (72.0, "in"),
            _ => {
                error = Some(Error::new(format!("the unit {unit:?} is not known")));
                (1.0, "")
            }
        };
        let margin = 28.35 / k; // 1 cm
        let mut d = Document {
            state: State {
                font: None,
                family: String::new(),
                style: String::new(),
                font_size: 12.0,
                line_width: 0.567 / k,
                draw: Ink::default(),
                fill: Ink::default(),
                text: Ink::default(),
                line_cap: 0,
                join: 0,
                dash: Vec::new(),
                dash_phase: 0.0,
                alpha: Some(Alpha::default()),
                no_kerning: false,
                word_spacing: 0.0,
                text_mode: 0,
                underline: 1.0,
            },
            setup: Setup {
                w: 0.0,
                h: 0.0,
                x: 0.0,
                y: 0.0,
                left: margin,
                top: margin,
                right: margin,
                cell_margin: margin / 10.0,
                last_height: 0.0,
                auto_break: true,
                break_margin: 2.0 * margin,
            },
            hooks: Hooks::default(),
            error,
            k,
            unit,
            font_dir: font_dir.into(),
            pages: Vec::new(),
            drawn: None,
            number: 0,
            closed: false,
            default_size: (0.0, 0.0),
            nested: 0,
            home: 0.0,
            in_header: false,
            last: false,
            uses_alpha: false,
            fonts: HashMap::new(),
            all_fonts: Vec::new(),
            fallback: Vec::new(),
            fallback_of: HashMap::new(),
            tfpdf: false,
            hide_missing: false,
            alias: String::new(),
            images: HashMap::new(),
            pictures: Vec::new(),
            picture_of: HashMap::new(),
            imports: HashMap::new(),
            sources: HashMap::new(),
            ids: HashMap::new(),
            spots: Vec::new(),
            layers: Vec::new(),
            layer: None,
            layer_pane: false,
            boxes: Boxes::new(),
            attachments: Vec::new(),
            script: String::new(),
            xmp: Vec::new(),
            zoom: "",
            layout: "",
            links: Vec::new(),
            bookmarks: Vec::new(),
            info: Dict::new(),
            created: SystemTime::now(),
            modified: None,
            plain: false,
            protection: None,
            identity: Arc::default(),
        };
        set(
            &mut d.info,
            "Producer",
            string("github.com/pdfkern/pdfkern-rs"),
        );
        let mut size = d.get_page_size_str(if size.is_empty() { "A4" } else { size });
        if size == (0.0, 0.0) {
            size = (595.28 / d.k, 841.89 / d.k); // the document has an error, but measures go on
        }
        d.default_size = d.orient(orientation, size);
        (d.setup.w, d.setup.h) = d.default_size;
        d
    }

    /// Turns an upright size.
    fn orient(&mut self, orientation: &str, (w, h): (f64, f64)) -> (f64, f64) {
        match orientation.to_uppercase().as_str() {
            "" | "P" | "PORTRAIT" => (w, h),
            "L" | "LANDSCAPE" => (h, w),
            _ => {
                self.set_error(format!("the orientation {orientation:?} is not known"));
                (w, h)
            }
        }
    }

    /// The first error of the document.
    pub fn error(&self) -> Option<&Error> {
        self.error.as_ref()
    }

    /// Gives the document an error, unless it has one.
    pub fn set_error(&mut self, error: impl Into<Error>) {
        if self.error.is_none() {
            self.error = Some(error.into());
        }
    }

    /// Forgets the error. The document may lack what the failed call should have drawn.
    pub fn clear_error(&mut self) {
        self.error = None;
    }

    /// Reports that something can be drawn.
    pub(crate) fn on_page(&mut self, what: &str) -> bool {
        if !self.has_page() || self.closed {
            self.set_error(format!("there is no page for {what}, call add_page first"));
        }
        self.error.is_none()
    }

    fn has_page(&self) -> bool {
        self.drawn.is_some() || self.number > 0
    }

    /// The page or the template that is being drawn.
    pub(crate) fn page(&mut self) -> Option<&mut Page> {
        self.drawn
            .as_mut()
            .or_else(|| self.pages.get_mut(self.number.checked_sub(1)?))
    }

    /// Starts a page of the size of [`new`](Self::new).
    pub fn add_page(&mut self) {
        let (w, h) = self.default_size;
        self.add_page_size(w, h);
    }

    /// Starts a page of another size. The size is the upright one: "L" turns it. See
    /// [`add_page_size`](Self::add_page_size).
    pub fn add_page_format(&mut self, orientation: &str, size: (f64, f64)) {
        let (w, h) = self.orient(orientation, size);
        self.add_page_size(w, h);
    }

    /// Starts a page that is `w` wide and `h` high.
    pub fn add_page_size(&mut self, w: f64, h: f64) {
        if self.error.is_some() {
            return;
        }
        if self.closed {
            return self.set_error("the document is finished");
        }
        if self.drawn.is_some() {
            return self.set_error("a template cannot start a page");
        }
        if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
            return self.set_error(format!("a page of {w} x {h} is not possible"));
        }
        self.end_page();
        if self.error.is_some() {
            return;
        }
        self.pages.push(Page {
            w: w * self.k,
            h: h * self.k,
            boxes: self.boxes.clone(),
            ..Page::default()
        });
        self.number = self.pages.len();
        let s = &mut self.setup;
        (s.w, s.h, s.x, s.y) = (w, h, s.left, s.top);
        self.put_state();
        self.run_hook(|hooks| &mut hooks.header);
        self.home = self.setup.y;
    }

    /// Draws the footer of the current page.
    pub(crate) fn end_page(&mut self) {
        if !self.has_page() {
            return;
        }
        self.end_layer();
        if self.nested > 0 {
            return self.set_error("a clipping or a transformation is not ended on its page");
        }
        if self.number != self.pages.len() {
            // the footer of this page is drawn already
            self.set_page(self.pages.len());
            if self.error.is_some() {
                return;
            }
        }
        self.run_hook(|hooks| &mut hooks.footer);
        self.end_layer();
    }

    /// Calls a header or a footer and sets the font and the colours back.
    fn run_hook(&mut self, slot: fn(&mut Hooks) -> &mut Hook) {
        if self.in_header {
            return;
        }
        let Some(mut hook) = slot(&mut self.hooks).take() else {
            return;
        };
        let (saved, nested) = (self.state.clone(), self.nested);
        self.in_header = true;
        (self.state.text_mode, self.state.word_spacing) = (0, 0.0);
        hook(self);
        slot(&mut self.hooks).put_back(hook);
        self.end_layer();
        self.in_header = false;
        if self.nested != nested {
            self.set_error("a header or a footer does not end its clipping or transformation");
        }
        self.state = saved;
        if self.error.is_none() {
            self.put_state();
        }
    }

    /// Sets what is drawn at the start of every page. Below it the page starts.
    pub fn set_header_func(&mut self, draw: impl FnMut(&mut Document) + Send + 'static) {
        self.hooks.header = Hook::Set(Box::new(draw));
    }

    /// Ends [`set_header_func`](Self::set_header_func).
    pub fn clear_header_func(&mut self) {
        self.hooks.header = Hook::None;
    }

    /// Sets what is drawn at the end of every page.
    pub fn set_footer_func(&mut self, draw: impl FnMut(&mut Document) + Send + 'static) {
        self.hooks.footer = Hook::Set(Box::new(draw));
    }

    /// Ends [`set_footer_func`](Self::set_footer_func).
    pub fn clear_footer_func(&mut self) {
        self.hooks.footer = Hook::None;
    }

    /// [`set_footer_func`](Self::set_footer_func) with a function that is told whether the page is the last one.
    pub fn set_footer_func_lpi(
        &mut self,
        mut draw: impl FnMut(&mut Document, bool) + Send + 'static,
    ) {
        self.set_footer_func(move |d| draw(d, d.last));
    }

    /// Turns the automatic page break on or off. `margin` is the distance from the bottom of the page.
    pub fn set_auto_page_break(&mut self, auto: bool, margin: f64) {
        (self.setup.auto_break, self.setup.break_margin) = (auto, margin);
    }

    /// What [`set_auto_page_break`](Self::set_auto_page_break) set.
    pub fn get_auto_page_break(&self) -> (bool, f64) {
        (self.setup.auto_break, self.setup.break_margin)
    }

    /// The y below which a cell breaks the page.
    pub fn page_break_trigger(&self) -> f64 {
        self.setup.h - self.setup.break_margin
    }

    /// Sets the function that decides about an automatic page break. With false the page goes on. It may move the
    /// position, for example to the next column. While it runs it is not called again: a page break inside it follows
    /// [`set_auto_page_break`](Self::set_auto_page_break).
    pub fn set_accept_page_break_func(
        &mut self,
        accept: impl FnMut(&mut Document) -> bool + Send + 'static,
    ) {
        self.hooks.accept_break = Hook::Set(Box::new(accept));
    }

    /// Ends [`set_accept_page_break_func`](Self::set_accept_page_break_func).
    pub fn clear_accept_page_break_func(&mut self) {
        self.hooks.accept_break = Hook::None;
    }

    /// Reports that [`set_accept_page_break_func`](Self::set_accept_page_break_func) was called.
    pub(crate) fn asks_for_breaks(&self) -> bool {
        !matches!(self.hooks.accept_break, Hook::None)
    }

    /// Starts a page when something of the height `h` does not fit any more. The x stays.
    pub(crate) fn break_page(&mut self, h: f64) {
        if self.can_break() && self.setup.y + h > self.page_break_trigger() {
            self.next_part();
        }
    }

    /// Reports that a page break may be automatic here.
    pub(crate) fn can_break(&self) -> bool {
        !self.in_header && self.drawn.is_none() && self.number == self.pages.len()
    }

    /// Starts a page, or does what the function of `set_accept_page_break_func` does instead.
    pub(crate) fn next_part(&mut self) {
        let mut accept = self.setup.auto_break;
        if let Some(mut hook) = self.hooks.accept_break.take() {
            accept = hook(self);
            self.hooks.accept_break.put_back(hook);
        }
        if accept {
            let Setup { x, w, h, .. } = self.setup;
            self.add_page_size(w, h);
            self.setup.x = x;
        }
    }

    /// The number of the current page, or 0 before the first one.
    pub fn page_no(&self) -> usize {
        self.number
    }

    /// Goes back to a page, for example to fill in a table of contents, or on to the last one. The next
    /// [`add_page`](Self::add_page) adds a page after the last one. Except on the last page, no page break is automatic.
    pub fn set_page(&mut self, number: usize) {
        if !self.on_page("set_page") {
            return;
        }
        let Some(page) = number.checked_sub(1).and_then(|i| self.pages.get(i)) else {
            return self.set_error(format!("there is no page {number}"));
        };
        if self.nested > 0 || self.in_header || self.drawn.is_some() {
            return self.set_error(
                "set_page is not possible in a header, a footer, a template, a clipping or a transformation",
            );
        }
        let size = (page.w / self.k, page.h / self.k);
        self.end_layer();
        self.number = number;
        (self.setup.w, self.setup.h) = size;
        self.put_state();
    }

    /// The number of pages so far.
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// The width and the height of the current page.
    pub fn get_page_size(&self) -> (f64, f64) {
        (self.setup.w, self.setup.h)
    }

    /// The width and the height of a page, and the unit of the document.
    pub fn page_size(&self, number: usize) -> (f64, f64, &'static str) {
        let page = number.checked_sub(1).and_then(|i| self.pages.get(i));
        page.map_or((0.0, 0.0, self.unit), |p| {
            (p.w / self.k, p.h / self.k, self.unit)
        })
    }

    /// The width and the height of an upright page size of [`new`](Self::new) by its name. They are 0 for a name that is
    /// not known, which is an error.
    pub fn get_page_size_str(&mut self, size: &str) -> (f64, f64) {
        let (w, h) = size_of(size).unwrap_or_else(|| {
            self.set_error(format!("the page size {size:?} is not known"));
            (0.0, 0.0)
        });
        (w / self.k, h / self.k)
    }

    /// Sets a rectangle for the print, on the current page and all that follow: "trim" is the page after the cut, "bleed"
    /// the part that is printed, "art" the content, and "crop" what a viewer shows. Unlike everywhere else, `y` counts
    /// from the bottom of the page.
    pub fn set_page_box(&mut self, kind: &str, x: f64, y: f64, w: f64, h: f64) {
        let Some(key) = page_box(kind) else {
            return self.set_error(format!("the page box {kind:?} is not known"));
        };
        if self.drawn.is_some() {
            return self.set_error("a template cannot set a page box");
        }
        let rect = [x * self.k, y * self.k, (x + w) * self.k, (y + h) * self.k];
        self.boxes.insert(key, rect);
        if let Some(page) = self.page() {
            page.boxes.insert(key, rect);
        }
    }

    /// The left, top, right and bottom margin.
    pub fn get_margins(&self) -> (f64, f64, f64, f64) {
        let s = &self.setup;
        (s.left, s.top, s.right, s.break_margin)
    }

    /// Sets the margins. Without a right one it is the same as left. A negative right one, such as -1, is an
    /// error: use None for the same as left.
    pub fn set_margins(&mut self, left: f64, top: f64, right: impl Into<Option<f64>>) {
        let right = right.into();
        if let Some(right) = right.filter(|r| *r < 0.0) {
            return self.set_error(format!("a right margin of {right} is not possible"));
        }
        self.set_left_margin(left);
        (self.setup.top, self.setup.right) = (top, right.unwrap_or(left));
    }

    /// Sets the left margin. The position moves to it when it is outside.
    pub fn set_left_margin(&mut self, margin: f64) {
        self.setup.left = margin;
        if self.has_page() && self.setup.x < margin {
            self.setup.x = margin;
        }
    }

    /// Sets the top margin of the next pages.
    pub fn set_top_margin(&mut self, margin: f64) {
        self.setup.top = margin;
    }

    /// Sets the right margin.
    pub fn set_right_margin(&mut self, margin: f64) {
        self.setup.right = margin;
    }

    /// The space between the side of a cell and its text.
    pub fn get_cell_margin(&self) -> f64 {
        self.setup.cell_margin
    }

    /// Sets the space between the side of a cell and its text.
    pub fn set_cell_margin(&mut self, margin: f64) {
        self.setup.cell_margin = margin;
    }

    /// The x of the position.
    pub fn get_x(&self) -> f64 {
        self.setup.x
    }

    /// The y of the position.
    pub fn get_y(&self) -> f64 {
        self.setup.y
    }

    /// The position.
    pub fn get_xy(&self) -> (f64, f64) {
        (self.setup.x, self.setup.y)
    }

    /// Moves the position. A negative x counts from the right side.
    pub fn set_x(&mut self, x: f64) {
        self.setup.x = if x < 0.0 { x + self.setup.w } else { x };
    }

    /// Moves the position to `y` and to the left margin. A negative y counts from the bottom.
    pub fn set_y(&mut self, y: f64) {
        self.setup.x = self.setup.left;
        self.setup.y = if y < 0.0 { y + self.setup.h } else { y };
    }

    /// Moves the position.
    pub fn set_xy(&mut self, x: f64, y: f64) {
        self.set_y(y);
        self.set_x(x);
    }

    /// Moves the position to the top-left margins.
    pub fn set_home_xy(&mut self) {
        (self.setup.x, self.setup.y) = (self.setup.left, self.setup.top);
    }

    /// The number of points in a unit of the document.
    pub fn get_conversion_ratio(&self) -> f64 {
        self.k
    }

    /// A length in points in the unit of the document.
    pub fn point_convert(&self, points: f64) -> f64 {
        points / self.k
    }

    /// A length in the unit of the document in points.
    pub fn unit_to_point_convert(&self, length: f64) -> f64 {
        length * self.k
    }

    /// Sets the title.
    pub fn set_title(&mut self, title: &str) {
        self.set_info("Title", title);
    }

    /// Sets the subject.
    pub fn set_subject(&mut self, subject: &str) {
        self.set_info("Subject", subject);
    }

    /// Sets the author.
    pub fn set_author(&mut self, author: &str) {
        self.set_info("Author", author);
    }

    /// Sets the keywords.
    pub fn set_keywords(&mut self, keywords: &str) {
        self.set_info("Keywords", keywords);
    }

    /// Sets the name of the program that makes the document.
    pub fn set_creator(&mut self, creator: &str) {
        self.set_info("Creator", creator);
    }

    /// Sets the name of the library that makes the document.
    pub fn set_producer(&mut self, producer: &str) {
        self.set_info("Producer", producer);
    }

    fn set_info(&mut self, key: &str, value: &str) {
        if value.is_empty() {
            self.info.remove(key.as_bytes());
        } else {
            set(&mut self.info, key, text_string(value));
        }
    }

    /// Sets the date of the document. Without it, it is the time of [`new`](Self::new). Two documents with the same date
    /// and the same content are equal byte for byte, unless they are protected.
    pub fn set_creation_date(&mut self, date: SystemTime) {
        self.created = date;
    }

    /// Sets the date of the last change.
    pub fn set_modification_date(&mut self, date: SystemTime) {
        self.modified = Some(date);
    }

    /// Turns the compression of the pages and fonts on, as it is from the start, or off.
    pub fn set_compression(&mut self, compress: bool) {
        self.plain = !compress;
    }

    /// Encrypts the document.
    pub fn set_protection(&mut self, protection: Protection) {
        self.protection = Some(protection);
    }

    /// Makes the text of the document run as in the PHP library tFPDF: a character that no font has is drawn as a box, but
    /// counts as nothing when a text is aligned or broken, a line breaks only at a space, also in Chinese and Japanese (but
    /// not in Thai), and there is no kerning. Hebrew and Arabic still run from right to left: do not reverse them as for
    /// tFPDF. A program that moves from PHP then keeps its layout.
    pub fn set_tfpdf_compat(&mut self, on: bool) {
        self.tfpdf = on;
    }

    /// Leaves out the characters that no font has, instead of a box, or "?" in a standard font. They take no space, and the
    /// reader of the document does not see that something is missing: look at
    /// [`set_fallback_fonts`](Self::set_fallback_fonts) first.
    pub fn hide_missing_characters(&mut self, on: bool) {
        self.hide_missing = on;
    }

    /// The name of a font, an image, ... on the current page.
    pub(crate) fn resource(&mut self, v: Resource) -> String {
        let prefix = match v {
            Resource::Font(_) => "F",
            Resource::Picture(_) | Resource::Template(_) => "X",
            Resource::Alpha(_) => "G",
            Resource::Gradient(_) => "S",
            Resource::Spot(_) => "C",
            Resource::Layer(_) => "L",
        };
        let next = self.ids.len() + 1;
        let id = format!("{prefix}{}", self.ids.entry(v.clone()).or_insert(next));
        if let Some(page) = self.page() {
            page.resources.insert(id.clone(), v);
        }
        id
    }

    /// Adds to the page.
    pub(crate) fn put(&mut self, text: fmt::Arguments<'_>) {
        if let Some(page) = self.page() {
            put(&mut page.content, text);
        }
    }
}
