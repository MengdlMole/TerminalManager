mod batch;
mod interaction;
mod rows;
mod scrollbar;
#[cfg(any(windows, test))]
mod windows_fonts;
use crate::{
    engine::{self, GridSize, Run},
    Msg,
};
use alacritty_terminal::{
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point as CellPoint, Side},
    term::TermMode,
};
use iced::advanced::text::Renderer as _;
use iced::{
    advanced::{
        input_method, layout, mouse, renderer, text,
        widget::{tree, Tree},
        Clipboard, InputMethod, Layout, Renderer as _, Shell, Widget,
    },
    alignment, window, Color, Event, Length, Pixels, Rectangle, Renderer, Size, Theme,
};
use interaction::{Composition, Drag, Pointer};
use scrollbar::{text_bounds, Scrollbar};
use std::sync::atomic::Ordering;

pub fn color(hex: u32) -> Color {
    Color::from_rgb8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}
fn quad(r: &mut Renderer, bounds: Rectangle, fill: Color) {
    r.fill_quad(
        renderer::Quad {
            bounds,
            ..Default::default()
        },
        fill,
    )
}
pub struct Surface<'a> {
    pub run: &'a Run,
    pub font: f32,
    pub enabled: bool,
}
#[derive(Default)]
struct State {
    rows: std::cell::RefCell<rows::Viewport>,
    #[cfg(windows)]
    fonts: std::cell::RefCell<windows_fonts::Fallback>,
    cache: std::cell::RefCell<batch::Cache>,
    run_id: String,
    pointer: Pointer,
    grip: Option<f32>,
    ime: Composition,
}

