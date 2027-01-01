use std::f64::consts::PI;
use std::fmt;

use crate::document::{Document, Resource};
use crate::object::Num as N;
use crate::paint::{Alpha, BLENDS, Color, Ink, Kind};

/// How far the control points of a quarter of a circle are, for a radius of 1.
const BEND: f64 = 0.5522847498;

impl Document {
    /// Sets the colour of lines with the operator "RG", or that of shapes and texts with "rg".
    pub(crate) fn put_color(&mut self, c: Ink, op: &str) {
        match c {
            Ink::Spot { spot, tint } => {
                let (space, scale) = if op == "RG" {
                    ("CS", "SCN")
                } else {
                    ("cs", "scn")
                };
                let id = self.resource(Resource::Spot(spot));
                self.put(format_args!(
                    "/{id} {space} {} {scale} ",
                    N(f64::from(tint) / 100.0)
                ));
            }
            Ink::Rgb(c) => {
                let [r, g, b] = c.parts();
                self.put(format_args!("{} {} {} {op} ", N(r), N(g), N(b)));
            }
        }
    }

    /// Writes the colours, the lines and the transparency on a page.
    pub(crate) fn put_state(&mut self) {
        self.put_color(self.state.draw, "RG");
        self.put_color(self.state.fill, "rg");
        let s = &self.state;
        let (width, cap, join) = (s.line_width * self.k, s.line_cap, s.join);
        self.put(format_args!("{} w {cap} J {join} j ", N(width)));
        self.put_dash();
        if self.uses_alpha {
            self.put_alpha();
        }
    }

    fn put_alpha(&mut self) {
        if let Some(alpha) = self.state.alpha {
            let id = self.resource(Resource::Alpha(alpha));
            self.put(format_args!("/{id} gs\n"));
        }
    }

    fn put_dash(&mut self) {
        let lengths: String = self
            .state
            .dash
            .iter()
            .map(|v| format!("{} ", N(v * self.k)))
            .collect();
        self.put(format_args!(
            "[{lengths}] {} d\n",
            N(self.state.dash_phase * self.k)
        ));
    }

    /// Reports that a page is open, so that a change of the state must be written on it.
    fn drawing(&mut self) -> bool {
        self.error.is_none() && !self.closed && self.page().is_some()
    }

    /// Sets the colour of `kind`.
    pub(crate) fn set_ink(&mut self, kind: Kind, ink: Ink) {
        let op = match kind {
            Kind::Draw => {
                self.state.draw = ink;
                "RG"
            }
            Kind::Fill => {
                self.state.fill = ink;
                "rg"
            }
            Kind::Text => {
                self.state.text = ink; // each text writes it
                return;
            }
        };
        if self.drawing() {
            self.put_color(ink, op);
        }
    }

    /// Sets the colour of lines.
    pub fn set_draw_color(&mut self, color: Color) {
        self.set_ink(Kind::Draw, Ink::Rgb(color));
    }

    /// Sets the colour of filled shapes and cells.
    pub fn set_fill_color(&mut self, color: Color) {
        self.set_ink(Kind::Fill, Ink::Rgb(color));
    }

    /// Sets the colour of texts.
    pub fn set_text_color(&mut self, color: Color) {
        self.set_ink(Kind::Text, Ink::Rgb(color));
    }

    /// The colour of lines. It is black while they have a spot colour.
    pub fn get_draw_color(&self) -> Color {
        self.state.draw.rgb()
    }

    /// The colour of filled shapes. It is black while they have a spot colour.
    pub fn get_fill_color(&self) -> Color {
        self.state.fill.rgb()
    }

    /// The colour of texts. It is black while they have a spot colour.
    pub fn get_text_color(&self) -> Color {
        self.state.text.rgb()
    }

    /// Sets the width of lines.
    pub fn set_line_width(&mut self, width: f64) {
        self.state.line_width = width;
        if self.drawing() {
            self.put(format_args!("{} w ", N(width * self.k)));
        }
    }

    /// The width of lines.
    pub fn get_line_width(&self) -> f64 {
        self.state.line_width
    }

    /// Sets the end of lines: "butt", "round" or "square".
    pub fn set_line_cap_style(&mut self, style: &str) {
        self.state.line_cap = match style {
            "round" => 1,
            "square" => 2,
            _ => 0,
        };
        if self.drawing() {
            let cap = self.state.line_cap;
            self.put(format_args!("{cap} J "));
        }
    }

