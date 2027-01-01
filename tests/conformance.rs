//! Draws the documents of tests/conformance/cases.json and compares them with what the Go library makes of them.
//!
//! PDFKERN_CONFORMANCE can name another folder with the same content, for example one with fonts that must not be published.

use std::collections::HashMap;
use std::io::Read;
use std::ops::Range;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use pdfkern::{
    Attachment, CellStyle, Cipher, Color, Document, Error, ImageInfo, ImageOptions, Permission,
    Protection, Run, Source, Table, TableCell, Template,
};
use serde_json::{Value as Json, json};

#[test]
fn conformance() {
    let folder = std::env::var_os("PDFKERN_CONFORMANCE").map_or_else(
        || PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/conformance")),
        PathBuf::from,
    );
    let text = std::fs::read(folder.join("cases.json")).unwrap();
    let cases: Vec<Json> = serde_json::from_slice(&text).unwrap();
    assert!(!cases.is_empty());
    let mut failed = Vec::new();
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| run(&folder, case)));
        let problem = match (result, case.get("error")) {
            (Err(_), _) => "it panics".into(),
            (Ok(Err(_)), Some(_)) => continue,
            (Ok(Err(e)), None) => format!("error: {e}"),
            (Ok(Ok(_)), Some(e)) => format!("no error, want: {e}"),
            (Ok(Ok(pdf)), None) => {
                let golden =
                    std::fs::File::open(folder.join("golden").join(format!("{name}.z"))).unwrap();
                let (got, want) = (normal(&pdf), unpack(golden));
                if got == want {
                    continue;
                }
                let at = got.iter().zip(&want).take_while(|(a, b)| a == b).count();
                let part = |b: &[u8]| {
                    String::from_utf8_lossy(&b[at.saturating_sub(60)..b.len().min(at + 60)])
                        .into_owned()
                };
                format!(
                    "differs at byte {at}:\n got {:?}\nwant {:?}",
                    part(&got),
                    part(&want)
                )
            }
        };
        failed.push(format!("{name}: {problem}"));
    }
    assert!(
        failed.is_empty(),
        "{} of {} cases fail:\n{}",
        failed.len(),
        cases.len(),
        failed.join("\n")
    );
    println!("{} cases", cases.len());
}

/// What a step keeps for later ones.
#[derive(Clone)]
enum Kept {
    Number(usize),
    Image(Option<ImageInfo>),
    Template(Template),
    Source(Source),
    Table(Box<Table>),
}

#[derive(Clone)]
struct Runner {
    input: PathBuf,
    vars: Arc<Mutex<HashMap<String, Kept>>>,
}

fn run(folder: &std::path::Path, case: &Json) -> Result<Vec<u8>, Error> {
    let (new, input) = (Args(case["new"].as_array().unwrap()), folder.join("in"));
    let mut d = Document::new(new.str(0), new.str(1), new.str(2), &input);
    d.set_producer("github.com/pdfkern/pdfkern-go");
    d.set_creation_date(UNIX_EPOCH);
    Runner {
        input,
        vars: Arc::default(),
    }
    .steps(&mut d, &case["steps"])?;
    d.to_bytes()
}

/// The arguments of a call.
struct Args<'a>(&'a [Json]);

impl<'a> Args<'a> {
    fn str(&self, i: usize) -> &'a str {
        self.0[i].as_str().unwrap()
    }

    fn num(&self, i: usize) -> f64 {
        self.0[i].as_f64().unwrap()
    }

    /// A number whose negative values mean that there is none.
    fn positive(&self, i: usize) -> Option<f64> {
        Some(self.num(i)).filter(|v| *v >= 0.0)
    }

    /// The next `N` numbers.
    fn nums<const N: usize>(&self, from: usize) -> [f64; N] {
        std::array::from_fn(|i| self.num(from + i))
    }

    fn int<T: TryFrom<i64, Error: std::fmt::Debug>>(&self, i: usize) -> T {
        self.0[i].as_i64().unwrap().try_into().unwrap()
    }

    fn bool(&self, i: usize) -> bool {
        self.0[i].as_bool().unwrap()
    }

    /// The Go library also takes numbers outside of 0 to 255.
    fn color(&self, i: usize) -> Color {
        let part = |i: usize| self.0[i].as_i64().unwrap().clamp(0, 255) as u8;
        Color::rgb(part(i), part(i + 1), part(i + 2))
    }

    fn strings(&self, range: Range<usize>) -> Vec<&'a str> {
        self.0[range].iter().map(|v| v.as_str().unwrap()).collect()
    }

    fn all_nums(&self, i: usize) -> Vec<f64> {
        self.0[i]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect()
    }

    fn pair(&self, i: usize) -> (f64, f64) {
        let [x, y] = self.all_nums(i).try_into().unwrap();
        (x, y)
    }

    fn points(&self, i: usize) -> Vec<(f64, f64)> {
        let list = Args(self.0[i].as_array().unwrap());
        (0..list.0.len()).map(|i| list.pair(i)).collect()
    }
}

