//! Sidebar navigation uses actual widget bounds, including tags and collapsed groups.
use crate::{App, Msg};
use iced::advanced::widget::{
    self,
    operation::{scrollable, Outcome, Scrollable},
    Id, Operation,
};
use iced::{Rectangle, Task, Vector};

pub const LIST: &str = "sidebar-list";
pub const CURRENT: &str = "sidebar-current";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    Running,
    Stopped,
}

impl App {
    pub(super) fn instance(&self, id: &str) -> Option<String> {
        self.starting
            .get(id)
            .map(|p| p.key.clone())
            .or_else(|| self.runs.get(id).map(|r| r.key.clone()))
    }

    pub(super) fn visible(&self, id: &str) -> bool {
        if self.filter == Filter::All {
            return true;
        }
        let running =
            self.starting.contains_key(id) || self.runs.get(id).is_some_and(|r| r.exit.is_none());
        running == (self.filter == Filter::Running)
    }
}

pub fn reveal() -> Task<Msg> {
    widget::operate(Reveal::default())
}

#[derive(Default)]
struct Reveal {
    origin: f32,
    viewport: Option<Rectangle>,
    row: Option<Rectangle>,
}

impl Reveal {
    fn offset(&self) -> Option<f32> {
        let view = self.viewport?;
        let row = self.row?;
        if row.y < view.y {
            Some(row.y)
        } else if row.y + row.height > view.y + view.height {
            Some(row.y + row.height - view.height)
        } else {
            None
        }
    }
}

impl<T: 'static> Operation<T> for Reveal {
    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation<T>)) {
        visit(self);
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        bounds: Rectangle,
        _: Rectangle,
        translation: Vector,
        _: &mut dyn Scrollable,
    ) {
        if id == Some(&Id::new(LIST)) {
            self.origin = bounds.y;
            self.viewport = Some(Rectangle {
                y: translation.y,
                ..bounds
            });
        }
    }

    fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
        if id == Some(&Id::new(CURRENT)) {
            self.row = Some(Rectangle {
                y: bounds.y - self.origin,
                ..bounds
            });
        }
    }

    fn finish(&self) -> Outcome<T> {
        match self.offset() {
            Some(y) => Outcome::Chain(Box::new(scrollable::scroll_to(
                Id::new(LIST),
                scrollable::AbsoluteOffset {
                    x: None,
                    y: Some(y),
                },
            ))),
            None => Outcome::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_scrolls_only_the_clipped_edge_and_accounts_for_the_header() {
        let mut op = Reveal {
            origin: 200.,
            viewport: Some(Rectangle {
                y: 120.,
                height: 180.,
                ..Rectangle::default()
            }),
            ..Reveal::default()
        };
        assert_eq!(op.offset(), None);
        for (y, height, expected) in [
            (300., 40., Some(100.)),
            (320., 55., None),
            (460., 40., None),
            (460., 55., Some(135.)),
        ] {
            Operation::<()>::container(
                &mut op,
                Some(&Id::new(CURRENT)),
                Rectangle {
                    y,
                    height,
                    ..Rectangle::default()
                },
            );
            assert_eq!(op.offset(), expected);
        }
    }

    #[test]
    fn long_sidebar_reveals_the_last_tagged_row_at_minimum_window_size() {
        use crate::{Definition, Workspace, WorkspaceFile};
        use iced::advanced::{layout, renderer::Headless, Layout};
        use iced::{Font, Pixels, Renderer, Size};
        let renderer = iced::futures::executor::block_on(Renderer::new(
            Font::DEFAULT,
            Pixels(16.),
            Some("tiny-skia"),
        ))
        .unwrap();
        let (tx, _rx) = iced::futures::channel::mpsc::unbounded();
        let mut ws = Workspace::default();
        for i in 0..80 {
            let mut def = Definition::new(format!("group {}", i / 10), "~".into());
            def.pinned = i < 2;
            def.tags = vec![format!("tag {i}")];
            ws.activate(&def);
            ws.put(def).unwrap();
        }
        let app = App::new(ws, tx, WorkspaceFile::ReadOnly);
        let mut ui = app.view();
        let mut tree = widget::Tree::new(ui.as_widget());
        let root = ui.as_widget_mut();
        let limits = layout::Limits::new(Size::ZERO, Size::new(780., 490.));
        let node = root.layout(&mut tree, &renderer, &limits);
        let mut apply =
            |op: &mut dyn Operation<()>| root.operate(&mut tree, Layout::new(&node), &renderer, op);
        let mut op = Reveal::default();
        apply(&mut op);
        assert!(op.viewport.unwrap().height > op.row.unwrap().height);
        assert!(op.offset().unwrap() > 1000.);
        let Outcome::Chain(mut scroll) = Operation::<()>::finish(&op) else {
            panic!("missing sidebar scroll")
        };
        apply(scroll.as_mut());
        let mut after = Reveal::default();
        apply(&mut after);
        assert!(after.viewport.unwrap().y > 1000.);
        assert!(
            after.offset().is_none(),
            "{:?} {:?}",
            after.row,
            after.viewport
        );
    }
}
