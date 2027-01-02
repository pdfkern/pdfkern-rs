//! SVG as a drawing of PDF. resvg reads the file and makes paths of all shapes and texts; this writes them.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::{Mutex, PoisonError};

use resvg::tiny_skia::{Path, PathSegment, Pixmap, Rect, Transform};
use resvg::usvg;
use sha2::{Digest, Sha256};
use usvg::filtra_types::Primitive;
use usvg::{FontKey, Node, Paint};

use crate::error::Error;
use crate::filter::MAX_UNPACKED;
use crate::font::{Font, font_key};
use crate::image::{Picture, read_picture, rgba_picture};
use crate::object::{Dict, Value, append_value, array, dict, name, put, set};
use crate::output::Writer;
use crate::paint::{BLENDS, blend};

/// The points of a pixel: 96 of them are an inch.
const PIXEL: f64 = 0.75;

/// The longer side of the drawing in pixels, for the parts that become a picture.
// shortcut: 240 dpi when it is as wide as A4, make it an option when somebody prints larger ones
const DETAIL: f32 = 2000.0;

/// The most pixels of all these pictures.
const MAX_PIXELS: u64 = 400_000_000;

/// The most pixels of one layer of them, such as the region of a filter.
const MAX_LAYER: f64 = 40_000_000.0;

/// The most work for them: the pixels of all layers, filters and tiles.
const MAX_WORK: f64 = 1e10;

/// A drawing that is ready to be written.
pub(crate) struct Drawing {
    /// In pixels.
    width: f32,
    height: f32,
    /// Each uses only parts before it.
    parts: Vec<Part>,
    content: Content,
}

/// Operators, in pixels from the top-left corner of the drawing, and the numbers of the parts that they name.
#[derive(Default)]
struct Content {
    ops: Vec<u8>,
    uses: BTreeSet<usize>,
}

enum Part {
    Picture(Picture),
    Form(Content),
    /// A graphics state, perhaps with a form whose shape cuts off what is drawn.
    State(Dict, Option<usize>),
    /// A gradient.
    Pattern(Dict),
}

/// Finds the fonts of the texts and notes what is missing, which usvg only leaves out.
struct Fonts<'a> {
    list: &'a [(&'a str, &'a str, &'a Font)],
    missing: Mutex<Option<String>>,
}

impl Fonts<'_> {
    fn miss(&self, what: String) {
        let mut missing = self.missing.lock().unwrap_or_else(PoisonError::into_inner);
        missing.get_or_insert(what);
    }
}

impl usvg::FontResolver for Fonts<'_> {
    fn select_font(&self, font: &usvg::Font) -> Option<FontKey> {
        let bold = if font.weight() >= 600 { "B" } else { "" };
        let italic = if font.style() == usvg::FontStyle::Normal {
            ""
        } else {
            "I"
        };
        let names: Vec<String> = font.families().iter().map(ToString::to_string).collect();
        for family in &names {
            let family = family.trim_matches(['"', '\'']);
            for style in [format!("{bold}{italic}"), String::new()] {
                let want = font_key(family, &style);
                let mut known = self.list.iter();
                if let Some(i) = known.position(|(f, s, _)| font_key(f, s) == want) {
                    return Some(FontKey(i as u64));
                }
            }
        }
        self.miss(format!("no font for the family {}", names.join(", ")));
        None
    }

    fn select_fallback(&self, c: char, _: &usvg::Font, used: &[FontKey]) -> Option<FontKey> {
        let mut keys = (0u64..).zip(self.list).map(|(i, f)| (FontKey(i), f));
        let found = keys.find(|(key, (_, _, f))| !used.contains(key) && f.0.glyph(c) != 0);
        if found.is_none() && !c.is_control() {
            self.miss(format!("no font for the character {c:?}"));
        }
        found.map(|(key, _)| key)
    }

    fn load(&self, key: FontKey) -> Option<usvg::FontData> {
        let (_, _, font) = self.list.get(usize::try_from(key.0).ok()?)?;
        Some(usvg::FontData::new(font.0.file(), 0))
    }
}

