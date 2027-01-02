use std::hash::{Hash, Hasher};

use crate::document::{Document, Resource};
use crate::object::{Dict, Num as N, Ref, Value, array, dict, name, text_string};
use crate::output::Writer;

/// An RGB colour with values from 0 to 255.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Color {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Color {
    /// A colour of its parts of red, green and blue.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b }
    }

    /// The parts from 0 to 1.
    pub(crate) fn parts(self) -> [f64; 3] {
        [self.r, self.g, self.b].map(|v| f64::from(v) / 255.0)
    }
}

/// What a colour is for.
pub(crate) enum Kind {
    Draw,
    Fill,
    Text,
}

/// A colour, or a tint in percent of a spot colour.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Ink {
    Rgb(Color),
    Spot { spot: usize, tint: u8 },
}

impl Default for Ink {
    fn default() -> Self {
        Ink::Rgb(Color::default())
    }
}

impl Ink {
    pub fn rgb(self) -> Color {
        if let Ink::Rgb(c) = self {
            c
        } else {
            Color::default()
        }
    }
}

/// A number that can be the key of a map. It is never NaN.
#[derive(Clone, Copy, PartialEq)]
struct Key(f64);

impl Eq for Key {}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self.0 + 0.0).to_bits().hash(state); // -0 is equal to 0
    }
}

/// The blend modes of PDF.
pub(crate) const BLENDS: [&str; 16] = [
    "Normal",
    "Multiply",
    "Screen",
    "Overlay",
    "Darken",
    "Lighten",
    "ColorDodge",
    "ColorBurn",
    "HardLight",
    "SoftLight",
    "Difference",
    "Exclusion",
    "Hue",
    "Saturation",
    "Color",
    "Luminosity",
];

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Alpha {
    value: Key,
    blend: &'static str,
}

impl Default for Alpha {
    fn default() -> Self {
        Alpha::new(1.0, "Normal")
    }
}

impl Alpha {
    pub fn new(value: f64, blend: &'static str) -> Self {
        Alpha {
            value: Key(value),
            blend,
        }
    }

    pub fn get(self) -> (f64, &'static str) {
        (self.value.0, self.blend)
    }

    pub fn write(self, w: &mut Writer<'_>) -> Ref {
        let value = Value::from(self.value.0);
        w.add(dict([
            ("Type", name("ExtGState")),
            ("ca", value.clone()),
            ("CA", value),
            ("BM", name(self.blend)),
        ]))
    }
}

/// An ink of its own for the print, with a mix of the four usual inks for a screen.
pub(crate) struct SpotColor {
    name: String,
    /// In percent.
    cmyk: [u8; 4],
}

impl Document {
    /// Names an ink. The parts of cyan, magenta, yellow and black, from 0 to 100, are what a screen shows.
    pub fn add_spot_color(&mut self, name: &str, c: u8, m: u8, y: u8, k: u8) {
        if self.spots.iter().any(|s| s.name == name) {
            return self.set_error(format!("the spot colour {name:?} was added before"));
        }
        self.spots.push(SpotColor {
            name: name.into(),
            cmyk: [c, m, y, k].map(|v| v.min(100)),
        });
    }

    fn set_spot(&mut self, kind: Kind, name: &str, tint: u8) {
        match self.spots.iter().position(|s| s.name == name) {
            Some(spot) => self.set_ink(
                kind,
                Ink::Spot {
                    spot,
                    tint: tint.min(100),
                },
            ),
            None => self.set_error(format!("the spot colour {name:?} was not added")),
        }
    }

    /// Sets the colour of lines to an ink of [`add_spot_color`](Self::add_spot_color). The tint is from 0 (nothing) to
    /// 100.
    pub fn set_draw_spot_color(&mut self, name: &str, tint: u8) {
        self.set_spot(Kind::Draw, name, tint);
    }

    /// [`set_draw_spot_color`](Self::set_draw_spot_color) for filled shapes and cells.
    pub fn set_fill_spot_color(&mut self, name: &str, tint: u8) {
        self.set_spot(Kind::Fill, name, tint);
    }

    /// [`set_draw_spot_color`](Self::set_draw_spot_color) for texts.
    pub fn set_text_spot_color(&mut self, name: &str, tint: u8) {
        self.set_spot(Kind::Text, name, tint);
    }

    fn spot(&self, ink: Ink) -> (&str, u8, u8, u8, u8) {
        let Ink::Spot { spot, .. } = ink else {
            return ("", 0, 0, 0, 0);
        };
        self.spots.get(spot).map_or(("", 0, 0, 0, 0), |s| {
            let [c, m, y, k] = s.cmyk;
            (&s.name, c, m, y, k)
        })
    }

    /// The ink of lines: its name and its parts of cyan, magenta, yellow and black. The name is empty when their colour is
    /// an RGB one.
    pub fn get_draw_spot_color(&self) -> (&str, u8, u8, u8, u8) {
        self.spot(self.state.draw)
    }

    /// The ink of filled shapes, as in [`get_draw_spot_color`](Self::get_draw_spot_color).
    pub fn get_fill_spot_color(&self) -> (&str, u8, u8, u8, u8) {
        self.spot(self.state.fill)
    }

    /// The ink of texts, as in [`get_draw_spot_color`](Self::get_draw_spot_color).
    pub fn get_text_spot_color(&self) -> (&str, u8, u8, u8, u8) {
        self.spot(self.state.text)
    }