impl Widget<Msg, Theme, Renderer> for Surface<'_> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(State {
            run_id: self.run.key.clone(),
            ..State::default()
        })
    }
    fn diff(&self, tree: &mut Tree) {
        // A different PTY may have no pending damage on previously visible rows.
        // Drop the previous view before any draw, even without an input event.
        if tree.state.downcast_ref::<State>().run_id != self.run.key {
            tree.state = self.state();
        }
    }
    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.max())
    }
    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
        _: &Renderer,
    ) -> mouse::Interaction {
        if tree.state.downcast_ref::<State>().grip.is_some() {
            mouse::Interaction::Grabbing
        } else if cursor.is_over(text_bounds(layout.bounds())) {
            mouse::Interaction::Text
        } else if self.enabled
            && cursor.is_over(layout.bounds())
            && self.run.screen.lock().unwrap().term.history_size() > 0
        {
            mouse::Interaction::Grab
        } else {
            mouse::Interaction::default()
        }
    }
    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Msg>,
        _: &Rectangle,
    ) {
        let bounds = text_bounds(layout.bounds());
        let size = GridSize::new(bounds.width, bounds.height, self.font);
        let state = tree.state.downcast_mut::<State>();
        let w = size.w as f32;
        let h = size.h as f32;
        if matches!(event, Event::Window(window::Event::RedrawRequested(_))) {
            if self.run.size != size {
                shell.publish(Msg::Resize(self.run.key.clone(), size))
            }
            if self.enabled && self.run.exit.is_none() {
                let screen = self.run.screen.lock().unwrap();
                let p = screen.term.grid().cursor.point;
                shell.request_input_method(&InputMethod::Enabled {
                    cursor: Rectangle {
                        x: bounds.x + p.column.0 as f32 * w,
                        y: bounds.y + p.line.0 as f32 * h,
                        width: w,
                        height: h,
                    },
                    purpose: input_method::Purpose::Terminal,
                    preedit: state
                        .ime
                        .preedit
                        .as_ref()
                        .map(input_method::Preedit::as_ref),
                });
            } else {
                state.ime.preedit = None;
                if !self.enabled {
                    state.pointer = Pointer::default();
                    state.grip = None;
                }
            }
            return;
        }
        if !self.enabled {
            return;
        }
        match event {
            Event::InputMethod(e) if self.run.exit.is_none() => {
                if let Some(text) = state.ime.update(e, self.font) {
                    shell.publish(Msg::Input(self.run.key.clone(), text))
                }
                shell.capture_event();
                shell.request_redraw();
            }
            Event::Keyboard(
                event @ iced::keyboard::Event::KeyPressed {
                    key,
                    modifiers,
                    repeat,
                    ..
                },
            ) => {
                // Route keypresses with the run that owned the surface when
                // the event arrived, just like IME commits and mouse input.
                shell.capture_event();
                if state.ime.handles(*modifiers) {
                    return;
                }
                let id = self.run.key.clone();
                if crate::keys::is_paste(key, *modifiers) {
                    // Snapshot synchronously so a later Enter cannot overtake the paste.
                    if !repeat && self.run.exit.is_none() {
                        if let Some(text) =
                            clipboard.read(iced::advanced::clipboard::Kind::Standard)
                        {
                            match crate::Paste::new(text) {
                                Ok(Some(paste)) => shell.publish(Msg::Paste(id, paste)),
                                Ok(None) => {}
                                Err(e) => shell.publish(Msg::Error(id, e)),
                            }
                        }
                    }
                    return;
                }
                if *modifiers == iced::keyboard::Modifiers::SHIFT {
                    if let Some(scroll) = interaction::history(key, *modifiers, self.run.mode()) {
                        shell.publish(Msg::Scroll(id, scroll));
                        shell.request_redraw();
                        return;
                    }
                }
                shell.publish(Msg::TerminalKey {
                    key: id,
                    exited: self.run.exit.is_some(),
                    event: event.clone(),
                });
            }
            Event::Keyboard(iced::keyboard::Event::ModifiersChanged(m)) => {
                state.pointer.shift = m.shift()
            }
            Event::Window(window::Event::Unfocused) => {
                state.pointer = Pointer::default();
                state.grip = None;
                state.ime.preedit = None;
            }
            Event::Mouse(e) => {
                let release = matches!(e, mouse::Event::ButtonReleased(mouse::Button::Left));
                if release && state.grip.take().is_some() {
                    shell.capture_event();
                    shell.request_redraw();
                    return;
                }
                let gutter = cursor.is_over(layout.bounds()) && !cursor.is_over(bounds);
                if state.pointer.drag.is_none() && (gutter || state.grip.is_some()) {
                    let Some(pos) = cursor.position() else { return };
                    let screen = self.run.screen.lock().unwrap();
                    let term = &screen.term;
                    let offset = term.grid().display_offset();
                    let Some(bar) =
                        Scrollbar::new(bounds, term.history_size(), term.screen_lines(), offset)
                    else {
                        state.grip = None;
                        return;
                    };
                    match e {
                        mouse::Event::ButtonPressed(mouse::Button::Left)
                            if bar.thumb.contains(pos) =>
                        {
                            state.grip = Some((pos.y - bar.thumb.y) / bar.thumb.height);
                        }
                        mouse::Event::ButtonPressed(mouse::Button::Left) => {
                            let page = if pos.y < bar.thumb.y {
                                Scroll::PageUp
                            } else {
                                Scroll::PageDown
                            };
                            shell.publish(Msg::Scroll(self.run.key.clone(), page));
                        }
                        mouse::Event::CursorMoved { position } => {
                            let Some(grip) = state.grip else {
                                return;
                            };
                            shell.publish(Msg::Seek(
                                self.run.key.clone(),
                                bar.target(position.y, grip),
                            ));
                        }
                        mouse::Event::WheelScrolled { delta } => {
                            let n = state.pointer.wheel(*delta, h);
                            if n != 0 {
                                shell.publish(Msg::Scroll(self.run.key.clone(), Scroll::Delta(n)));
                            }
                        }
                        _ => return,
                    }
                    shell.capture_event();
                    shell.request_redraw();
                    return;
                }
                let pointer = &mut state.pointer;
                if pointer.drag.is_none() && matches!(e, mouse::Event::CursorMoved { .. }) {
                    return;
                }
                let drag = pointer.drag;
                if release {
                    pointer.drag = None;
                }
                let position = if drag.is_some()
                    && (release || matches!(e, mouse::Event::CursorMoved { .. }))
                {
                    cursor.position_from(bounds.position()).or(pointer.last)
                } else {
                    cursor.position_in(bounds)
                };
                let Some(p) = position else {
                    return;
                };
                pointer.last = Some(p);
                let mut screen = self.run.screen.lock().unwrap();
                let term = &mut screen.term;
                let col = ((p.x / w) as usize).min(term.columns() - 1);
                let row = ((p.y / h) as usize).min(term.screen_lines() - 1);
                let point = CellPoint::new(
                    Line(row as i32 - term.grid().display_offset() as i32),
                    Column(col),
                );
                let side = if p.x < (col as f32 + 0.5) * w {
                    Side::Left
                } else {
                    Side::Right
                };
                let mode = if self.run.exit.is_some() {
                    TermMode::NONE
                } else {
                    *term.mode()
                };
                let report = |button: u8, suffix: char| {
                    Msg::Input(
                        self.run.key.clone(),
                        format!("\x1b[<{button};{};{}{suffix}", col + 1, row + 1),
                    )
                };
                match e {
                    mouse::Event::ButtonPressed(mouse::Button::Left) => {
                        if let Some(selection) = pointer.press(mode, p, point, side) {
                            term.selection = Some(selection);
                        } else {
                            shell.publish(report(0, 'M'));
                        }
                    }
                    mouse::Event::CursorMoved { .. } => match drag {
                        Some(Drag::Report)
                            if mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) =>
                        {
                            shell.publish(report(32, 'M'));
                        }
                        Some(Drag::Select) => {
                            if let Some(s) = term.selection.as_mut() {
                                s.update(point, side)
                            }
                        }
                        _ => return,
                    },
                    mouse::Event::ButtonReleased(mouse::Button::Left)
                        if matches!(drag, Some(Drag::Report)) =>
                    {
                        shell.publish(report(0, 'm'))
                    }
                    mouse::Event::WheelScrolled { delta } => {
                        let n = pointer.wheel(*delta, h);
                        if n == 0 {
                            return;
                        }
                        if pointer.reports(mode) {
                            for _ in 0..n.abs() {
                                shell.publish(report(if n > 0 { 64 } else { 65 }, 'M'))
                            }
                        } else if !pointer.shift
                            && mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
                        {
                            let code = if mode.contains(TermMode::APP_CURSOR) {
                                "\x1bO"
                            } else {
                                "\x1b["
                            };
                            shell.publish(Msg::Input(
                                self.run.key.clone(),
                                format!("{code}{}", if n > 0 { 'A' } else { 'B' })
                                    .repeat(n.unsigned_abs() as usize),
                            ))
                        } else {
                            shell.publish(Msg::Scroll(self.run.key.clone(), Scroll::Delta(n)))
                        }
                    }
                    _ => return,
                }
                shell.capture_event();
                shell.request_redraw();
            }
            _ => {}
        }
    }
    fn draw(
        &self,
        tree: &Tree,
        r: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
    ) {
        let b = text_bounds(layout.bounds());
        let mut screen = self.run.screen.lock().unwrap();
        // Acknowledge only output included in this snapshot.
        self.run.activity.dirty.store(false, Ordering::Release);
        #[cfg(feature = "latency-probe")]
        let probe = screen
            .read(1)
            .trim()
            .strip_prefix("TM_PROBE_")
            .and_then(|s| s.parse::<u32>().ok());
        let size = GridSize::new(b.width, b.height, self.font);
        let w = size.w as f32;
        let h = size.h as f32;
        let state = tree.state.downcast_ref::<State>();
        let mut rows = state.rows.borrow_mut();
        rows.update(
            &mut screen.term,
            b,
            size,
            self.enabled && self.run.exit.is_none(),
        );
        let bar = Scrollbar::new(
            b,
            screen.term.history_size(),
            screen.term.screen_lines(),
            screen.term.grid().display_offset(),
        );
        drop(screen);
        if let Some(bar) = bar {
            let hover = state.grip.is_some() || cursor.is_over(bar.thumb);
            let width = if hover { 9. } else { 6. };
            let bounds = Rectangle {
                x: bar.thumb.x + (bar.thumb.width - width) / 2.,
                width,
                ..bar.thumb
            };
            r.fill_quad(
                renderer::Quad {
                    bounds,
                    border: iced::Border::default().rounded(4),
                    ..Default::default()
                },
                color(if hover { 0x83e1bd } else { 0x455365 }),
            );
        }
        for row in &rows.lines {
            for &(bounds, color) in &row.quads {
                quad(r, bounds, color);
            }
        }
        let mut cache = state.cache.borrow_mut();
        cache.begin(self.font, w, h);
        #[cfg(windows)]
        let mut fonts = state.fonts.borrow_mut();
        let mut run = String::new();
        for row in &rows.lines {
            let mut remaining = row.glyphs.as_slice();
            while let Some(first) = remaining.first() {
                let n = batch::collect(remaining, w, &mut run);
                let (group, rest) = remaining.split_at(n.max(1));
                remaining = rest;
                if cache.draw(r, &run, first, b) {
                    continue;
                }
                for glyph in group {
                    let mut content = glyph.c.to_string();
                    if let Some(marks) = &glyph.marks {
                        content.extend(marks.iter().copied());
                    }
                    r.fill_text(
                        text::Text {
                            content,
                            bounds: Size::new(glyph.width, h),
                            size: Pixels(self.font),
                            line_height: text::LineHeight::Absolute(Pixels(h)),
                            #[cfg(windows)]
                            font: fonts.resolve(glyph.c, glyph.font),
                            #[cfg(not(windows))]
                            font: glyph.font,
                            align_x: text::Alignment::Left,
                            align_y: alignment::Vertical::Top,
                            shaping: text::Shaping::Auto,
                            wrapping: text::Wrapping::None,
                        },
                        glyph.position,
                        glyph.color,
                        b,
                    );
                }
            }
        }
        cache.finish();
        #[cfg(feature = "latency-probe")]
        if let Some(seq) = probe {
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap();
            eprintln!("TM_DRAW {seq} {}", timestamp.as_nanos());
        }
    }
}