impl Runner {
    fn steps(&self, d: &mut Document, steps: &Json) -> Result<(), Error> {
        for step in steps.as_array().into_iter().flatten() {
            self.step(d, step)?;
        }
        Ok(())
    }

    fn step(&self, d: &mut Document, step: &Json) -> Result<(), Error> {
        let on = step.get("on").map(|on| on.as_str().unwrap());
        if let Some(fields) = step.get("fields") {
            let mut vars = self.vars.lock().unwrap();
            let Some(Kept::Table(t)) = vars.get_mut(on.unwrap()) else {
                panic!("no table")
            };
            for (k, v) in fields.as_object().unwrap() {
                set_field(t, k, v);
            }
            return Ok(());
        }
        let call = step.get("call").unwrap_or(step).as_array().unwrap();
        let (method, a) = (call[0].as_str().unwrap(), Args(&call[1..]));
        let mut results = Vec::new();
        let kept = match on {
            Some(name) => {
                let mut kept = self.vars.lock().unwrap()[name].clone();
                self.call_on(d, &mut kept, method, &a, &mut results);
                self.vars.lock().unwrap().insert(name.into(), kept);
                None
            }
            None => self.call(d, method, &a, &mut results)?,
        };
        if let Some(name) = step.get("set") {
            self.vars
                .lock()
                .unwrap()
                .insert(name.as_str().unwrap().into(), kept.expect("a result"));
        }
        if step.get("check") == Some(&json!(true)) {
            let (got, want) = (Json::from(results), &step["want"]);
            if !same(&got, want) {
                return Err(format!("{step} gives {got}").into());
            }
        }
        Ok(())
    }

    fn call_on(
        &self,
        d: &mut Document,
        on: &mut Kept,
        method: &str,
        a: &Args,
        results: &mut Vec<Json>,
    ) {
        match (on, method) {
            (Kept::Source(s), "PageCount") => results.push(json!(s.page_count())),
            (Kept::Template(t), "Size") => push_pair(results, t.size()),
            (Kept::Image(i), "Extent") => push_pair(results, i.unwrap().extent()),
            (Kept::Table(t), "AddHeader") => t.add_header(cells(a.0)),
            (Kept::Table(t), "AddRow") => t.add_row(cells(a.0)),
            (Kept::Table(t), "AddStyledRow") => t.add_styled_row(style(&a.0[0]), cells(&a.0[1..])),
            (Kept::Table(t), "Draw") => t.draw(d),
            _ => panic!("no method {method}"),
        }
    }

    fn kept(&self, v: &Json) -> Kept {
        self.vars.lock().unwrap()[v["var"].as_str().unwrap()].clone()
    }

    fn number(&self, v: &Json) -> usize {
        match v.as_u64() {
            Some(n) => n as usize,
            None => match self.kept(v) {
                Kept::Number(n) => n,
                _ => panic!("no number"),
            },
        }
    }

    fn template(&self, v: &Json) -> Template {
        let Kept::Template(t) = self.kept(v) else {
            panic!("no template")
        };
        t
    }

    fn source(&self, v: &Json) -> Source {
        let Kept::Source(s) = self.kept(v) else {
            panic!("no source")
        };
        s
    }

    /// A text, or the path of a file.
    fn path(&self, v: &Json) -> String {
        match v.get("path") {
            Some(name) => self
                .input
                .join(name.as_str().unwrap())
                .to_str()
                .unwrap()
                .into(),
            None => v.as_str().unwrap().into(),
        }
    }

    /// The bytes of a text or a file.
    fn bytes(&self, v: &Json) -> Vec<u8> {
        match v.get("file") {
            Some(name) => std::fs::read(self.input.join(name.as_str().unwrap())).unwrap(),
            None => v.as_str().unwrap().into(),
        }
    }