    /// Fills a rectangle with a blending of two colours.
    ///
    /// The blending goes from the point (x1, y1) to (x2, y2). In these points, (0, 0) is the bottom-left corner of the
    /// rectangle and (1, 1) the top-right one.
    pub fn linear_gradient(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        from: Color,
        to: Color,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    ) {
        let places = [x1, y1, x2, y2, 0.0];
        self.gradient(
            x,
            y,
            w,
            h,
            Gradient {
                from,
                to,
                places: places.map(Key),
                radial: false,
            },
        );
    }

    /// [`linear_gradient`](Self::linear_gradient) with a blending from the point (x1, y1) to the circle around (x2, y2)
    /// with the radius `r`. A radius of 1 is the size of the rectangle.
    pub fn radial_gradient(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        from: Color,
        to: Color,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        r: f64,
    ) {
        let places = [x1, y1, x2, y2, r];
        self.gradient(
            x,
            y,
            w,
            h,
            Gradient {
                from,
                to,
                places: places.map(Key),
                radial: true,
            },
        );
    }

    fn gradient(&mut self, x: f64, y: f64, w: f64, h: f64, g: Gradient) {
        if !self.on_page("a gradient") {
            return;
        }
        if let Some(v) = g.places.iter().find(|v| !v.0.is_finite()) {
            return self.set_error(format!("a gradient with {} is not possible", v.0));
        }
        let [.., r] = g.places;
        if r.0 < 0.0 {
            return self.set_error(format!(
                "a gradient with the radius {} is not possible",
                r.0
            ));
        }
        self.put(format_args!("q "));
        self.put_rect(x, y, w, h);
        let k = self.k;
        let (w, h, x, y) = (N(w * k), N(h * k), N(x * k), N((self.setup.h - y - h) * k));
        let id = self.resource(Resource::Gradient(g));
        self.put(format_args!("W n {w} 0 0 {h} {x} {y} cm /{id} sh Q\n"));
    }

    /// Makes a layer and returns its number for [`begin_layer`](Self::begin_layer). A reader of the document can show or
    /// hide it; `visible` is how it starts.
    pub fn add_layer(&mut self, name: &str, visible: bool) -> usize {
        self.layers.push(Layer {
            name: name.into(),
            visible,
        });
        self.layers.len() - 1
    }

    /// Puts what is drawn next on a layer of [`add_layer`](Self::add_layer). It ends the layer before it.
    pub fn begin_layer(&mut self, id: usize) {
        self.end_layer();
        if !self.on_page("a layer") {
            return;
        }
        if id >= self.layers.len() {
            return self.set_error(format!("the layer {id} does not exist"));
        }
        self.layer = Some(id);
        let id = self.resource(Resource::Layer(id));
        self.put(format_args!("/OC /{id} BDC\n"));
    }

    /// Ends the layer of [`begin_layer`](Self::begin_layer). The end of a page does it too.
    pub fn end_layer(&mut self) {
        if self.error.is_none() && self.layer.take().is_some() {
            self.put(format_args!("EMC\n"));
        }
    }

    /// Lets a viewer show the list of the layers when it opens the document.
    pub fn open_layer_pane(&mut self) {
        self.layer_pane = true;
    }
}

impl SpotColor {
    pub fn write(&self, w: &mut Writer<'_>) -> Ref {
        let full = array(self.cmyk.map(|v| f64::from(v) / 100.0));
        let tint = blend(array([0i64; 4]), full);
        w.add(vec![
            name("Separation"),
            name(&self.name),
            name("DeviceCMYK"),
            tint.into(),
        ])
    }
}

/// The function that goes from one colour to another.
pub(crate) fn blend(from: Value, to: Value) -> Dict {
    dict([
        ("FunctionType", Value::Int(2)),
        ("Domain", array([0i64, 1])),
        ("C0", from),
        ("C1", to),
        ("N", Value::Int(1)),
    ])
}

/// A blending of two colours.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Gradient {
    from: Color,
    to: Color,
    /// x1, y1, x2, y2 and the radius.
    places: [Key; 5],
    radial: bool,
}

impl Gradient {
    pub fn write(&self, w: &mut Writer<'_>) -> Ref {
        let [x1, y1, x2, y2, r] = self.places.map(|v| v.0);
        let (kind, coords) = if self.radial {
            (3, array([x1, y1, 0.0, x2, y2, r]))
        } else {
            (2, array([x1, y1, x2, y2]))
        };
        w.add(dict([
            ("ShadingType", Value::Int(kind)),
            ("ColorSpace", name("DeviceRGB")),
            ("Coords", coords),
            (
                "Extend",
                Value::Array(vec![Value::Bool(true), Value::Bool(true)]),
            ),
            (
                "Function",
                blend(array(self.from.parts()), array(self.to.parts())).into(),
            ),
        ]))
    }
}

/// A part of the drawing that a reader can hide.
pub(crate) struct Layer {
    name: String,
    visible: bool,
}

impl Layer {
    pub fn write(&self, w: &mut Writer<'_>) -> Ref {
        w.add(dict([
            ("Type", name("OCG")),
            ("Name", text_string(&self.name)),
        ]))
    }
}

/// What the catalog says about the layers.
pub(crate) fn write_layers(d: &Document, w: &mut Writer<'_>) -> Result<Dict, crate::Error> {
    let (mut all, mut on, mut off) = (Vec::new(), Vec::new(), Vec::new());
    for (i, l) in d.layers.iter().enumerate() {
        let r = Value::Ref(w.resource(&Resource::Layer(i))?);
        all.push(r.clone());
        if l.visible { &mut on } else { &mut off }.push(r);
    }
    let all = Value::Array(all);
    let shown = dict([
        ("Order", all.clone()),
        ("ON", on.into()),
        ("OFF", off.into()),
    ]);
    Ok(dict([("OCGs", all), ("D", shown.into())]))
}