impl Drawing {
    pub fn parse(svg: &str, list: &[(&str, &str, &Font)]) -> Result<Drawing, Error> {
        let fonts = Fonts {
            list,
            missing: Mutex::new(None),
        };
        let options = usvg::Options {
            max_depth: 200, // each level takes some of the stack
            ..usvg::Options::default()
        };
        let data = usvg::ImageHrefResolver::default_data_resolver();
        let resolvers = usvg::Resolvers {
            image_href: usvg::ImageHrefResolver {
                resolve_data: Box::new(|mime, bytes, options, resolvers| {
                    let image = data(mime, bytes, options, resolvers);
                    if image.is_none() {
                        fonts.miss(format!("an image of the type {mime:?} is not supported"));
                    }
                    image
                }),
                // never a file: the SVG may come from a stranger
                resolve_string: Box::new(|_, _, _| {
                    fonts.miss("an image is not in the SVG itself".into());
                    None
                }),
            },
            font: &fonts,
        };
        let tree = usvg::Tree::from_str(svg, &options, &resolvers)
            .map_err(|e| Error::damaged(e.to_string()))?;
        drop(resolvers);
        let missing = fonts.missing.into_inner();
        if let Some(what) = missing.unwrap_or_else(PoisonError::into_inner) {
            return Err(Error::unsupported(what));
        }
        let size = tree.size();
        let mut maker = Maker {
            area: size.to_rect(0.0, 0.0).ok_or_else(empty)?,
            detail: DETAIL / size.width().max(size.height()),
            parts: Vec::new(),
            known: HashMap::new(),
            size: 0,
            pixels: 0,
            work: 0.0,
        };
        let mut content = Content::default();
        maker.group(&mut content, tree.root(), Transform::identity())?;
        Ok(Drawing {
            width: size.width(),
            height: size.height(),
            parts: maker.parts,
            content,
        })
    }

    /// The width and the height in points.
    pub fn size(&self) -> (f64, f64) {
        (
            f64::from(self.width) * PIXEL,
            f64::from(self.height) * PIXEL,
        )
    }

    pub fn write(&self, w: &mut Writer<'_>) -> crate::object::Ref {
        let mut refs: Vec<Value> = Vec::with_capacity(self.parts.len());
        for part in &self.parts {
            let r = match part {
                Part::Picture(p) => p.write(w),
                Part::Form(c) => self.form(w, c, &refs, None),
                Part::Pattern(d) => w.add(d.clone()),
                Part::State(d, mask) => {
                    let mut d = d.clone();
                    if let Some(form) = mask.and_then(|i| refs.get(i)) {
                        let mask = [("S", name("Alpha")), ("G", form.clone())];
                        set(&mut d, "SMask", dict(mask));
                    }
                    w.add(d)
                }
            };
            refs.push(r.into());
        }
        // PDF counts from the bottom
        let matrix = [PIXEL, 0.0, 0.0, -PIXEL, 0.0, self.size().1];
        self.form(w, &self.content, &refs, Some(matrix))
    }

    fn form(
        &self,
        w: &mut Writer<'_>,
        c: &Content,
        refs: &[Value],
        matrix: Option<[f64; 6]>,
    ) -> crate::object::Ref {
        let mut resources = Dict::new();
        for (kind, key) in [("XObject", 'X'), ("ExtGState", 'G'), ("Pattern", 'P')] {
            let of_kind = |i: &&usize| self.parts.get(**i).is_some_and(|p| p.letter() == key);
            let used = c.uses.iter().filter(of_kind);
            let d: Dict = used
                .filter_map(|i| Some((format!("{key}{i}").into_bytes(), refs.get(*i)?.clone())))
                .collect();
            if !d.is_empty() {
                set(&mut resources, kind, d);
            }
        }
        let group = [
            ("S", name("Transparency")),
            ("I", Value::Bool(true)),
            ("CS", name("DeviceRGB")),
        ];
        let mut d = dict([
            ("Type", name("XObject")),
            ("Subtype", name("Form")),
            ("BBox", numbers([0.0, 0.0, self.width, self.height])),
            ("Group", dict(group).into()),
            ("Resources", resources.into()),
        ]);
        if let Some(matrix) = matrix {
            set(
                &mut d,
                "Matrix",
                Value::Array(matrix.map(Value::Exact).into()),
            );
        }
        w.add_stream(d, c.ops.as_slice().into())
    }
}