    /// The function of a list of steps.
    fn function(&self, v: &Json) -> impl FnMut(&mut Document) + Send + 'static {
        let (runner, steps) = (self.clone(), v["do"].clone());
        move |d| {
            if let Err(e) = runner.steps(d, &steps) {
                d.set_error(e);
            }
        }
    }

    /// Calls a method of the document. `results` gets what it returns, unless that is kept.
    fn call(
        &self,
        d: &mut Document,
        method: &str,
        a: &Args,
        results: &mut Vec<Json>,
    ) -> Result<Option<Kept>, Error> {
        match method {
            "Open" => return Ok(Some(Kept::Source(Source::open(self.bytes(&a.0[0]))?))),
            "AddAttachmentAnnotation" => {
                let [x, y, w, h] = a.nums(1);
                d.add_attachment_annotation(attachment(&a.0[0]), x, y, w, h);
            }
            "AddLayer" => return Ok(Some(Kept::Number(d.add_layer(a.str(0), a.bool(1))))),
            "AddLink" => return Ok(Some(Kept::Number(d.add_link()))),
            "AddPage" => d.add_page(),
            "AddPageFormat" => d.add_page_format(a.str(0), a.pair(1)),
            "AddPageSize" => d.add_page_size(a.num(0), a.num(1)),
            "AddSpotColor" => d.add_spot_color(a.str(0), a.int(1), a.int(2), a.int(3), a.int(4)),
            "AddUTF8Font" => d.add_utf8_font(a.str(0), a.str(1), a.str(2)),
            "AddUTF8FontFromBytes" => {
                d.add_utf8_font_from_bytes(a.str(0), a.str(1), self.bytes(&a.0[2]))
            }
            "AliasNbPages" => d.alias_nb_pages(a.str(0)),
            "Arc" => {
                let [x, y, rx, ry, rotate, start, end] = a.nums(0);
                d.arc(x, y, rx, ry, rotate, start, end, a.str(7));
            }
            "ArcTo" => {
                let [x, y, rx, ry, rotate, start, end] = a.nums(0);
                d.arc_to(x, y, rx, ry, rotate, start, end);
            }
            "BeginLayer" => d.begin_layer(self.number(&a.0[0])),
            "Beziergon" => d.beziergon(&a.points(0), a.str(1)),
            "Bookmark" => d.bookmark(a.str(0), a.int(1), Some(a.num(2)).filter(|y| *y != -1.0)),
            "Cell" => d.cell(a.num(0), a.num(1), a.str(2)),
            "CellFormat" => {
                let link = self.number(&a.0[7]);
                d.cell_format(
                    a.num(0),
                    a.num(1),
                    a.str(2),
                    a.str(3),
                    a.int(4),
                    a.str(5),
                    a.bool(6),
                    link,
                    a.str(8),
                );
            }
            "Cellf" if a.str(2) == "%d of %s" => {
                d.cell(
                    a.num(0),
                    a.num(1),
                    &format!("{} of {}", a.int::<i64>(3), a.str(4)),
                );
            }
            "Circle" => d.circle(a.num(0), a.num(1), a.num(2), a.str(3)),
            "ClipCircle" => d.clip_circle(a.num(0), a.num(1), a.num(2), a.bool(3)),
            "ClipEllipse" => d.clip_ellipse(a.num(0), a.num(1), a.num(2), a.num(3), a.bool(4)),
            "ClipEnd" => d.clip_end(),
            "ClipPolygon" => d.clip_polygon(&a.points(0), a.bool(1)),
            "ClipRect" => d.clip_rect(a.num(0), a.num(1), a.num(2), a.num(3), a.bool(4)),
            "ClipRoundedRect" => {
                let [x, y, w, h, r] = a.nums(0);
                d.clip_rounded_rect(x, y, w, h, r, a.bool(5));
            }
            "ClipRoundedRectExt" => {
                let [x, y, w, h, tl, tr, br, bl] = a.nums(0);
                d.clip_rounded_rect_ext(x, y, w, h, tl, tr, br, bl, a.bool(8));
            }
            "ClipText" => d.clip_text(a.num(0), a.num(1), a.str(2), a.bool(3)),
            "ClosePath" => d.close_path(),
            "CreateTemplate" => {
                return Ok(Some(Kept::Template(
                    d.create_template(self.function(&a.0[0])),
                )));
            }
            "CreateTemplateCustom" => {
                let template =
                    d.create_template_custom(a.pair(0), a.pair(1), self.function(&a.0[2]));
                return Ok(Some(Kept::Template(template)));
            }
            "Curve" => {
                let [x0, y0, cx, cy, x1, y1] = a.nums(0);
                d.curve(x0, y0, cx, cy, x1, y1, a.str(6));
            }
            "CurveBezierCubic" => {
                let [x0, y0, cx0, cy0, cx1, cy1, x1, y1] = a.nums(0);
                d.curve_bezier_cubic(x0, y0, cx0, cy0, cx1, cy1, x1, y1, a.str(8));
            }
            "CurveBezierCubicTo" => {
                let [cx0, cy0, cx1, cy1, x, y] = a.nums(0);
                d.curve_bezier_cubic_to(cx0, cy0, cx1, cy1, x, y);
            }
            "CurveTo" => d.curve_to(a.num(0), a.num(1), a.num(2), a.num(3)),
            "DrawPath" => d.draw_path(a.str(0)),
            "Ellipse" => d.ellipse(a.num(0), a.num(1), a.num(2), a.num(3), a.num(4), a.str(5)),
            "EndLayer" => d.end_layer(),
            "GetAlpha" => {
                let (alpha, blend) = d.get_alpha();
                results.extend([json!(alpha), json!(blend)]);
            }
            "GetAutoPageBreak" => {
                let (auto, margin) = d.get_auto_page_break();
                results.extend([json!(auto), json!(margin)]);
            }
            "GetCellMargin" => results.push(json!(d.get_cell_margin())),
            "GetConversionRatio" => results.push(json!(d.get_conversion_ratio())),
            "GetDrawColor" => push_color(results, d.get_draw_color()),
            "GetFillColor" => push_color(results, d.get_fill_color()),
            "GetTextColor" => push_color(results, d.get_text_color()),
            "GetDrawSpotColor" => push_spot(results, d.get_draw_spot_color()),
            "GetFillSpotColor" => push_spot(results, d.get_fill_spot_color()),
            "GetTextSpotColor" => push_spot(results, d.get_text_spot_color()),
            "GetFontFamily" => results.push(json!(d.get_font_family())),
            "GetFontStyle" => results.push(json!(d.get_font_style())),
            "GetFontSize" => push_pair(results, d.get_font_size()),
            "GetLineWidth" => results.push(json!(d.get_line_width())),
            "GetMargins" => {
                let (left, top, right, bottom) = d.get_margins();
                results.extend([left, top, right, bottom].map(|v| json!(v)));
            }
            "GetPageSize" => push_pair(results, d.get_page_size()),
            "GetPageSizeStr" => {
                let (w, h) = d.get_page_size_str(a.str(0));
                results.push(json!({"Wd": w, "Ht": h}));
            }
            "GetStringWidth" => results.push(json!(d.get_string_width(a.str(0)))),
            "GetX" => results.push(json!(d.get_x())),
            "GetXY" => push_pair(results, d.get_xy()),
            "GetY" => results.push(json!(d.get_y())),
            "Image" => {
                let (link, link_str) = (self.number(&a.0[7]), a.str(8));
                let options = ImageOptions {
                    flow: a.bool(5),
                    link,
                    link_str,
                };
                d.image(
                    self.path(&a.0[0]),
                    a.positive(1),
                    a.num(2),
                    a.num(3),
                    a.num(4),
                    options,
                );
            }
            "ImageOptions" => {
                let x = if a.0[6]["AllowNegativePosition"] == json!(true) {
                    Some(a.num(1))
                } else {
                    a.positive(1)
                };
                let options = ImageOptions {
                    flow: a.bool(5),
                    link: self.number(&a.0[7]),
                    link_str: a.str(8),
                };
                d.image(self.path(&a.0[0]), x, a.num(2), a.num(3), a.num(4), options);
            }
            "ImportPage" => {
                return Ok(Some(Kept::Template(
                    d.import_page(&self.source(&a.0[0]), a.int(1))?,
                )));
            }
            "ImportPageFromFile" => {
                return Ok(Some(Kept::Template(
                    d.import_page_from_file(self.path(&a.0[0]), a.int(1))?,
                )));
            }
            "Line" => d.line(a.num(0), a.num(1), a.num(2), a.num(3)),
            "LineTo" => d.line_to(a.num(0), a.num(1)),
            "LinearGradient" => {
                let ([x, y, w, h], [x1, y1, x2, y2]) = (a.nums(0), a.nums(10));
                d.linear_gradient(x, y, w, h, a.color(4), a.color(7), x1, y1, x2, y2);
            }
            "RadialGradient" => {
                let ([x, y, w, h], [x1, y1, x2, y2, r]) = (a.nums(0), a.nums(10));
                d.radial_gradient(x, y, w, h, a.color(4), a.color(7), x1, y1, x2, y2, r);
            }
            "Link" => d.link(a.num(0), a.num(1), a.num(2), a.num(3), self.number(&a.0[4])),
            "LinkString" => d.link_string(a.num(0), a.num(1), a.num(2), a.num(3), a.str(4)),
            "Ln" => d.ln(a.positive(0)),
            "MoveTo" => d.move_to(a.num(0), a.num(1)),
            "MultiCell" => {
                d.multi_cell(a.num(0), a.num(1), a.str(2), a.str(3), a.str(4), a.bool(5))
            }
            "NewTable" => {
                let widths: Vec<f64> = (0..a.0.len()).map(|i| a.num(i)).collect();
                return Ok(Some(Kept::Table(Box::new(d.new_table(&widths)))));
            }
            "OpenLayerPane" => d.open_layer_pane(),
            "PageBreakTrigger" => results.push(json!(d.page_break_trigger())),
            "PageCount" => results.push(json!(d.page_count())),
            "PageNo" => results.push(json!(d.page_no())),
            "PageSize" => {
                let (w, h, unit) = d.page_size(a.int(0));
                results.extend([json!(w), json!(h), json!(unit)]);
            }
            "PointConvert" => results.push(json!(d.point_convert(a.num(0)))),
            "UnitToPointConvert" => results.push(json!(d.unit_to_point_convert(a.num(0)))),
            "Polygon" => d.polygon(&a.points(0), a.str(1)),
            "Rect" => d.rect(a.num(0), a.num(1), a.num(2), a.num(3), a.str(4)),
            "RegisterImage" => return Ok(Some(Kept::Image(d.register_image(self.path(&a.0[0]))))),
            "RegisterImageReader" => {
                return Ok(Some(Kept::Image(
                    d.register_image_reader(a.str(0), self.bytes(&a.0[2]).as_slice()),
                )));
            }
            "RoundedRect" => {
                let [x, y, w, h, r] = a.nums(0);
                d.rounded_rect(x, y, w, h, r, a.str(5), a.str(6));
            }
            "RoundedRectExt" => {
                let [x, y, w, h, tl, tr, br, bl] = a.nums(0);
                d.rounded_rect_ext(x, y, w, h, tl, tr, br, bl, a.str(8));
            }
            "SetAcceptPageBreakFunc" => {
                let (mut accept, answer) =
                    (self.function(&a.0[0]), a.0[0]["returns"] == json!(true));
                d.set_accept_page_break_func(move |d| {
                    accept(d);
                    answer
                });
            }
            "SetAlpha" => d.set_alpha(a.num(0), a.str(1)),
            "SetAttachments" => {
                d.set_attachments(a.0[0].as_array().unwrap().iter().map(attachment).collect())
            }
            "SetAuthor" => d.set_author(a.str(0)),
            "SetAutoPageBreak" => d.set_auto_page_break(a.bool(0), a.num(1)),
            "SetCellMargin" => d.set_cell_margin(a.num(0)),
            "SetCompression" => d.set_compression(a.bool(0)),
            "SetCreationDate" => d.set_creation_date(UNIX_EPOCH + Duration::from_secs(a.int(0))),
            "SetCreator" => d.set_creator(a.str(0)),
            "SetDashPattern" => d.set_dash_pattern(&a.all_nums(0), a.num(1)),
            "SetDisplayMode" => d.set_display_mode(a.str(0), a.str(1)),
            "SetDrawColor" => d.set_draw_color(a.color(0)),
            "SetDrawSpotColor" => d.set_draw_spot_color(a.str(0), a.int(1)),
            "SetFallbackFonts" => d.set_fallback_fonts(&a.strings(0..a.0.len())),
            "SetFamilyFallbackFonts" => {
                d.set_family_fallback_fonts(a.str(0), &a.strings(1..a.0.len()))
            }
            "SetFillColor" => d.set_fill_color(a.color(0)),
            "SetFillSpotColor" => d.set_fill_spot_color(a.str(0), a.int(1)),
            "SetFont" => d.set_font(a.str(0), a.str(1), a.num(2)),
            "SetFontSize" => d.set_font_size(a.num(0)),
            "SetFontStyle" => d.set_font_style(a.str(0)),
            "SetFontUnitSize" => d.set_font_unit_size(a.num(0)),
            "SetFooterFunc" => d.set_footer_func(self.function(&a.0[0])),
            "SetFooterFuncLpi" => {
                let mut draw = self.function(&a.0[0]);
                d.set_footer_func_lpi(move |d, _| draw(d));
            }
            "SetHeaderFunc" => d.set_header_func(self.function(&a.0[0])),
            "SetHeaderFuncMode" => {
                let (mut draw, home) = (self.function(&a.0[0]), a.bool(1));
                d.set_header_func(move |d| {
                    draw(d);
                    if home {
                        d.set_home_xy();
                    }
                });
            }
            "SetHomeXY" => d.set_home_xy(),
            "SetJavascript" => d.set_javascript(a.str(0)),
            "SetKerning" => d.set_kerning(a.bool(0)),
            "SetKeywords" => d.set_keywords(a.str(0)),
            "SetLeftMargin" => d.set_left_margin(a.num(0)),
            "SetLineCapStyle" => d.set_line_cap_style(a.str(0)),
            "SetLineJoinStyle" => d.set_line_join_style(a.str(0)),
            "SetLineWidth" => d.set_line_width(a.num(0)),
            "SetLink" => {
                let page: i64 = a.int(2);
                let page = (page != -1).then(|| usize::try_from(page).unwrap_or(0));
                d.set_link(
                    self.number(&a.0[0]),
                    Some(a.num(1)).filter(|y| *y != -1.0),
                    page,
                );
            }
            "SetMargins" => d.set_margins(a.num(0), a.num(1), a.positive(2)),
            "SetModificationDate" => {
                d.set_modification_date(UNIX_EPOCH + Duration::from_secs(a.int(0)))
            }
            "SetPage" => d.set_page(a.int(0)),
            "SetPageBox" => d.set_page_box(a.str(0), a.num(1), a.num(2), a.num(3), a.num(4)),
            "SetPageBoxRec" => {
                let rect = a.0[1].as_object().unwrap();
                let (corner, size) = (&rect["PointType"], &rect["SizeType"]);
                let part = |v: &Json, i: usize| v[i].as_f64().unwrap();
                d.set_page_box(
                    a.str(0),
                    part(corner, 0),
                    part(corner, 1),
                    part(size, 0),
                    part(size, 1),
                );
            }
            "SetProducer" => d.set_producer(a.str(0)),
            "SetProtection" => d.set_protection(protection(&a.0[0])?),
            "SetRightMargin" => d.set_right_margin(a.num(0)),
            "SetSubject" => d.set_subject(a.str(0)),
            "SetTFPDFCompat" => d.set_tfpdf_compat(a.bool(0)),
            "SetTextColor" => d.set_text_color(a.color(0)),
            "SetTextRenderingMode" => d.set_text_rendering_mode(a.int(0)),
            "SetTextSpotColor" => d.set_text_spot_color(a.str(0), a.int(1)),
            "SetTitle" => d.set_title(a.str(0)),
            "SetTopMargin" => d.set_top_margin(a.num(0)),
            "SetUnderlineThickness" => d.set_underline_thickness(a.num(0)),
            "SetWordSpacing" => d.set_word_spacing(a.num(0)),
            "SetX" => d.set_x(a.num(0)),
            "SetXY" => d.set_xy(a.num(0), a.num(1)),
            "SetXmpMetadata" => d.set_xmp_metadata(a.str(0)),
            "SetY" => d.set_y(a.num(0)),
            "SplitText" => results.push(json!(d.split_text(a.str(0), a.num(1)))),
            "SubWrite" => {
                let link = self.number(&a.0[4]);
                d.sub_write(a.num(0), a.str(1), a.num(2), a.num(3), link, a.str(5));
            }
            "Text" => d.text(a.num(0), a.num(1), a.str(2)),
            "Transform" => d.transform(a.all_nums(0).try_into().unwrap()),
            "TransformBegin" => d.transform_begin(),
            "TransformEnd" => d.transform_end(),
            "TransformMirrorHorizontal" => d.transform_mirror_horizontal(a.num(0)),
            "TransformMirrorLine" => d.transform_mirror_line(a.num(0), a.num(1), a.num(2)),
            "TransformMirrorPoint" => d.transform_mirror_point(a.num(0), a.num(1)),
            "TransformMirrorVertical" => d.transform_mirror_vertical(a.num(0)),
            "TransformRotate" => d.transform_rotate(a.num(0), a.num(1), a.num(2)),
            "TransformScale" => d.transform_scale(a.num(0), a.num(1), a.num(2), a.num(3)),
            "TransformScaleX" => d.transform_scale_x(a.num(0), a.num(1), a.num(2)),
            "TransformScaleXY" => d.transform_scale_xy(a.num(0), a.num(1), a.num(2)),
            "TransformScaleY" => d.transform_scale_y(a.num(0), a.num(1), a.num(2)),
            "TransformSkew" => d.transform_skew(a.num(0), a.num(1), a.num(2), a.num(3)),
            "TransformSkewX" => d.transform_skew_x(a.num(0), a.num(1), a.num(2)),
            "TransformSkewY" => d.transform_skew_y(a.num(0), a.num(1), a.num(2)),
            "TransformTranslate" => d.transform_translate(a.num(0), a.num(1)),
            "TransformTranslateX" => d.transform_translate_x(a.num(0)),
            "TransformTranslateY" => d.transform_translate_y(a.num(0)),
            "UseTemplate" => {
                d.use_template(
                    &self.template(&a.0[0]),
                    a.num(1),
                    a.num(2),
                    a.num(3),
                    a.num(4),
                );
            }
            "UseTemplateScaled" => {
                let ((x, y), (w, h)) = (a.pair(1), a.pair(2));
                d.use_template(&self.template(&a.0[0]), x, y, w, h);
            }
            "Write" => d.write(a.num(0), a.str(1)),
            "WriteAligned" => d.write_aligned(a.num(0), a.num(1), a.str(2), a.str(3)),
            "WriteLinkID" => d.write_link_id(a.num(0), a.str(1), self.number(&a.0[2])),
            "WriteLinkString" => d.write_link_string(a.num(0), a.str(1), a.str(2)),
            "Writef" if a.str(1) == "%s-%d" => {
                d.write(a.num(0), &format!("{}-{}", a.str(2), a.int::<i64>(3)));
            }
            _ => panic!("no method {method}"),
        }
        Ok(None)
    }
}

