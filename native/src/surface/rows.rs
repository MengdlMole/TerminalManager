//! Only the active surface retains rows. Iced still receives a complete frame.
use super::{batch, color, engine, GridSize};
use alacritty_terminal::{
    event::EventListener,
    grid::{Dimensions, Indexed},
    index::{Column, Line, Point as CellPoint},
    selection::SelectionRange,
    term::{
        cell::{Cell, Flags},
        RenderableContent, TermDamage,
    },
    vte::ansi::{Color as Ansi, CursorShape},
    Term,
};
use iced::{font, Color, Font, Point, Rectangle};

#[derive(Default)]
pub(super) struct Viewport {
    pub lines: Vec<Row>,
    previous: Option<Layout>,
}

#[derive(PartialEq)]
struct Layout {
    bounds: Rectangle,
    size: GridSize,
    cols: usize,
    offset: usize,
    live: bool,
    selection: Option<SelectionRange>,
}

#[derive(Default)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(super) struct Row {
    pub glyphs: Vec<batch::Glyph>,
    pub quads: Vec<(Rectangle, Color)>,
    dirty: bool,
}

impl Viewport {
    pub fn update<T: EventListener>(
        &mut self,
        term: &mut Term<T>,
        bounds: Rectangle,
        size: GridSize,
        live: bool,
    ) {
        let height = term.screen_lines();
        let resized = self.lines.len() != height;
        self.lines.resize_with(height, Row::default);
        let mut full = resized;
        match term.damage() {
            TermDamage::Full => full = true,
            TermDamage::Partial(changes) => {
                for change in changes {
                    self.lines[change.line].dirty = true;
                }
            }
        }
        let data = term.renderable_content();
        // Selection and widget movement aren't tracked by the VT damage map.
        // During an asynchronous resize the real grid can differ from the layout.
        let layout = Layout {
            bounds,
            size,
            cols: term.columns(),
            offset: data.display_offset,
            live,
            selection: data.selection,
        };
        full |= self.previous.as_ref() != Some(&layout);
        self.previous = Some(layout);
        for (row, line) in self.lines.iter_mut().enumerate() {
            if full || line.dirty {
                let index = Line(row as i32 - data.display_offset as i32);
                line.rebuild(row, &term.grid()[index][..], &data, bounds, size, live);
                line.dirty = false;
            }
        }
        term.reset_damage();
    }
}

