//! Use the terminal's existing right margin so history never changes PTY size.
use iced::Rectangle;

pub const WIDTH: f32 = 16.;
const MIN_THUMB: f32 = 28.;

pub fn text_bounds(bounds: Rectangle) -> Rectangle {
    Rectangle {
        width: (bounds.width - WIDTH).max(0.),
        ..bounds
    }
}

pub struct Scrollbar {
    pub thumb: Rectangle,
    travel: f32,
    history: usize,
    top: f32,
}

impl Scrollbar {
    pub fn new(bounds: Rectangle, history: usize, visible: usize, offset: usize) -> Option<Self> {
        if history == 0 || bounds.height <= MIN_THUMB {
            return None;
        }
        let height = (bounds.height * visible as f32 / (history + visible) as f32).max(MIN_THUMB);
        let travel = bounds.height - height;
        let thumb = Rectangle {
            x: bounds.x + bounds.width,
            y: bounds.y + travel * (1. - offset.min(history) as f32 / history as f32),
            width: WIDTH,
            height,
        };
        Some(Self {
            thumb,
            travel,
            history,
            top: bounds.y,
        })
    }

    pub fn target(&self, y: f32, grip: f32) -> usize {
        // Store a fraction within the thumb to handle a changing history size.
        let position = (y - self.top - self.thumb.height * grip) / self.travel;
        ((1. - position.clamp(0., 1.)) * self.history as f32).round() as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::GridSize;
    fn bounds() -> Rectangle {
        text_bounds(Rectangle {
            x: 286.,
            y: 77.,
            width: 894.,
            height: 639.,
        })
    }

    #[test]
    fn margin_preserves_pty_columns_and_hides_when_empty() {
        let b = bounds();
        assert_eq!(GridSize::new(b.width, b.height, 14.).cols, 97);
        assert!(Scrollbar::new(b, 0, 30, 0).is_none());
        assert_eq!(
            Scrollbar::new(b, 3000, 30, 0).unwrap().thumb.x,
            b.x + b.width
        );
    }

    #[test]
    fn thumb_tracks_history_and_clamps_drag_outside_window() {
        for history in [1, 10, 3000, 10000] {
            for offset in [0, history / 3, history] {
                let bar = Scrollbar::new(bounds(), history, 30, offset).unwrap();
                assert!(bar.thumb.height >= MIN_THUMB);
                for grip in [0., 0.5, 1.] {
                    let y = bar.thumb.y + bar.thumb.height * grip;
                    assert_eq!(bar.target(y, grip), offset);
                    assert_eq!(bar.target(-100., grip), history);
                    assert_eq!(bar.target(2000., grip), 0);
                }
            }
        }
    }
}
