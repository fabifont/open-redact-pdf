mod cff_encoding;
pub mod text;

pub use text::{
    ExtractOptions, ExtractedPageText, Glyph, GlyphLocation, SearchOptions, TextItem, TextMatch,
    TextOrder, analyze_page_text, search_page_regex, search_page_text,
    search_page_text_with_options,
};