impl Row {
    fn rebuild(
        &mut self,
        row: usize,
        cells: &[Cell],
        data: &RenderableContent<'_>,
        b: Rectangle,
        size: GridSize,
        live: bool,
    ) {
        self.glyphs.clear();
        self.quads.clear();
        let w = size.w as f32;
        let h = size.h as f32;
        let resolve = |c: Ansi| {
            let i = match c {
                Ansi::Spec(rgb) => return Color::from_rgb8(rgb.r, rgb.g, rgb.b),
                Ansi::Named(n) => n as usize,
                Ansi::Indexed(n) => n as usize,
            };
            data.colors[i]
                .map(|v| Color::from_rgb8(v.r, v.g, v.b))
                .unwrap_or_else(|| color(engine::palette(i)))
        };
        let default_bg = color(engine::BG);
        let mut paint = |bounds, color| self.quads.push((bounds, color));
        let y = b.y + row as f32 * h;
        let line = Line(row as i32 - data.display_offset as i32);
        for (column, cell) in cells.iter().enumerate() {
            let point = CellPoint::new(line, Column(column));
            let flags = cell.flags;
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let is_cursor =
                data.cursor.point == point && data.cursor.shape != CursorShape::Hidden && live;
            let selected = data.selection.is_some_and(|s| {
                s.contains_cell(
                    &Indexed { point, cell },
                    data.cursor.point,
                    if live {
                        data.cursor.shape
                    } else {
                        CursorShape::Hidden
                    },
                )
            });
            if !selected
                && !is_cursor
                && cell.c == ' '
                && cell.bg == Ansi::Named(alacritty_terminal::vte::ansi::NamedColor::Background)
                && flags.is_empty()
            {
                continue;
            }
            let x = b.x + point.column.0 as f32 * w;
            let width = if flags.contains(Flags::WIDE_CHAR) {
                2. * w
            } else {
                w
            };
            let rect = Rectangle {
                x,
                y,
                width,
                height: h,
            };
            let Some(area) = rect.intersection(&b) else {
                continue;
            };
            let mut fg = resolve(cell.fg);
            let mut bg = resolve(cell.bg);
            if flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg)
            }
            if selected {
                bg = color(0x385671)
            }
            if is_cursor && data.cursor.shape == CursorShape::Block {
                bg = color(engine::MINT);
                fg = default_bg
            }
            if bg != default_bg {
                paint(area, bg)
            }
            if flags.contains(Flags::DIM) {
                fg.a = 0.65
            }
            if flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT) {
                paint(
                    Rectangle {
                        y: y + if flags.contains(Flags::STRIKEOUT) {
                            h * 0.5
                        } else {
                            h - 2.
                        },
                        height: 1.,
                        ..area
                    },
                    fg,
                )
            }
            if is_cursor && data.cursor.shape != CursorShape::Block {
                paint(
                    if data.cursor.shape == CursorShape::Underline {
                        Rectangle {
                            y: y + h - 2.,
                            height: 2.,
                            ..area
                        }
                    } else {
                        Rectangle { width: 2., ..area }
                    },
                    color(engine::MINT),
                )
            }
            if cell.c == ' ' || cell.c == '\t' || flags.contains(Flags::HIDDEN) {
                continue;
            }
            // A monospace fallback may contain an empty glyph for CJK. Let the
            // system resolve wide characters while keeping the grid authoritative.
            let mut font = if flags.contains(Flags::WIDE_CHAR)
                && cell
                    .zerowidth()
                    .is_some_and(|marks| marks.contains(&'\u{fe0f}'))
            {
                Font::with_name(if cfg!(target_os = "macos") {
                    "Apple Color Emoji"
                } else if cfg!(windows) {
                    "Segoe UI Emoji"
                } else {
                    "Noto Color Emoji"
                })
            } else if flags.contains(Flags::WIDE_CHAR) && (cell.c as u32) < 0x1f000 {
                Font::DEFAULT
            } else {
                Font::MONOSPACE
            };
            if flags.contains(Flags::BOLD) {
                font.weight = font::Weight::Bold
            }
            if flags.contains(Flags::ITALIC) {
                font.style = font::Style::Italic
            }
            self.glyphs.push(batch::Glyph {
                position: Point::new(x, y),
                width,
                color: fg,
                font,
                c: cell.c,
                marks: cell.zerowidth().filter(|m| !m.is_empty()).map(Into::into),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::{
        event::VoidListener,
        grid::Scroll,
        index::Side,
        selection::{Selection, SelectionType},
        term::{test::TermSize, Config},
        vte::ansi::Processor,
    };

    fn compare(
        term: &mut Term<VoidListener>,
        cached: &mut Viewport,
        bounds: Rectangle,
        live: bool,
    ) {
        let size = GridSize::new(bounds.width, bounds.height, 14.);
        cached.update(term, bounds, size, live);
        let mut fresh = Viewport::default();
        fresh.update(term, bounds, size, live);
        assert_eq!(cached.lines, fresh.lines);
    }

    #[test]
    fn selecting_trailing_half_of_wide_glyph_paints_and_copies_both_columns() {
        let mut term = Term::new(Config::default(), &TermSize::new(10, 4), VoidListener);
        let mut parser = Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new();
        parser.advance(&mut term, "A中B".as_bytes());
        let mut cached = Viewport::default();
        let bounds = Rectangle::new(Point::ORIGIN, iced::Size::new(90., 84.));
        compare(&mut term, &mut cached, bounds, true);
        let spacer = CellPoint::new(Line(0), Column(2));
        let mut selection = Selection::new(SelectionType::Simple, spacer, Side::Left);
        selection.update(spacer, Side::Right);
        term.selection = Some(selection);
        compare(&mut term, &mut cached, bounds, true);
        assert_eq!(term.selection_to_string().as_deref(), Some("中"));
        let highlight = (
            Rectangle {
                x: 9.,
                y: 0.,
                width: 18.,
                height: 21.,
            },
            color(0x385671),
        );
        assert!(cached.lines[0].quads.contains(&highlight));
        term.selection = None;
        compare(&mut term, &mut cached, bounds, true);
        assert!(!cached.lines[0].quads.contains(&highlight));
    }

    #[test]
    fn incremental_frames_match_full_rebuild() {
        let mut term = Term::new(Config::default(), &TermSize::new(10, 4), VoidListener);
        let mut parser = Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new();
        let mut cached = Viewport::default();
        let mut bounds = Rectangle::new(Point::ORIGIN, iced::Size::new(90., 84.));
        for chunk in [
            "12345678🚀A",
            "\x1b[3;1H中文e\u{301}",
            "\x1b[2;1H\x1b[31;44mtest\x1b[0m",
            "\x1b[?25l",
            "\x1b[1;2H\x1b[K",
            "\x1b[?25h",
            "\x1b[?1049h\x1b[Halt",
            "\x1b[?1049l",
            "\r\nhello\r\nworld\r\nscroll\r\nmore",
            "\x1b[4;3H",
        ] {
            parser.advance(&mut term, chunk.as_bytes());
            compare(&mut term, &mut cached, bounds, true);
        }
        let mut selection = Selection::new(
            SelectionType::Simple,
            CellPoint::new(Line(0), Column(0)),
            Side::Left,
        );
        selection.update(CellPoint::new(Line(1), Column(3)), Side::Right);
        term.selection = Some(selection);
        compare(&mut term, &mut cached, bounds, true);
        term.selection = None;
        compare(&mut term, &mut cached, bounds, true);
        term.scroll_display(Scroll::Top);
        compare(&mut term, &mut cached, bounds, true);
        parser.advance(&mut term, b"\r\nmore");
        compare(&mut term, &mut cached, bounds, true);
        term.scroll_display(Scroll::Bottom);
        bounds.x = 15.;
        bounds.width = 81.;
        compare(&mut term, &mut cached, bounds, true);
        term.resize(TermSize::new(9, 4));
        compare(&mut term, &mut cached, bounds, true);
        compare(&mut term, &mut cached, bounds, false);
    }
}