impl Part {
    /// The first letter of its name.
    fn letter(&self) -> char {
        match self {
            Part::Picture(_) | Part::Form(_) => 'X',
            Part::State(..) => 'G',
            Part::Pattern(_) => 'P',
        }
    }
}

fn empty() -> Error {
    Error::damaged("the SVG is empty")
}

fn numbers<const N: usize>(list: [f32; N]) -> Value {
    Value::Array(list.iter().map(|v| Value::Exact((*v).into())).collect())
}

impl Content {
    fn put(&mut self, text: fmt::Arguments<'_>) {
        put(&mut self.ops, text);
    }

    fn cm(&mut self, t: Transform) {
        if !t.is_identity() {
            let [a, b, c, d, e, f] = [t.sx, t.ky, t.kx, t.sy, t.tx, t.ty];
            self.put(format_args!("{a} {b} {c} {d} {e} {f} cm\n"));
        }
    }

    fn path(&mut self, path: &Path) {
        let mut last = Default::default();
        for segment in path.segments() {
            match segment {
                PathSegment::MoveTo(p) => self.put(format_args!("{} {} m\n", p.x, p.y)),
                PathSegment::LineTo(p) => self.put(format_args!("{} {} l\n", p.x, p.y)),
                PathSegment::QuadTo(c, p) => {
                    // PDF has only cubic curves
                    let third = |from: f32, c: f32| from + (c - from) * 2.0 / 3.0;
                    let resvg::tiny_skia::Point { x, y } = last;
                    self.put(format_args!(
                        "{} {} {} {} {} {} c\n",
                        third(x, c.x),
                        third(y, c.y),
                        third(p.x, c.x),
                        third(p.y, c.y),
                        p.x,
                        p.y
                    ));
                }
                PathSegment::CubicTo(a, b, p) => self.put(format_args!(
                    "{} {} {} {} {} {} c\n",
                    a.x, a.y, b.x, b.y, p.x, p.y
                )),
                PathSegment::Close => self.put(format_args!("h\n")),
            }
            if let PathSegment::MoveTo(p)
            | PathSegment::LineTo(p)
            | PathSegment::QuadTo(_, p)
            | PathSegment::CubicTo(_, _, p) = segment
            {
                last = p;
            }
        }
    }
}

struct Maker {
    /// The whole drawing.
    area: Rect,
    /// The pixels of a picture for each of the drawing.
    detail: f32,
    parts: Vec<Part>,
    /// The places in `parts` of what is used many times.
    known: HashMap<Vec<u8>, usize>,
    /// Of all operators.
    size: usize,
    pixels: u64,
    work: f64,
}

impl Maker {
    /// Names a part, for the operators of `c`.
    fn add(&mut self, c: &mut Content, part: Part) -> String {
        self.parts.push(part);
        self.name(c, self.parts.len() - 1)
    }

    fn name(&self, c: &mut Content, i: usize) -> String {
        c.uses.insert(i);
        let letter = self.parts.get(i).map_or('X', Part::letter);
        format!("{letter}{i}")
    }

    /// `add` for a dictionary, which is stored once.
    fn add_dict(&mut self, c: &mut Content, d: Dict, part: impl FnOnce(Dict) -> Part) -> String {
        let mut key = Vec::new();
        append_value(&mut key, &d.clone().into(), &mut |s| s.to_vec());
        if let Some(i) = self.known.get(&key) {
            return self.name(c, *i);
        }
        self.known.insert(key, self.parts.len());
        self.add(c, part(d))
    }

