pub mod text;

pub use text::{
    ExtractOptions, ExtractedPageText, Glyph, GlyphLocation, TextItem, TextMatch, TextOrder,
    analyze_page_text, search_page_text,
};