fn push_pair(results: &mut Vec<Json>, (a, b): (f64, f64)) {
    results.extend([json!(a), json!(b)]);
}

fn push_color(results: &mut Vec<Json>, c: Color) {
    results.extend([c.r, c.g, c.b].map(|v| json!(v)));
}

fn push_spot(results: &mut Vec<Json>, (name, c, m, y, k): (&str, u8, u8, u8, u8)) {
    results.push(json!(name));
    results.extend([c, m, y, k].map(|v| json!(v)));
}

/// Compares results. In Go an empty list can be null.
fn same(got: &Json, want: &Json) -> bool {
    match (got, want) {
        (Json::Number(a), Json::Number(b)) => {
            (a.as_f64().unwrap() - b.as_f64().unwrap()).abs() <= 1e-6
        }
        (Json::Array(a), Json::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Json::Object(a), Json::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| same(v, &b[k]))
        }
        (Json::Array(a), Json::Null) => a.is_empty(),
        _ => got == want,
    }
}

fn text(v: &Json) -> String {
    v.as_str().unwrap().into()
}

fn color(v: &Json) -> Option<Color> {
    (!v.is_null()).then(|| Args(v.as_array().unwrap()).color(0))
}

fn attachment(v: &Json) -> Attachment {
    let mut out = Attachment::default();
    for (k, v) in v.as_object().unwrap() {
        match k.as_str() {
            "Content" => out.content = text(v).into(),
            "Filename" => out.filename = text(v),
            "Description" => out.description = text(v),
            _ => panic!("no field {k}"),
        }
    }
    out
}