    fn state(&mut self, c: &mut Content, opacity: f32, mode: usvg::BlendMode) {
        let mode = format!("{mode:?}");
        let mode = BLENDS.into_iter().find(|b| *b == mode).unwrap_or("Normal");
        if opacity < 1.0 || mode != "Normal" {
            let alpha = Value::Exact(opacity.into());
            let d = dict([
                ("Type", name("ExtGState")),
                ("ca", alpha.clone()),
                ("CA", alpha),
                ("BM", name(mode)),
            ]);
            let id = self.add_dict(c, d, |d| Part::State(d, None));
            c.put(format_args!("/{id} gs\n"));
        }
    }

    /// A few elements can repeat a large one many times.
    fn count(&mut self, c: &Content, before: usize) -> Result<(), Error> {
        self.size += c.ops.len() - before;
        if self.size > MAX_UNPACKED {
            return Err(Error::too_large("the SVG is too large"));
        }
        Ok(())
    }

    /// Draws the children of a group. `to` goes from the group to the drawing.
    fn group(&mut self, c: &mut Content, g: &usvg::Group, to: Transform) -> Result<(), Error> {
        for node in g.children() {
            self.node(c, node, to)?;
        }
        Ok(())
    }

    fn node(&mut self, c: &mut Content, node: &Node, to: Transform) -> Result<(), Error> {
        match node {
            Node::Group(g) => {
                if g.blend_mode() == usvg::BlendMode::PlusLighter {
                    return Err(Error::unsupported("PDF has no blend mode plus-lighter"));
                }
                if g.mask().is_some() || !g.filters().is_empty() {
                    // PDF cannot do it
                    let area = g.layer_bounding_box();
                    let area =
                        area.and_then(|b| b.to_rect().transform(to.pre_concat(g.transform())));
                    return self.picture_of(c, node, to, area, g.blend_mode());
                }
                self.layer(c, g, to.pre_concat(g.transform()))
            }
            Node::Path(p) if p.is_visible() => self.shape(c, node, p, to),
            Node::Path(_) => Ok(()),
            Node::Text(t) => self.layer(c, t.flattened(), to.pre_concat(t.flattened().transform())),
            Node::Image(i) if i.is_visible() => self.image(c, node, i, to),
            Node::Image(_) => Ok(()),
        }
    }

    /// Draws a group with its clipping and its opacity.
    fn layer(&mut self, c: &mut Content, g: &usvg::Group, to: Transform) -> Result<(), Error> {
        let simple =
            g.opacity().get() == 1.0 && g.blend_mode() == usvg::BlendMode::Normal && !g.isolate();
        let outline = g.clip_path().and_then(|clip| outline(clip, to));
        if simple && g.clip_path().is_none() {
            return self.group(c, g, to);
        }
        c.put(format_args!("q\n"));
        if let Some((path, rule)) = &outline {
            let before = c.ops.len();
            c.path(path);
            c.put(format_args!("W{} n\n", star(*rule)));
            self.count(c, before)?;
        }
        if simple && outline.is_some() {
            self.group(c, g, to)?;
        } else {
            if let Some(clip) = g.clip_path().filter(|_| outline.is_none()) {
                self.cut(c, clip, to)?;
            }
            let mut inner = Content::default();
            self.group(&mut inner, g, to)?;
            self.state(c, g.opacity().get(), g.blend_mode());
            let id = self.add(c, Part::Form(inner));
            c.put(format_args!("/{id} Do\n"));
        }
        c.put(format_args!("Q\n"));
        Ok(())
    }