    /// Sets the corners of lines: "miter", "round" or "bevel".
    pub fn set_line_join_style(&mut self, style: &str) {
        self.state.join = match style {
            "round" => 1,
            "bevel" => 2,
            _ => 0,
        };
        if self.drawing() {
            let join = self.state.join;
            self.put(format_args!("{join} j "));
        }
    }

    /// Sets the lengths of the dashes and gaps of lines, and where in the pattern a line starts. Without lengths, lines
    /// are solid.
    pub fn set_dash_pattern(&mut self, lengths: &[f64], phase: f64) {
        if let Some(v) = lengths.iter().find(|v| v.is_nan() || **v < 0.0) {
            return self.set_error(format!("a dash of {v} is not possible"));
        }
        if !lengths.is_empty() && lengths.iter().all(|v| *v == 0.0) {
            return self.set_error("the dashes and gaps have no length");
        }
        (self.state.dash, self.state.dash_phase) = (lengths.to_vec(), phase);
        if self.drawing() {
            self.put_dash();
        }
    }

    /// Sets the transparency from 0 (nothing is seen) to 1, for all that is drawn from now on. The blend mode is "Normal"
    /// when empty, or a mode of PDF such as "Multiply" or "Screen".
    pub fn set_alpha(&mut self, alpha: f64, blend: &str) {
        let wanted = if blend.is_empty() { "Normal" } else { blend };
        let Some(mode) = BLENDS.into_iter().find(|b| *b == wanted) else {
            return self.set_error(format!("the blend mode {blend:?} is not known"));
        };
        if !(0.0..=1.0).contains(&alpha) {
            return self.set_error(format!("the alpha {alpha} is not between 0 and 1"));
        }
        (self.state.alpha, self.uses_alpha) = (Some(Alpha::new(alpha, mode)), true);
        if self.drawing() {
            self.put_alpha();
        }
    }

    /// The transparency and the blend mode of [`set_alpha`](Self::set_alpha).
    pub fn get_alpha(&self) -> (f64, &'static str) {
        self.state.alpha.unwrap_or_default().get()
    }

