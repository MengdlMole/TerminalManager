//! Windows terminal font selection. Keep the original grid and text intact.
use iced::{
    advanced::graphics::text::{self as graphics, cosmic_text::fontdb},
    font, Font,
};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Fallback {
    faces: HashMap<Font, Option<fontdb::ID>>,
    glyphs: HashMap<(char, Font), Font>,
}

impl Fallback {
    pub fn resolve(&mut self, c: char, requested: Font) -> Font {
        if c.is_ascii() {
            return requested;
        }
        if let Some(&font) = self.glyphs.get(&(c, requested)) {
            return font;
        }
        // Called after the screen lock is released. Do not scan the font
        // database on each repaint or cache entire lines of terminal output.
        let mut guard = graphics::font_system().write().unwrap();
        let fs = guard.raw();
        let font = choose(c, requested, |candidate| {
            let attrs = graphics::to_attributes(candidate);
            let id = *self.faces.entry(candidate).or_insert_with(|| {
                let id = fs.db().query(&fontdb::Query {
                    families: &[attrs.family],
                    weight: attrs.weight,
                    stretch: attrs.stretch,
                    style: attrs.style,
                })?;
                // A nearest match from fontdb may be filtered out by Cosmic Text.
                let face = fs.db().face(id)?;
                (face.style == attrs.style && face.weight == attrs.weight).then_some(id)
            });
            id.and_then(|id| fs.get_font(id, attrs.weight))
                .is_some_and(|f| f.as_swash().charmap().map(c) != 0)
        });
        if self.glyphs.len() >= 4096 {
            self.glyphs.clear();
        }
        self.glyphs.insert((c, requested), font);
        font
    }
}

fn choose(c: char, requested: Font, mut supports: impl FnMut(Font) -> bool) -> Font {
    let families: &[&str] = if requested.family == font::Family::Name("Segoe UI Emoji")
        || matches!(c, '\u{1f000}'..='\u{1faff}')
    {
        &["Segoe UI Emoji", "Segoe UI Symbol"]
    } else {
        match c {
            '\u{3000}'..='\u{303f}'
            | '\u{3400}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{ff01}'..='\u{ff60}'
            | '\u{20000}'..='\u{323af}' => &[
                "Microsoft YaHei UI",
                "Microsoft YaHei",
                "Microsoft JhengHei UI",
                "SimSun",
                "SimSun-ExtB",
            ],
            '\u{2500}'..='\u{259f}' => &["Consolas", "Segoe UI Symbol"],
            '\u{2000}'..='\u{2bff}' => &["Segoe UI Symbol", "Segoe UI", "Segoe UI Emoji"],
            _ => &[],
        }
    };
    if families.is_empty()
        && requested.style == font::Style::Normal
        && requested.weight == font::Weight::Normal
    {
        return requested;
    }
    let upright = Font {
        style: font::Style::Normal,
        ..requested
    };
    let regular = Font {
        weight: font::Weight::Normal,
        ..upright
    };
    for &name in families {
        let family = font::Family::Name(name);
        for choice in [requested, upright, regular] {
            let candidate = Font { family, ..choice };
            if supports(candidate) {
                return candidate;
            }
        }
    }
    // Leave other scripts to system fallback, allowing upright-only fonts.
    if supports(requested) {
        requested
    } else if supports(upright) {
        upright
    } else {
        regular
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styled_han_preserves_bold_when_italic_is_missing() {
        let requested = Font {
            weight: font::Weight::Bold,
            style: font::Style::Italic,
            ..Font::DEFAULT
        };
        let bold = Font {
            weight: font::Weight::Bold,
            ..Font::with_name("Microsoft YaHei UI")
        };
        assert_eq!(choose('答', requested, |f| f == bold), bold);
        let fallback = Font::with_name("SimSun");
        assert_eq!(choose('答', requested, |f| f == fallback), fallback);
        assert_eq!(choose('答', requested, |_| false), Font::DEFAULT);
    }

    #[test]
    fn common_ai_markers_choose_matching_fonts_and_preserve_variants() {
        for (c, name) in [
            ('✓', "Segoe UI Symbol"),
            ('🚀', "Segoe UI Emoji"),
            ('─', "Consolas"),
            ('，', "Microsoft YaHei UI"),
        ] {
            assert_eq!(choose(c, Font::MONOSPACE, |_| true), Font::with_name(name));
        }
        let emoji = Font::with_name("Segoe UI Emoji");
        assert_eq!(choose('⚠', emoji, |_| true), emoji);
    }

    #[test]
    fn ascii_bypasses_lookup_and_repeated_text_reuses_the_cached_face() {
        let mut resolver = Fallback::default();
        assert_eq!(resolver.resolve('A', Font::MONOSPACE), Font::MONOSPACE);
        assert!(resolver.faces.is_empty() && resolver.glyphs.is_empty());
        let first = resolver.resolve('中', Font::DEFAULT);
        assert_eq!(resolver.resolve('中', Font::DEFAULT), first);
        assert_eq!(resolver.glyphs.len(), 1);
        assert!(!resolver.faces.is_empty());
    }
}