    /// Cuts off what is outside of several shapes, which one path of PDF cannot do.
    fn cut(&mut self, c: &mut Content, clip: &usvg::ClipPath, to: Transform) -> Result<(), Error> {
        let mut key = format!("{:p} {to:?}", std::ptr::from_ref(clip)).into_bytes();
        key.insert(0, 0); // no dictionary starts with it
        let i = match self.known.get(&key) {
            Some(i) => *i,
            None => {
                let mut shape = Content::default();
                shape.put(format_args!("q\n"));
                if let Some(other) = clip.clip_path() {
                    self.cut(&mut shape, other, to)?;
                }
                // the other clipping must act on all shapes at once
                let mut all = Content::default();
                self.group(&mut all, clip.root(), to.pre_concat(clip.transform()))?;
                let id = self.add(&mut shape, Part::Form(all));
                shape.put(format_args!("/{id} Do Q\n"));
                self.parts.push(Part::Form(shape));
                let form = self.parts.len() - 1;
                let d = dict([("Type", name("ExtGState"))]);
                self.parts.push(Part::State(d, Some(form)));
                self.known.insert(key, form + 1);
                form + 1
            }
        };
        let id = self.name(c, i);
        c.put(format_args!("/{id} gs\n"));
        Ok(())
    }

    fn shape(
        &mut self,
        c: &mut Content,
        node: &Node,
        p: &usvg::Path,
        to: Transform,
    ) -> Result<(), Error> {
        let paints = [
            p.fill().map(usvg::Fill::paint),
            p.stroke().map(usvg::Stroke::paint),
        ];
        if !paints.into_iter().flatten().all(is_plain) {
            let area = p.stroke_bounding_box().and_then(|b| b.transform(to));
            return self.picture_of(c, node, to, area, usvg::BlendMode::Normal);
        }
        let before = c.ops.len();
        let mut steps = [true, false];
        if p.paint_order() == usvg::PaintOrder::StrokeAndFill {
            steps.reverse();
        }
        for fills in steps {
            if let Some(fill) = p.fill().filter(|_| fills) {
                c.put(format_args!("q\n"));
                self.state(c, fill.opacity().get(), usvg::BlendMode::Normal);
                self.paint(c, fill.paint(), to, ["rg", "cs", "scn"]);
                c.cm(to);
                c.path(p.data());
                c.put(format_args!("f{}\nQ\n", star(fill.rule())));
            }
            if let Some(stroke) = p.stroke().filter(|_| !fills) {
                c.put(format_args!("q\n"));
                self.state(c, stroke.opacity().get(), usvg::BlendMode::Normal);
                self.paint(c, stroke.paint(), to, ["RG", "CS", "SCN"]);
                let cap = match stroke.linecap() {
                    usvg::LineCap::Butt => 0,
                    usvg::LineCap::Round => 1,
                    usvg::LineCap::Square => 2,
                };
                let join = match stroke.linejoin() {
                    usvg::LineJoin::Miter | usvg::LineJoin::MiterClip => 0,
                    usvg::LineJoin::Round => 1,
                    usvg::LineJoin::Bevel => 2,
                };
                let miter = stroke.miterlimit().get();
                c.put(format_args!(
                    "{} w {cap} J {join} j {miter} M\n",
                    stroke.width()
                ));
                if let Some(lengths) = stroke.dasharray() {
                    let lengths: Vec<String> = lengths.iter().map(ToString::to_string).collect();
                    let phase = stroke.dashoffset();
                    c.put(format_args!("[{}] {phase} d\n", lengths.join(" ")));
                }
                c.cm(to);
                c.path(p.data());
                c.put(format_args!("S\nQ\n"));
            }
        }
        self.count(c, before)
    }

