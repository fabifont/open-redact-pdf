mod cff_encoding;
mod display;
mod font;
mod interpret;
mod search;
#[cfg(test)]
mod test_glyphs;
pub mod text;

pub use text::{
    ExtractOptions, ExtractedPageText, Glyph, GlyphLocation, InvocationPath, SearchOptions,
    TextItem, TextMatch, TextOrder, analyze_page_text, search_page_regex, search_page_text,
    search_page_text_with_options,
};