    /// The operator that draws a path with a style.
    fn paint(&mut self, style: &str) -> &'static str {
        match style {
            // the operators of PDF
            "S" => "S",
            "s" => "s",
            "B" => "B",
            "B*" => "B*",
            "b" => "b",
            "b*" => "b*",
            "n" => "n",
            _ => match style.to_uppercase().as_str() {
                "" | "D" => "S",
                "F" => "f",
                "F*" => "f*",
                "FD" | "DF" => "B",
                "FD*" | "DF*" => "B*",
                _ => {
                    self.set_error(format!("the style {style:?} is not known"));
                    "n"
                }
            },
        }
    }

    /// Draws a line.
    pub fn line(&mut self, x1: f64, y1: f64, x2: f64, y2: f64) {
        if self.on_page("a line") {
            self.move_to(x1, y1);
            self.line_to(x2, y2);
            self.draw_path("D");
        }
    }

    /// Draws a rectangle with its top-left corner at (x, y). The style is "D" or "" for the line, "F" to fill it and "FD"
    /// for both, as for all shapes. With "F*" and "FD*", the parts of a path that overlap are holes.
    pub fn rect(&mut self, x: f64, y: f64, w: f64, h: f64, style: &str) {
        if self.on_page("a rectangle") {
            self.put_rect(x, y, w, h);
            self.draw_path(style);
        }
    }

    pub(crate) fn put_rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let k = self.k;
        self.put(format_args!(
            "{} {} {} {} re ",
            N(x * k),
            N((self.setup.h - y) * k),
            N(w * k),
            N(-h * k)
        ));
    }

    /// [`rect`](Self::rect) with round corners of the radius `r`. `corners` has the corners that are round: "1" is the
    /// top left, "2" the top right, "3" the bottom right and "4" the bottom left one, so "1234" is all.
    pub fn rounded_rect(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        r: f64,
        corners: &str,
        style: &str,
    ) {
        let at = |corner| if corners.contains(corner) { r } else { 0.0 };
        self.rounded_rect_ext(x, y, w, h, at('1'), at('2'), at('3'), at('4'), style);
    }

    /// [`rounded_rect`](Self::rounded_rect) with a radius for each corner: top left, top right, bottom right and bottom
    /// left.
    pub fn rounded_rect_ext(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        r_tl: f64,
        r_tr: f64,
        r_br: f64,
        r_bl: f64,
        style: &str,
    ) {
        if self.on_page("a rectangle") {
            self.put_rounded(x, y, w, h, [r_tl, r_tr, r_br, r_bl]);
            self.draw_path(style);
        }
    }

    fn put_rounded(&mut self, x: f64, y: f64, w: f64, h: f64, radii: [f64; 4]) {
        const C: f64 = 1.0 - BEND;
        let [tl, tr, br, bl] = radii.map(|r| r.min(w / 2.0).min(h / 2.0).max(0.0));
        self.move_to(x + tl, y);
        self.line_to(x + w - tr, y);
        if tr > 0.0 {
            self.curve_bezier_cubic_to(x + w - C * tr, y, x + w, y + C * tr, x + w, y + tr);
        }
        self.line_to(x + w, y + h - br);
        if br > 0.0 {
            self.curve_bezier_cubic_to(
                x + w,
                y + h - C * br,
                x + w - C * br,
                y + h,
                x + w - br,
                y + h,
            );
        }
        self.line_to(x + bl, y + h);
        if bl > 0.0 {
            self.curve_bezier_cubic_to(x + C * bl, y + h, x, y + h - C * bl, x, y + h - bl);
        }
        self.line_to(x, y + tl);
        if tl > 0.0 {
            self.curve_bezier_cubic_to(x, y + C * tl, x + C * tl, y, x + tl, y);
        }
        self.close_path();
    }

    /// Draws a circle around (x, y).
    pub fn circle(&mut self, x: f64, y: f64, r: f64, style: &str) {
        self.ellipse(x, y, r, r, 0.0, style);
    }

    /// Draws an ellipse around (x, y), turned by an angle in degrees against the clock.
    pub fn ellipse(&mut self, x: f64, y: f64, rx: f64, ry: f64, angle: f64, style: &str) {
        if self.on_page("an ellipse") {
            self.put_ellipse(x, y, rx, ry, angle);
            self.draw_path(style);
        }
    }

    fn put_ellipse(&mut self, x: f64, y: f64, rx: f64, ry: f64, angle: f64) {
        let (sin, cos) = (angle * PI / 180.0).sin_cos();
        let at = |u: f64, v: f64| {
            (
                x + u * rx * cos + v * ry * sin,
                y - u * rx * sin + v * ry * cos,
            )
        };
        let (x0, y0) = at(1.0, 0.0);
        self.move_to(x0, y0);
        for [a, b, c, d, e, f] in [
            [1.0, BEND, BEND, 1.0, 0.0, 1.0],
            [-BEND, 1.0, -1.0, BEND, -1.0, 0.0],
            [-1.0, -BEND, -BEND, -1.0, 0.0, -1.0],
            [BEND, -1.0, 1.0, -BEND, 1.0, 0.0],
        ] {
            let ((x1, y1), (x2, y2), (x3, y3)) = (at(a, b), at(c, d), at(e, f));
            self.curve_bezier_cubic_to(x1, y1, x2, y2, x3, y3);
        }
        self.close_path();
    }

    /// Draws a part of an ellipse around (x, y), from the angle `start` to `end`. `rotate` turns the ellipse. The angles
    /// are in degrees against the clock, from the right side.
    pub fn arc(
        &mut self,
        x: f64,
        y: f64,
        rx: f64,
        ry: f64,
        rotate: f64,
        start: f64,
        end: f64,
        style: &str,
    ) {
        if self.on_page("an arc") {
            self.put_arc(x, y, rx, ry, rotate, start, end, Self::move_to);
            self.draw_path(style);
        }
    }

    /// Adds an [`arc`](Self::arc) to the path, with a line to its start.
    pub fn arc_to(&mut self, x: f64, y: f64, rx: f64, ry: f64, rotate: f64, start: f64, end: f64) {
        self.put_arc(x, y, rx, ry, rotate, start, end, Self::line_to);
    }

    fn put_arc(
        &mut self,
        x: f64,
        y: f64,
        rx: f64,
        ry: f64,
        rotate: f64,
        start: f64,
        end: f64,
        begin: fn(&mut Self, f64, f64),
    ) {
        let (sin, cos) = (rotate * PI / 180.0).sin_cos();
        let at = |u: f64, v: f64| {
            (
                x + u * rx * cos - v * ry * sin,
                y - u * rx * sin - v * ry * cos,
            )
        };
        if (end - start).is_nan() || (end - start).abs() > 36000.0 {
            return self.set_error(format!(
                "an arc from {start} to {end} degrees is not possible"
            ));
        }
        let n = ((end - start).abs() / 60.0).ceil().max(2.0);
        let step = (end - start) * PI / 180.0 / n;
        let reach = 4.0 / 3.0 * (step / 4.0).tan(); // how far the control points are
        let (mut s0, mut c0) = (start * PI / 180.0).sin_cos();
        let (x0, y0) = at(c0, s0);
        begin(self, x0, y0);
        for i in 1..=n as u32 {
            let (s1, c1) = (start * PI / 180.0 + f64::from(i) * step).sin_cos();
            let (x1, y1) = at(c0 - reach * s0, s0 + reach * c0);
            let (x2, y2) = at(c1 + reach * s1, s1 - reach * c1);
            let (x3, y3) = at(c1, s1);
            self.curve_bezier_cubic_to(x1, y1, x2, y2, x3, y3);
            (s0, c0) = (s1, c1);
        }
    }

    /// Draws a curve from (x0, y0) to (x1, y1) with one control point.
    pub fn curve(&mut self, x0: f64, y0: f64, cx: f64, cy: f64, x1: f64, y1: f64, style: &str) {
        if self.on_page("a curve") {
            self.move_to(x0, y0);
            self.curve_to(cx, cy, x1, y1);
            self.draw_path(style);
        }
    }

    /// Adds a [`curve`](Self::curve) to the path.
    pub fn curve_to(&mut self, cx: f64, cy: f64, x: f64, y: f64) {
        let (k, h) = (self.k, self.setup.h);
        self.path(format_args!(
            "{} {} {} {} v ",
            N(cx * k),
            N((h - cy) * k),
            N(x * k),
            N((h - y) * k)
        ));
    }

    /// Draws a curve from (x0, y0) to (x1, y1) with two control points.
    pub fn curve_bezier_cubic(
        &mut self,
        x0: f64,
        y0: f64,
        cx0: f64,
        cy0: f64,
        cx1: f64,
        cy1: f64,
        x1: f64,
        y1: f64,
        style: &str,
    ) {
        if self.on_page("a curve") {
            self.move_to(x0, y0);
            self.curve_bezier_cubic_to(cx0, cy0, cx1, cy1, x1, y1);
            self.draw_path(style);
        }
    }

    /// Draws a shape of curves: a start, and for each curve two control points and an end.
    pub fn beziergon(&mut self, points: &[(f64, f64)], style: &str) {
        let [start, curves @ ..] = points else { return };
        if curves.len() < 3 || !self.on_page("a shape") {
            return;
        }
        self.move_to(start.0, start.1);
        for &[(cx1, cy1), (cx2, cy2), (x, y)] in curves.as_chunks().0 {
            self.curve_bezier_cubic_to(cx1, cy1, cx2, cy2, x, y);
        }
        self.draw_path(style);
    }

    /// Draws the closed shape between the points.
    pub fn polygon(&mut self, points: &[(f64, f64)], style: &str) {
        if points.len() > 2 && self.on_page("a polygon") {
            self.put_polygon(points);
            self.draw_path(style);
        }
    }

    fn put_polygon(&mut self, points: &[(f64, f64)]) {
        for (i, (x, y)) in points.iter().enumerate() {
            if i == 0 {
                self.move_to(*x, *y);
            } else {
                self.line_to(*x, *y);
            }
        }
        self.close_path();
    }

    /// Starts a path. [`draw_path`](Self::draw_path) draws it.
    pub fn move_to(&mut self, x: f64, y: f64) {
        self.path(format_args!(
            "{} {} m ",
            N(x * self.k),
            N((self.setup.h - y) * self.k)
        ));
    }

    /// Adds a line to the path.
    pub fn line_to(&mut self, x: f64, y: f64) {
        self.path(format_args!(
            "{} {} l ",
            N(x * self.k),
            N((self.setup.h - y) * self.k)
        ));
    }

    /// Adds a curve to the path, with two control points and an end.
    pub fn curve_bezier_cubic_to(
        &mut self,
        cx1: f64,
        cy1: f64,
        cx2: f64,
        cy2: f64,
        x: f64,
        y: f64,
    ) {
        let (k, h) = (self.k, self.setup.h);
        let [a, b, c] = [(cx1, cy1), (cx2, cy2), (x, y)].map(|(x, y)| (N(x * k), N((h - y) * k)));
        self.path(format_args!(
            "{} {} {} {} {} {} c ",
            a.0, a.1, b.0, b.1, c.0, c.1
        ));
    }

    /// Adds a line to the start of the path.
    pub fn close_path(&mut self) {
        self.path(format_args!("h "));
    }

    /// Draws the path with a style of [`rect`](Self::rect).
    pub fn draw_path(&mut self, style: &str) {
        let operator = self.paint(style);
        self.path(format_args!("{operator}\n"));
    }

    fn path(&mut self, text: fmt::Arguments<'_>) {
        if self.on_page("a path") {
            self.put(text);
        }
    }

    /// Saves the graphics state. `end` takes it back.
    fn begin(&mut self) {
        self.nested += 1;
        self.put(format_args!("q "));
    }

    fn end(&mut self, what: &str) {
        if !self.on_page(what) {
            return;
        }
        if self.nested == 0 {
            return self.set_error(format!("the end of {what} has no start"));
        }
        self.nested -= 1;
        self.put(format_args!("Q\n"));
        self.put_state(); // the colours that were set in between stay
    }

    /// Lets only a rectangle show what is drawn until [`clip_end`](Self::clip_end). With `outline`, its line is drawn.
    pub fn clip_rect(&mut self, x: f64, y: f64, w: f64, h: f64, outline: bool) {
        self.clip(outline, |d| d.put_rect(x, y, w, h));
    }

    /// [`clip_rect`](Self::clip_rect) with an ellipse around (x, y).
    pub fn clip_ellipse(&mut self, x: f64, y: f64, rx: f64, ry: f64, outline: bool) {
        self.clip(outline, |d| d.put_ellipse(x, y, rx, ry, 0.0));
    }

    /// [`clip_rect`](Self::clip_rect) with a circle around (x, y).
    pub fn clip_circle(&mut self, x: f64, y: f64, r: f64, outline: bool) {
        self.clip_ellipse(x, y, r, r, outline);
    }

    /// [`clip_rect`](Self::clip_rect) with round corners of the radius `r`.
    pub fn clip_rounded_rect(&mut self, x: f64, y: f64, w: f64, h: f64, r: f64, outline: bool) {
        self.clip_rounded_rect_ext(x, y, w, h, r, r, r, r, outline);
    }

    /// [`clip_rounded_rect`](Self::clip_rounded_rect) with a radius for each corner, as in
    /// [`rounded_rect_ext`](Self::rounded_rect_ext).
    pub fn clip_rounded_rect_ext(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        r_tl: f64,
        r_tr: f64,
        r_br: f64,
        r_bl: f64,
        outline: bool,
    ) {
        self.clip(outline, |d| {
            d.put_rounded(x, y, w, h, [r_tl, r_tr, r_br, r_bl])
        });
    }

    /// [`clip_rect`](Self::clip_rect) with the letters of a text, which has its baseline at (x, y).
    pub fn clip_text(&mut self, x: f64, y: f64, txt: &str, outline: bool) {
        if !self.on_page("a clipping") || !self.has_font() {
            return;
        }
        self.begin();
        let mode = std::mem::replace(&mut self.state.text_mode, if outline { 5 } else { 7 });
        self.show(x, y, txt, 0.0);
        self.state.text_mode = mode;
    }

    /// [`clip_rect`](Self::clip_rect) with the shape between the points.
    pub fn clip_polygon(&mut self, points: &[(f64, f64)], outline: bool) {
        if points.len() < 3 {
            return self.set_error("a polygon needs three points");
        }
        self.clip(outline, |d| d.put_polygon(points));
    }

    fn clip(&mut self, outline: bool, shape: impl FnOnce(&mut Self)) {
        if !self.on_page("a clipping") {
            return;
        }
        self.begin();
        shape(self);
        self.put(format_args!("W {}\n", if outline { "S" } else { "n" }));
    }

    /// Ends the last clipping.
    pub fn clip_end(&mut self) {
        self.end("a clipping");
    }

    /// Starts a part in which the drawing can be turned, moved and scaled. [`transform_end`](Self::transform_end) ends it.
    pub fn transform_begin(&mut self) {
        if self.on_page("a transformation") {
            self.begin();
        }
    }

    /// Ends the last [`transform_begin`](Self::transform_begin).
    pub fn transform_end(&mut self) {
        self.end("a transformation");
    }

    /// `x` and `y` are the point that stays in its place.
    fn transform_at(&mut self, [a, b, c, d]: [f64; 4], x: f64, y: f64, dx: f64, dy: f64) {
        let k = self.k;
        let (x, y) = (x * k, (self.setup.h - y) * k);
        self.transform([
            a,
            b,
            c,
            d,
            x - a * x - c * y + dx * k,
            y - b * x - d * y - dy * k,
        ]);
    }

    /// Changes what is drawn next. The six numbers are a transformation as PDF has it: in points, from the bottom-left
    /// corner of the page.
    pub fn transform(&mut self, matrix: [f64; 6]) {
        if !self.on_page("a transformation") {
            return;
        }
        if self.nested == 0 {
            return self.set_error("call transform_begin before a transformation");
        }
        let [a, b, c, d, e, f] = matrix.map(N);
        self.put(format_args!("{a} {b} {c} {d} {e} {f} cm\n"));
    }

    /// Turns what is drawn next around (x, y), by an angle in degrees against the clock.
    pub fn transform_rotate(&mut self, angle: f64, x: f64, y: f64) {
        let (sin, cos) = (angle * PI / 180.0).sin_cos();
        self.transform_at([cos, sin, -sin, cos], x, y, 0.0, 0.0);
    }

    /// Scales what is drawn next, in percent, away from (x, y).
    pub fn transform_scale(&mut self, width: f64, height: f64, x: f64, y: f64) {
        self.transform_at([width / 100.0, 0.0, 0.0, height / 100.0], x, y, 0.0, 0.0);
    }

    /// Moves what is drawn next.
    pub fn transform_translate(&mut self, dx: f64, dy: f64) {
        self.transform_at([1.0, 0.0, 0.0, 1.0], 0.0, 0.0, dx, dy);
    }

    /// [`transform_scale`](Self::transform_scale) for the width only.
    pub fn transform_scale_x(&mut self, width: f64, x: f64, y: f64) {
        self.transform_scale(width, 100.0, x, y);
    }

    /// [`transform_scale`](Self::transform_scale) for the height only.
    pub fn transform_scale_y(&mut self, height: f64, x: f64, y: f64) {
        self.transform_scale(100.0, height, x, y);
    }

    /// [`transform_scale`](Self::transform_scale) with the same scale for the width and the height.
    pub fn transform_scale_xy(&mut self, scale: f64, x: f64, y: f64) {
        self.transform_scale(scale, scale, x, y);
    }

    /// Moves what is drawn next to the right.
    pub fn transform_translate_x(&mut self, dx: f64) {
        self.transform_translate(dx, 0.0);
    }

    /// Moves what is drawn next down.
    pub fn transform_translate_y(&mut self, dy: f64) {
        self.transform_translate(0.0, dy);
    }

    /// Leans what is drawn next, by angles between -90 and 90 degrees. The point (x, y) stays.
    pub fn transform_skew(&mut self, angle_x: f64, angle_y: f64, x: f64, y: f64) {
        if !(angle_x.abs() < 90.0 && angle_y.abs() < 90.0) {
            return self.set_error(format!(
                "a skew of {angle_x} and {angle_y} is not between -90 and 90 degrees"
            ));
        }
        self.transform_at(
            [
                1.0,
                (angle_y * PI / 180.0).tan(),
                (angle_x * PI / 180.0).tan(),
                1.0,
            ],
            x,
            y,
            0.0,
            0.0,
        );
    }

    /// Leans what is drawn next to the right.
    pub fn transform_skew_x(&mut self, angle: f64, x: f64, y: f64) {
        self.transform_skew(angle, 0.0, x, y);
    }

    /// Lifts the right side of what is drawn next.
    pub fn transform_skew_y(&mut self, angle: f64, x: f64, y: f64) {
        self.transform_skew(0.0, angle, x, y);
    }

    /// Turns left and right around, at the vertical line through `x`.
    pub fn transform_mirror_horizontal(&mut self, x: f64) {
        self.transform_scale(-100.0, 100.0, x, self.setup.y);
    }

    /// Turns top and bottom around, at the horizontal line through `y`.
    pub fn transform_mirror_vertical(&mut self, y: f64) {
        self.transform_scale(100.0, -100.0, self.setup.x, y);
    }

    /// Mirrors what is drawn next at the point (x, y).
    pub fn transform_mirror_point(&mut self, x: f64, y: f64) {
        self.transform_scale(-100.0, -100.0, x, y);
    }

    /// Mirrors what is drawn next at the line through (x, y) with an angle in degrees.
    pub fn transform_mirror_line(&mut self, angle: f64, x: f64, y: f64) {
        self.transform_scale(-100.0, 100.0, x, y);
        self.transform_rotate(-2.0 * (angle - 90.0), x, y);
    }
}
