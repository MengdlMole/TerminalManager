//! Cache only visible ASCII runs. Terminal columns, including gaps, are authoritative.
use iced::advanced::graphics::text::{
    self as graphics,
    cosmic_text::{Buffer, Metrics, Shaping, Wrap},
    Renderer as _,
};
use iced::{Color, Font, Point, Rectangle, Renderer};
use std::{collections::HashMap, sync::Arc};

#[cfg_attr(test, derive(Debug, PartialEq))]
pub(super) struct Glyph {
    pub position: Point,
    pub width: f32,
    pub color: Color,
    pub font: Font,
    pub c: char,
    pub marks: Option<Box<[char]>>,
}

impl Glyph {
    fn plain(&self, w: f32) -> bool {
        self.width == w
            && self.c.is_ascii_graphic()
            && self.marks.is_none()
            && self.font == Font::MONOSPACE
    }
}

pub(super) fn collect(row: &[Glyph], w: f32, out: &mut String) -> usize {
    out.clear();
    let first = &row[0];
    for (i, g) in row.iter().enumerate() {
        if g.position.y != first.position.y || g.color != first.color || !g.plain(w) {
            return i;
        }
        let column = (g.position.x - first.position.x) / w;
        // Spaces are omitted from the snapshot. Preserve short gaps between words.
        if column.fract() != 0. || column < out.len() as f32 || column > (out.len() + 4) as f32 {
            return i;
        }
        while out.len() < column as usize {
            out.push(' ');
        }
        out.push(g.c);
    }
    row.len()
}

#[derive(Default)]
pub(super) struct Cache {
    metrics: (f32, f32, f32),
    spacing: Option<f32>,
    runs: HashMap<String, Entry>,
}

struct Entry {
    buffer: Option<Arc<Buffer>>,
    used: bool,
}

impl Cache {
    pub fn begin(&mut self, font: f32, w: f32, h: f32) {
        if self.metrics != (font, w, h) {
            *self = Self {
                metrics: (font, w, h),
                ..Self::default()
            };
        }
    }

    fn shape(&mut self, value: &str) -> Option<Arc<Buffer>> {
        let (font, w, h) = self.metrics;
        let mut guard = graphics::font_system().write().unwrap();
        let fs = guard.raw();
        let attrs = graphics::to_attributes(Font::MONOSPACE);
        let mut buffer = Buffer::new_empty(Metrics::new(font, h));
        buffer.set_wrap(fs, Wrap::None);
        let spacing = match self.spacing {
            Some(s) => s,
            None => {
                buffer.set_text(fs, "M", &attrs, Shaping::Basic, None);
                let natural = buffer.layout_runs().next()?.glyphs.first()?.w;
                let s = (w - natural) / font;
                self.spacing = Some(s);
                s
            }
        };
        buffer.set_text(
            fs,
            value,
            &attrs.letter_spacing(spacing),
            Shaping::Basic,
            None,
        );
        let glyphs = buffer.layout_runs().next()?.glyphs;
        // A font substitution or rounding error must never displace later columns.
        if glyphs.len() != value.len()
            || !glyphs.iter().enumerate().all(|(i, g)| {
                g.glyph_id != 0
                    && g.start == i
                    && (g.x - i as f32 * w).abs() < 0.02
                    && (g.w - w).abs() < 0.02
            })
        {
            return None;
        }
        Some(Arc::new(buffer))
    }

    pub fn draw(
        &mut self,
        r: &mut Renderer,
        value: &str,
        first: &Glyph,
        clip_bounds: Rectangle,
    ) -> bool {
        if value.len() < 4 || value.len() > 512 {
            return false;
        }
        let entry = if let Some(e) = self.runs.get_mut(value) {
            e
        } else {
            if self.runs.len() >= 256 {
                return false;
            }
            let buffer = self.shape(value);
            self.runs
                .entry(value.to_owned())
                .or_insert(Entry { buffer, used: true })
        };
        entry.used = true;
        let Some(buffer) = &entry.buffer else {
            return false;
        };
        r.fill_raw(graphics::Raw {
            buffer: Arc::downgrade(buffer),
            position: first.position,
            color: first.color,
            clip_bounds,
        });
        true
    }

    pub fn finish(&mut self) {
        // Raw primitives hold weak references until the frame is presented.
        self.runs.retain(|_, e| std::mem::take(&mut e.used));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(col: usize, c: char) -> Glyph {
        Glyph {
            position: Point::new(0.5 + col as f32 * 9., 21.),
            width: 9.,
            color: Color::WHITE,
            font: Font::MONOSPACE,
            c,
            marks: None,
        }
    }

    #[test]
    fn preserve_columns_and_stop_at_visual_boundaries() {
        let mut text = String::new();
        let mut row = [glyph(0, 'a'), glyph(3, 'b'), glyph(4, 'c')];
        assert_eq!(collect(&row, 9., &mut text), 3);
        assert_eq!(text, "a  bc");
        for boundary in [
            glyph(4, '中'),
            glyph(4, '🚀'),
            Glyph {
                marks: Some(Box::new(['\u{301}'])),
                ..glyph(4, 'e')
            },
            Glyph {
                color: Color::BLACK,
                ..glyph(4, 'c')
            },
            Glyph {
                font: Font::DEFAULT,
                ..glyph(4, 'c')
            },
            Glyph {
                position: Point::new(0.5, 42.),
                ..glyph(0, 'c')
            },
            Glyph {
                width: 18.,
                ..glyph(4, 'c')
            },
        ] {
            row[2] = boundary;
            assert_eq!(collect(&row, 9., &mut text), 2);
            assert_eq!(text, "a  b");
        }
    }

    #[test]
    fn cache_discards_invisible_runs_and_resets_on_zoom() {
        let mut cache = Cache::default();
        cache.begin(14., 9., 21.);
        cache.runs.insert(
            "test".into(),
            Entry {
                buffer: None,
                used: true,
            },
        );
        cache.finish();
        assert_eq!(cache.runs.len(), 1);
        cache.finish();
        assert!(cache.runs.is_empty());
        cache.spacing = Some(0.1);
        cache.begin(15., 10., 22.);
        assert!(cache.spacing.is_none());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn system_monospace_matches_grid_through_right_edge() {
        let mut cache = Cache::default();
        for (font, w, h) in [(14., 9., 21.), (16., 10., 24.)] {
            cache.begin(font, w, h);
            let text = "Wi_0| !?ab".repeat(24);
            let buffer = cache
                .shape(&text)
                .expect("default macOS monospace should batch");
            let run = buffer.layout_runs().next().unwrap();
            assert_eq!(run.glyphs.len(), 240);
            assert!((run.glyphs[239].x - 239. * w).abs() < 0.02);
        }
    }
}
