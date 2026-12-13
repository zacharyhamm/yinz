//! Markdown alone also exposes the UI serializers.
use yinz_plugin_sdk::ui::{
    markdown::{parse, render, style_text, wrap, MdBlock, MdLine, MdStyle, Options},
    serialize_text_with_coordinates, Text,
};

fn main() {
    let source = "**日** and text";
    let blocks: Vec<MdBlock> = parse(source);
    let wrapped: Vec<MdLine> = wrap(&blocks, 20, Options::compact());
    let rendered: Vec<MdLine> = render(source, 20, Options::compact());
    for (row, line) in wrapped.iter().chain(&rendered).enumerate() {
        let styles: &[MdStyle] = &line.styles;
        let text: Text = style_text(&line.text, styles, false);
        let _: String = serialize_text_with_coordinates(&text, 0, row, Some(20), Some(1));
    }
}
