use alacritty_terminal::{
    grid::Scroll,
    index::{Point as CellPoint, Side},
    selection::{Selection, SelectionType},
    term::TermMode,
};
use iced::{
    advanced::{input_method, mouse},
    keyboard::{key::Named, Key, Modifiers},
    Pixels, Point,
};

#[derive(Clone, Copy)]
pub(super) enum Drag {
    Select,
    Report,
}

#[derive(Default)]
pub(super) struct Pointer {
    pub drag: Option<Drag>,
    pub shift: bool,
    scroll: f32,
    pub last: Option<Point>,
    click: Option<mouse::Click>,
}

impl Pointer {
    pub fn wheel(&mut self, delta: mouse::ScrollDelta, row_height: f32) -> i32 {
        self.scroll += match delta {
            mouse::ScrollDelta::Lines { y, .. } => y * 3.,
            mouse::ScrollDelta::Pixels { y, .. } => y / row_height,
        };
        let n = self.scroll.trunc().clamp(-32., 32.) as i32;
        self.scroll = self.scroll.fract();
        n
    }

    pub fn reports(&self, mode: TermMode) -> bool {
        !self.shift && mode.contains(TermMode::SGR_MOUSE) && mode.intersects(TermMode::MOUSE_MODE)
    }

    pub fn press(
        &mut self,
        mode: TermMode,
        position: Point,
        point: CellPoint,
        side: Side,
    ) -> Option<Selection> {
        if self.reports(mode) {
            self.drag = Some(Drag::Report);
            self.click = None;
            return None;
        }
        // Decide ownership once. Releasing Shift mid-drag must not send an
        // unmatched move or button release to a mouse-aware TUI.
        self.drag = Some(Drag::Select);
        let click = mouse::Click::new(position, mouse::Button::Left, self.click);
        self.click = Some(click);
        Some(select(click.kind(), point, side))
    }
}

fn select(kind: mouse::click::Kind, point: CellPoint, side: Side) -> Selection {
    use mouse::click::Kind;
    let ty = match kind {
        Kind::Single => SelectionType::Simple,
        Kind::Double => SelectionType::Semantic,
        Kind::Triple => SelectionType::Lines,
    };
    Selection::new(ty, point, side)
}

#[derive(Default)]
pub(super) struct Composition {
    pub preedit: Option<input_method::Preedit>,
}

impl Composition {
    pub fn update(&mut self, event: &input_method::Event, font: f32) -> Option<String> {
        self.preedit = None;
        match event {
            input_method::Event::Preedit(s, range) if !s.is_empty() => {
                self.preedit = Some(input_method::Preedit {
                    content: s.clone(),
                    selection: range.clone(),
                    text_size: Some(Pixels(font)),
                });
                None
            }
            input_method::Event::Commit(s) if !s.is_empty() => Some(s.clone()),
            _ => None,
        }
    }

    pub fn handles(&self, modifiers: Modifiers) -> bool {
        self.preedit.is_some() && !modifiers.logo() && !modifiers.control()
    }
}

pub fn history(key: &Key, mods: Modifiers, mode: TermMode) -> Option<Scroll> {
    if mods != Modifiers::SHIFT || mode.contains(TermMode::ALT_SCREEN) {
        return None;
    }
    match key {
        Key::Named(Named::PageUp) => Some(Scroll::PageUp),
        Key::Named(Named::PageDown) => Some(Scroll::PageDown),
        Key::Named(Named::Home) => Some(Scroll::Top),
        Key::Named(Named::End) => Some(Scroll::Bottom),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::{
        event::VoidListener,
        index::{Column, Line},
        term::{test::TermSize, Config},
        vte::ansi::Processor,
        Term,
    };
    use mouse::click::Kind;

    #[test]
    fn word_drag_and_logical_line_copy_across_soft_wrap() {
        let mut term = Term::new(Config::default(), &TermSize::new(10, 4), VoidListener);
        let mut parser = Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new();
        parser.advance(&mut term, "run cargo test\r\n中文 测试".as_bytes());
        let point = CellPoint::new(Line(0), Column(5));
        term.selection = Some(select(Kind::Single, point, Side::Left));
        assert!(term.selection_to_string().is_none());
        term.selection = Some(select(Kind::Double, point, Side::Left));
        assert_eq!(term.selection_to_string().as_deref(), Some("cargo"));
        term.selection
            .as_mut()
            .unwrap()
            .update(CellPoint::new(Line(1), Column(2)), Side::Right);
        assert_eq!(term.selection_to_string().as_deref(), Some("cargo test"));
        term.selection = Some(select(Kind::Triple, point, Side::Left));
        assert_eq!(
            term.selection_to_string().as_deref(),
            Some("run cargo test\n")
        );
        term.selection = Some(select(
            Kind::Double,
            CellPoint::new(Line(2), Column(1)),
            Side::Right,
        ));
        assert_eq!(term.selection_to_string().as_deref(), Some("中文"));
    }

    #[test]
    fn shift_override_lasts_for_whole_drag() {
        let mode = TermMode::SGR_MOUSE | TermMode::MOUSE_DRAG;
        let mut p = Pointer::default();
        let pos = CellPoint::new(Line(0), Column(0));
        assert!(p.press(mode, Point::ORIGIN, pos, Side::Left).is_none());
        p.shift = true;
        assert!(matches!(p.drag, Some(Drag::Report)));
        assert!(p.press(mode, Point::ORIGIN, pos, Side::Left).is_some());
        p.shift = false;
        assert!(matches!(p.drag, Some(Drag::Select)));
    }

    #[test]
    fn composing_clearing_and_committing_are_distinct() {
        use input_method::Event::*;
        let mut ime = Composition::default();
        assert_eq!(ime.update(&Preedit("ni".into(), Some(2..2)), 14.), None);
        assert!(ime.handles(Modifiers::NONE));
        assert!(!ime.handles(Modifiers::CTRL));
        assert_eq!(ime.update(&Preedit(String::new(), None), 14.), None);
        assert!(!ime.handles(Modifiers::NONE));
        assert_eq!(
            ime.update(&Commit("你好".into()), 14.).as_deref(),
            Some("你好")
        );
        assert!(ime.preedit.is_none());
        ime.update(&Preedit("wo".into(), None), 14.);
        assert_eq!(ime.update(&Closed, 14.), None);
        assert!(!ime.handles(Modifiers::NONE));
    }

    #[test]
    fn shift_navigation_respects_full_screen_programs() {
        let key = Key::Named(Named::PageUp);
        assert!(matches!(
            history(&key, Modifiers::SHIFT, TermMode::NONE),
            Some(Scroll::PageUp)
        ));
        assert!(history(&key, Modifiers::NONE, TermMode::NONE).is_none());
        assert!(history(&key, Modifiers::SHIFT, TermMode::ALT_SCREEN).is_none());
        assert_eq!(
            crate::keys::encode(
                &key,
                iced::keyboard::Location::Standard,
                Modifiers::SHIFT,
                None,
                TermMode::ALT_SCREEN
            )
            .as_deref(),
            Some("\x1b[5;2~")
        );
    }
}