    /// Sets the colour or the gradient with the operators for a shape or for a line.
    fn paint(&mut self, c: &mut Content, paint: &Paint, to: Transform, [rgb, cs, scn]: [&str; 3]) {
        let (kind, coords, base): (i64, _, &usvg::BaseGradient) = match paint {
            Paint::Color(color) => {
                let [r, g, b] = parts(*color);
                return c.put(format_args!("{r} {g} {b} {rgb}\n"));
            }
            Paint::LinearGradient(g) => (2, numbers([g.x1(), g.y1(), g.x2(), g.y2()]), g),
            Paint::RadialGradient(g) => {
                let places = [g.fx(), g.fy(), g.fr().get(), g.cx(), g.cy(), g.r().get()];
                (3, numbers(places), g)
            }
            Paint::Pattern(_) => return, // not plain
        };
        let t = to.pre_concat(base.transform());
        let shading = dict([
            ("ShadingType", Value::Int(kind)),
            ("ColorSpace", name("DeviceRGB")),
            ("Coords", coords),
            (
                "Extend",
                Value::Array(vec![Value::Bool(true), Value::Bool(true)]),
            ),
            ("Function", colors_of(base.stops()).into()),
        ]);
        let d = dict([
            ("Type", name("Pattern")),
            ("PatternType", Value::Int(2)),
            ("Matrix", numbers([t.sx, t.ky, t.kx, t.sy, t.tx, t.ty])),
            ("Shading", shading.into()),
        ]);
        let id = self.add_dict(c, d, Part::Pattern);
        c.put(format_args!("/Pattern {cs} /{id} {scn}\n"));
    }

    fn image(
        &mut self,
        c: &mut Content,
        node: &Node,
        image: &usvg::Image,
        to: Transform,
    ) -> Result<(), Error> {
        let data = match image.kind() {
            usvg::ImageKind::SVG(tree) => {
                let size = tree.size().to_rect(0.0, 0.0).ok_or_else(empty)?;
                let frame = resvg::tiny_skia::PathBuilder::from_rect(size);
                c.put(format_args!("q\n"));
                if let Some(frame) = frame.transform(to) {
                    c.path(&frame);
                    c.put(format_args!("W n\n"));
                }
                self.group(c, tree.root(), to)?;
                c.put(format_args!("Q\n"));
                return Ok(());
            }
            usvg::ImageKind::WEBP(_) => {
                let area = image.bounding_box().transform(to);
                return self.picture_of(c, node, to, area, usvg::BlendMode::Normal);
            }
            usvg::ImageKind::JPEG(data)
            | usvg::ImageKind::PNG(data)
            | usvg::ImageKind::GIF(data) => data,
        };
        let key = Sha256::digest(data.as_slice()).to_vec();
        let id = match self.known.get(&key) {
            Some(i) => self.name(c, *i),
            None => {
                self.known.insert(key, self.parts.len());
                self.add(c, Part::Picture(read_picture(data.to_vec())?))
            }
        };
        let area = image.bounding_box();
        Self::place(c, &id, to, area);
        Ok(())
    }

    /// Draws a picture in a rectangle.
    fn place(c: &mut Content, id: &str, to: Transform, area: Rect) {
        let (w, h) = (area.width(), area.height());
        c.put(format_args!("q\n"));
        // a picture of PDF stands on its bottom side
        c.cm(to.pre_concat(Transform::from_row(
            w,
            0.0,
            0.0,
            -h,
            area.x(),
            area.bottom(),
        )));
        c.put(format_args!("/{id} Do\nQ\n"));
    }

    /// Counts the work of resvg for a node before it starts. `canvas` is the number of pixels that it draws on.
    fn weigh(&mut self, node: &Node, to: Transform, canvas: f64) -> Result<(), Error> {
        match node {
            Node::Group(g) => self.weigh_group(g, to, canvas),
            Node::Text(t) => self.weigh_group(t.flattened(), to, canvas),
            Node::Image(i) => {
                if let usvg::ImageKind::SVG(tree) = i.kind() {
                    self.charge(canvas, 1.0)?;
                    return self.weigh_group(tree.root(), to, canvas);
                }
                self.charge(canvas, 1.0)
            }
            Node::Path(p) => {
                let area = p.stroke_bounding_box();
                let canvas = match area.and_then(|b| b.transform(to)) {
                    Some(b) => (f64::from(b.width()) * f64::from(b.height())).min(canvas),
                    None => return Ok(()),
                };
                self.charge(canvas, 1.0)?;
                // each segment crosses some rows
                self.charge(p.data().len() as f64, 20.0 + canvas.sqrt())?;
                let paints = [
                    p.fill().map(usvg::Fill::paint),
                    p.stroke().map(usvg::Stroke::paint),
                ];
                for paint in paints.into_iter().flatten() {
                    if let Paint::Pattern(pattern) = paint {
                        self.charge(canvas, 8.0)?; // each pixel mixes some of the tile
                        let to = to.pre_concat(pattern.transform());
                        let tile = area_of(pattern.rect().to_rect(), to);
                        self.charge(tile, 1.0)?;
                        self.weigh_group(pattern.root(), to, tile)?;
                    }
                }
                Ok(())
            }
        }
    }

