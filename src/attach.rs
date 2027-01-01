use std::borrow::Cow;
use std::sync::Arc;

use crate::document::Document;
use crate::error::Error;
use crate::object::{Dict, Ref, Value, array, dict, name, set, string, text_string};
use crate::output::Writer;
use crate::paint::write_layers;

/// A file inside the document. Make it with `..Attachment::default()`, as it can get more fields.
#[derive(Clone, Debug, Default)]
pub struct Attachment {
    /// The bytes of the file.
    pub content: Vec<u8>,
    /// The name that a reader sees.
    pub filename: String,
    /// A viewer may show it.
    pub description: String,
}

impl Document {
    /// Puts files in the document that do not belong to a place on a page.
    pub fn set_attachments(&mut self, files: Vec<Attachment>) {
        self.attachments = files.into_iter().map(Arc::new).collect();
    }

    /// Makes a rectangle of the page open a file. Nothing is drawn there. A file of several places is stored once when
    /// they get the same `Arc`.
    pub fn add_attachment_annotation(
        &mut self,
        file: impl Into<Arc<Attachment>>,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    ) {
        if self.on_page("an attachment") {
            self.put_file(file.into(), x, y, w, h);
        }
    }

    /// Sets a program that a viewer runs when it opens the document. Most viewers do not.
    pub fn set_javascript(&mut self, script: &str) {
        self.script = script.into();
    }

    /// Sets the description of the document in the XML form XMP.
    pub fn set_xmp_metadata(&mut self, xmp: impl Into<Vec<u8>>) {
        self.xmp = xmp.into();
    }

    /// Sets how a viewer opens the document. `zoom` is "fullpage", "fullwidth", "real" (100 %) or "default". `layout` is
    /// "single", "continuous", "two" or "default" (also when empty), or a name of PDF such as "TwoPageRight".
    pub fn set_display_mode(&mut self, zoom: &str, layout: &str) {
        let Some(zoom) = ["fullpage", "fullwidth", "real", "default"]
            .into_iter()
            .find(|z| *z == zoom)
        else {
            return self.set_error(format!("the zoom {zoom:?} is not known"));
        };
        let layout = match layout {
            "" | "default" => "",
            "single" | "SinglePage" => "SinglePage",
            "continuous" | "OneColumn" => "OneColumn",
            "two" | "TwoColumnLeft" => "TwoColumnLeft",
            "TwoColumnRight" => "TwoColumnRight",
            "TwoPageLeft" => "TwoPageLeft",
            "TwoPageRight" => "TwoPageRight",
            _ => return self.set_error(format!("the layout {layout:?} is not known")),
        };
        (self.zoom, self.layout) = (zoom, layout);
    }

    /// Adds what is not on a page to the catalog.
    pub(crate) fn write_extras(
        &self,
        w: &mut Writer<'_>,
        catalog: &mut Dict,
        first: Option<&Ref>,
    ) -> Result<(), Error> {
        let mut names = Dict::new();
        if !self.attachments.is_empty() {
            let mut list = Vec::new();
            for (i, file) in self.attachments.iter().enumerate() {
                list.push(string(format!("Attachment{:06}", i + 1))); // the names must be in order
                list.push(w.file(file).into());
            }
            set(&mut names, "EmbeddedFiles", dict([("Names", list.into())]));
        }
        if !self.script.is_empty() {
            let run = dict([("S", name("JavaScript")), ("JS", text_string(&self.script))]);
            set(
                &mut names,
                "JavaScript",
                dict([("Names", array([string("Script"), run.into()]))]),
            );
        }
        if !names.is_empty() {
            set(catalog, "Names", names);
        }
        if !self.xmp.is_empty() {
            let d = dict([("Type", name("Metadata")), ("Subtype", name("XML"))]);
            set(catalog, "Metadata", w.add_packed(d, &self.xmp));
        }
        if let Some(first) = first {
            let first = Value::Ref(*first);
            match self.zoom {
                "fullpage" => set(catalog, "OpenAction", vec![first, name("Fit")]),
                "fullwidth" => set(
                    catalog,
                    "OpenAction",
                    vec![first, name("FitH"), Value::Null],
                ),
                "real" => {
                    set(
                        catalog,
                        "OpenAction",
                        vec![first, name("XYZ"), Value::Null, Value::Null, Value::Int(1)],
                    );
                }
                _ => {}
            }
        }
        if !self.layout.is_empty() {
            set(catalog, "PageLayout", name(self.layout));
        }
        if !self.layers.is_empty() {
            set(catalog, "OCProperties", write_layers(self, w)?);
            if self.layer_pane {
                set(catalog, "PageMode", name("UseOC"));
            }
        }
        Ok(())
    }
}

impl Attachment {
    pub(crate) fn write(&self, w: &mut Writer<'_>) -> Ref {
        let params = dict([("Size", self.content.len().into())]);
        let d = dict([("Type", name("EmbeddedFile")), ("Params", params.into())]);
        let content = Value::Ref(w.add_stream(d, Cow::Borrowed(&self.content)));
        w.add(dict([
            ("Type", name("Filespec")),
            ("F", text_string(&self.filename)),
            ("UF", text_string(&self.filename)),
            ("Desc", text_string(&self.description)),
            ("EF", dict([("F", content.clone()), ("UF", content)]).into()),
        ]))
    }
}