fn protection(v: &Json) -> Result<Protection, Error> {
    let mut out = Protection::default();
    for (k, v) in v.as_object().unwrap() {
        match (k.as_str(), v.as_u64()) {
            ("UserPassword", _) => out.user_password = text(v),
            ("OwnerPassword", _) => out.owner_password = text(v),
            ("Permissions", Some(20)) => out.permissions = Permission::PRINT | Permission::COPY,
            ("Cipher", Some(0)) => out.cipher = Cipher::Aes256,
            ("Cipher", Some(1)) => out.cipher = Cipher::Rc4,
            ("Cipher", _) => return Err("the type does not allow another cipher".into()),
            _ => panic!("no field {k}: {v}"),
        }
    }
    Ok(out)
}

fn style(v: &Json) -> CellStyle {
    let mut out = CellStyle::default();
    for (k, v) in v.as_object().unwrap() {
        match k.as_str() {
            "Family" => out.family = text(v),
            "Style" => out.style = text(v),
            "Size" => out.size = v.as_f64().unwrap(),
            "Color" => out.color = color(v),
            "Fill" => out.fill = color(v),
            "Align" => out.align = text(v),
            "Border" => out.border = text(v),
            _ => panic!("no field {k}"),
        }
    }
    out
}

fn part(v: &Json) -> Run {
    let mut out = Run::default();
    for (k, v) in v.as_object().unwrap() {
        match k.as_str() {
            "Text" => out.text = text(v),
            "Family" => out.family = text(v),
            "Style" => out.style = text(v),
            "Size" => out.size = v.as_f64().unwrap(),
            "Color" => out.color = color(v),
            "Link" => out.link = text(v),
            _ => panic!("no field {k}"),
        }
    }
    out
}