    fn weigh_group(&mut self, g: &usvg::Group, to: Transform, canvas: f64) -> Result<(), Error> {
        let to = to.pre_concat(g.transform());
        let mut canvas = canvas;
        if let Some(region) = g.filters_bounding_box() {
            // resvg cuts the region to this size
            canvas = area_of(region.to_rect(), to).min(25.0 * canvas);
        }
        if g.should_isolate() {
            self.charge(canvas, 1.0)?;
        }
        for filter in g.filters() {
            for step in filter.nodes() {
                let times = match &step.primitive {
                    Primitive::Turbulence(_) => 100.0,
                    Primitive::ConvolveMatrix(m) => 4.0 + m.kernel.len() as f64 / 4.0,
                    _ => 4.0,
                };
                self.charge(canvas, times)?;
                if let Primitive::Image(g) = &step.primitive {
                    self.weigh_group(g, to, canvas)?;
                }
            }
        }
        let mut clip = g.clip_path();
        while let Some(c) = clip {
            self.charge(canvas, 1.0)?;
            self.weigh_group(c.root(), to.pre_concat(c.transform()), canvas)?;
            clip = c.clip_path();
        }
        let mut mask = g.mask();
        while let Some(m) = mask {
            self.charge(canvas, 2.0)?;
            self.weigh_group(m.root(), to, canvas)?;
            mask = m.mask();
        }
        g.children()
            .iter()
            .try_for_each(|node| self.weigh(node, to, canvas))
    }

    fn charge(&mut self, pixels: f64, times: f64) -> Result<(), Error> {
        self.work += pixels * times;
        if !(pixels <= MAX_LAYER && self.work <= MAX_WORK) {
            return Err(Error::too_large(
                "the filters, masks and patterns of the SVG are too large",
            ));
        }
        Ok(())
    }

    /// Draws what PDF has no operators for as a picture. `area` is its place in the drawing.
    fn picture_of(
        &mut self,
        c: &mut Content,
        node: &Node,
        to: Transform,
        area: Option<Rect>,
        mode: usvg::BlendMode,
    ) -> Result<(), Error> {
        let Some(area) = area.and_then(|a| a.intersect(&self.area)) else {
            return Ok(()); // nothing to see
        };
        // whole pixels, with one more for soft edges
        let s = self.detail;
        let (left, top) = (
            (area.left() * s).floor() - 1.0,
            (area.top() * s).floor() - 1.0,
        );
        let width = ((area.right() * s).ceil() + 1.0 - left) as u32;
        let height = ((area.bottom() * s).ceil() + 1.0 - top) as u32;
        self.pixels += u64::from(width) * u64::from(height);
        let canvas = f64::from(width) * f64::from(height);
        self.work += canvas;
        self.weigh(node, Transform::from_scale(s, s).pre_concat(to), canvas)?;
        if self.pixels > MAX_PIXELS {
            return Err(Error::too_large("the SVG has too many filters and masks"));
        }
        let wrong = || Error::unsupported("a part of the SVG cannot be drawn");
        let mut pixmap = Pixmap::new(width, height).ok_or_else(wrong)?;
        // render_node moves the node to the corner of the picture: back with it
        let corner = node.abs_layer_bounding_box().ok_or_else(wrong)?;
        let t = Transform::from_row(s, 0.0, 0.0, s, -left, -top)
            .pre_concat(to)
            .pre_translate(corner.x(), corner.y());
        resvg::render_node(node, t, &mut pixmap.as_mut()).ok_or_else(wrong)?;
        let picture = rgba_picture(
            (width as usize, height as usize),
            &pixmap.take_demultiplied(),
        )?;
        let place = Rect::from_xywh(left / s, top / s, width as f32 / s, height as f32 / s);
        let id = self.add(c, Part::Picture(picture));
        c.put(format_args!("q\n"));
        self.state(c, 1.0, mode);
        Self::place(c, &id, Transform::identity(), place.ok_or_else(wrong)?);
        c.put(format_args!("Q\n"));
        Ok(())
    }
}

