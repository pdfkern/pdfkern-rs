//! Writes hello.pdf: `cargo run --example hello`

use pdfkern::{Document, Error};

fn main() -> Result<(), Error> {
    let mut pdf = Document::new("P", "mm", "A4", "");
    pdf.set_title("Hello");
    pdf.add_page();
    pdf.set_font("Helvetica", "B", 20.0);
    pdf.cell(0.0, 12.0, "Hello");
    pdf.ln(16.0);
    pdf.set_font("Helvetica", "", 11.0);
    pdf.multi_cell(
        80.0,
        6.0,
        "A longer text is broken in lines at the width of its cell.",
        "",
        "L",
        false,
    );
    pdf.ln(4.0);

    let mut table = pdf.new_table(&[0.0, 25.0]);
    table.add_header(["Item", "Price"]);
    table.add_row(["Paper", "4.50"]);
    table.draw(&mut pdf);
    pdf.save("hello.pdf") // also has every error from before
}