/// A cell, or several ones for a list of texts.
fn cells(list: &[Json]) -> Vec<TableCell> {
    let mut out = Vec::new();
    for v in list {
        out.push(match v {
            Json::Null => TableCell::default(),
            Json::Bool(v) => (*v).into(),
            Json::String(v) => v.as_str().into(),
            Json::Number(v) => match v.as_i64() {
                Some(v) => v.into(),
                None => v.as_f64().unwrap().into(),
            },
            Json::Array(list) if list[0].is_string() => {
                out.extend(cells(list));
                continue;
            }
            Json::Array(list) => list.iter().map(part).collect::<Vec<_>>().into(),
            Json::Object(fields) => {
                let mut c = TableCell::default();
                for (k, v) in fields {
                    match k.as_str() {
                        "Text" => c.text = text(v),
                        "Runs" => c.runs = v.as_array().unwrap().iter().map(part).collect(),
                        "ColSpan" => c.col_span = v.as_u64().unwrap() as usize,
                        "RowSpan" => c.row_span = v.as_u64().unwrap() as usize,
                        "Style" => c.style = style(v),
                        _ => panic!("no field {k}"),
                    }
                }
                c
            }
        });
    }
    out
}

fn set_field(t: &mut Table, name: &str, v: &Json) {
    match name {
        "BorderColor" => t.border_color = color(v),
        "BorderWidth" => t.border_width = v.as_f64().unwrap(),
        "Columns" => t.columns = v.as_array().unwrap().iter().map(style).collect(),
        "HeaderStyle" => t.header_style = style(v),
        "LineHeight" => t.line_height = v.as_f64().unwrap(),
        "Padding" => t.padding = v.as_f64().unwrap(),
        "Stripe" => t.stripe = color(v),
        "Style" => t.style = style(v),
        "Width" => t.width = v.as_f64().unwrap(),
        _ => panic!("no field {name}"),
    }
}