/// The path of a clipping that has only one, in the drawing.
fn outline(clip: &usvg::ClipPath, to: Transform) -> Option<(Path, usvg::FillRule)> {
    if clip.clip_path().is_some() {
        return None;
    }
    let mut to = to.pre_concat(clip.transform());
    let mut group = clip.root();
    loop {
        match group.children() {
            [Node::Path(p)] if p.is_visible() => {
                return Some((p.data().clone().transform(to)?, p.fill()?.rule()));
            }
            [Node::Group(g)] if !g.should_isolate() => {
                to = to.pre_concat(g.transform());
                group = g;
            }
            _ => return None,
        }
    }
}

fn star(rule: usvg::FillRule) -> &'static str {
    match rule {
        usvg::FillRule::NonZero => "",
        usvg::FillRule::EvenOdd => "*",
    }
}

fn parts(c: usvg::Color) -> [f32; 3] {
    [c.red, c.green, c.blue].map(|v| f32::from(v) / 255.0)
}

/// Reports a colour or a gradient that PDF has too.
fn is_plain(paint: &Paint) -> bool {
    let base: &usvg::BaseGradient = match paint {
        Paint::Color(_) => return true,
        Paint::Pattern(_) => return false,
        Paint::LinearGradient(g) => g,
        Paint::RadialGradient(g) => {
            let off = (g.fx() - g.cx()).hypot(g.fy() - g.cy());
            if off + g.fr().get() >= g.r().get() {
                return false; // a cone in PDF
            }
            g
        }
    };
    base.spread_method() == usvg::SpreadMethod::Pad
        && base.color_interpolation() == usvg::ColorInterpolation::SRGB
        && base.stops().iter().all(|s| s.opacity().get() == 1.0)
}

/// The function of a gradient.
fn colors_of(stops: &[usvg::Stop]) -> Dict {
    let mut list: Vec<(f32, Value)> = stops
        .iter()
        .map(|s| (s.offset().get(), numbers(parts(s.color()))))
        .collect();
    if let (Some((_, first)), Some((_, last))) = (list.first().cloned(), list.last().cloned()) {
        list.insert(0, (0.0, first));
        list.push((1.0, last));
    }
    let (mut functions, mut bounds) = (Vec::new(), Vec::new());
    for pair in list.windows(2) {
        if let [(from, a), (to, b)] = pair
            && from < to
        {
            functions.push(Value::Dict(blend(a.clone(), b.clone())));
            bounds.push(Value::Exact((*to).into()));
        }
    }
    bounds.pop(); // the end
    let encode = functions.iter().flat_map(|_| [0i64, 1]);
    dict([
        ("FunctionType", Value::Int(3)),
        ("Domain", array([0i64, 1])),
        ("Encode", array(encode)),
        ("Bounds", bounds.into()),
        ("Functions", functions.into()),
    ])
}

/// The pixels of a rectangle after a transformation, as resvg makes the layer of it.
fn area_of(r: Rect, to: Transform) -> f64 {
    let (x, y) = to.get_scale();
    f64::from(r.width()) * f64::from(x) * f64::from(r.height()) * f64::from(y)
}