fn unpack(packed: impl Read) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(packed)
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn find(data: &[u8], what: &str) -> Option<usize> {
    data.windows(what.len()).position(|w| w == what.as_bytes())
}

/// Reports that an object starts here: "12 0 obj".
fn is_object(data: &[u8]) -> bool {
    let digits = data.iter().take_while(|c| c.is_ascii_digit()).count();
    digits > 0 && data[digits..].starts_with(b" 0 obj\n")
}

/// A PDF without what depends on the compressor: the packed streams are unpacked, "/Length n" is "/Length 0" in the
/// dictionary of a stream, and the table with the places of the objects and its place at the end are left out.
fn normal(pdf: &[u8]) -> Vec<u8> {
    let second = find(pdf, "\n").unwrap() + 1;
    let start = (second..pdf.len()).find(|i| is_object(&pdf[*i..])).unwrap();
    let (head, mut rest) = pdf.split_at(start);
    let mut out = head.to_vec();
    while is_object(rest) {
        let end = find(rest, "\nendobj\n").unwrap() + "\nendobj\n".len();
        let Some(start) = find(&rest[..end], "\nstream\n") else {
            out.extend(&rest[..end]);
            rest = &rest[end..];
            continue;
        };
        let (d, data) = (&rest[..start], &rest[start + "\nstream\n".len()..]);
        let at = find(d, "/Length ").unwrap() + "/Length ".len();
        let digits = d[at..].iter().take_while(|c| c.is_ascii_digit()).count();
        let size: usize = std::str::from_utf8(&d[at..at + digits])
            .unwrap()
            .parse()
            .unwrap();
        out.extend([&d[..at], b"0", &d[at + digits..], b"\nstream\n"].concat());
        if find(d, "/Filter /FlateDecode\n").is_some() {
            out.extend(unpack(&data[..size]));
        } else {
            out.extend(&data[..size]);
        }
        let end = "\nendstream\nendobj\n";
        out.extend(end.as_bytes());
        rest = data[size..].strip_prefix(end.as_bytes()).unwrap();
    }
    assert!(
        rest.starts_with(b"xref\n"),
        "the document has something else between its objects"
    );
    let to = rest
        .windows(11)
        .rposition(|w| w == b"\nstartxref\n")
        .unwrap();
    out.extend(&rest[find(rest, "trailer\n").unwrap()..=to]);
    out
}
