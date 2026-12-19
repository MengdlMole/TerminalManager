//! Literal search over terminal cells. Keep only a query-sized window of grid
//! positions, even when one logical line spans the entire scrollback.
use alacritty_terminal::{
    event::EventListener,
    grid::Dimensions,
    index::{Column, Line, Point, Side},
    selection::{Selection, SelectionType},
    term::cell::{Flags, LineLength},
    Term,
};

#[derive(Clone, Copy, Debug)]
pub enum Direction {
    Older,
    Newer,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Matches {
    pub current: usize,
    pub total: usize,
}

#[derive(Clone, Copy)]
struct Hit {
    start: Point,
    end: Point,
    number: usize,
}

// KMP prefix lengths let a partial match continue across a soft wrap without
// allocating or repeatedly concatenating the scrollback.
fn prefixes(pattern: &[char]) -> Vec<usize> {
    let mut table = vec![0; pattern.len()];
    for i in 1..pattern.len() {
        let mut n = table[i - 1];
        while n > 0 && pattern[n] != pattern[i] {
            n = table[n - 1];
        }
        table[i] = n + usize::from(pattern[n] == pattern[i]);
    }
    table
}

pub fn find<T: EventListener>(
    term: &mut Term<T>,
    query: &str,
    direction: Direction,
    resume: bool,
) -> Matches {
    if query.is_empty() {
        return Matches::default();
    }
    let anchor = if resume {
        term.selection
            .as_ref()
            .and_then(|s| s.to_range(term))
            .map(|s| s.start)
    } else {
        None
    };
    let pattern: Vec<_> = query.chars().collect();
    let table = prefixes(&pattern);
    let mut positions = vec![Point::new(Line(0), Column(0)); pattern.len()];
    let (mut next, mut matched, mut total) = (0, 0, 0);
    let mut chosen = None;
    let mut wrapped = None;
    for y in term.topmost_line().0..=term.bottommost_line().0 {
        let row = &term.grid()[Line(y)];
        for (col, cell) in row[..row.line_length()].iter().enumerate() {
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            // Concealed output must not become discoverable through the search UI.
            if cell.flags.contains(Flags::HIDDEN) {
                matched = 0;
                continue;
            }
            let point = Point::new(Line(y), Column(col));
            for c in std::iter::once(cell.c).chain(cell.zerowidth().into_iter().flatten().copied())
            {
                positions[next] = point;
                next += 1;
                if next == pattern.len() {
                    next = 0;
                }
                while matched > 0 && pattern[matched] != c {
                    matched = table[matched - 1];
                }
                if pattern[matched] == c {
                    matched += 1;
                }
                if matched != pattern.len() {
                    continue;
                }
                matched = 0;
                total += 1;
                let hit = Hit {
                    start: positions[next],
                    end: point,
                    number: total,
                };
                match direction {
                    Direction::Older => {
                        wrapped = Some(hit);
                        if anchor.is_none_or(|a| hit.start < a) {
                            chosen = Some(hit);
                        }
                    }
                    Direction::Newer => {
                        wrapped.get_or_insert(hit);
                        if chosen.is_none() && anchor.is_none_or(|a| hit.start > a) {
                            chosen = Some(hit);
                        }
                    }
                }
            }
        }
        if !row[term.last_column()].flags.contains(Flags::WRAPLINE) {
            matched = 0;
        }
    }
    let Some(hit) = chosen.or(wrapped) else {
        if resume {
            term.selection = None;
        }
        return Matches::default();
    };
    term.scroll_to_point(hit.end);
    term.scroll_to_point(hit.start);
    let mut selection = Selection::new(SelectionType::Simple, hit.start, Side::Left);
    selection.update(hit.end, Side::Right);
    term.selection = Some(selection);
    Matches {
        current: hit.number,
        total,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::{
        event::VoidListener,
        term::{test::TermSize, Config},
        vte::ansi::{Processor, StdSyncHandler},
    };
    use Direction::{Newer, Older};

    fn screen(data: &str) -> Term<VoidListener> {
        let mut t = Term::new(Config::default(), &TermSize::new(10, 4), VoidListener);
        Processor::<StdSyncHandler>::new().advance(&mut t, data.as_bytes());
        t
    }

    #[test]
    fn repeated_words_in_one_row_wrap_in_both_directions() {
        let mut t = screen("x x x");
        for (direction, resume, n) in [
            (Older, false, 3),
            (Older, true, 2),
            (Newer, true, 3),
            (Newer, true, 1),
            (Older, true, 3),
            (Newer, false, 1),
        ] {
            let result = find(&mut t, "x", direction, resume);
            assert_eq!(
                result,
                Matches {
                    current: n,
                    total: 3
                }
            );
            let selected = t.selection.as_ref().unwrap().to_range(&t).unwrap();
            assert_eq!(selected.start.column, Column((n - 1) * 2));
            assert_eq!(t.selection_to_string().as_deref(), Some("x"));
        }
    }

    #[test]
    fn matches_across_soft_wraps_without_joining_hard_lines_or_concealed_text() {
        let mut t = screen("123456789中文🚀e\u{301}A\r\nB\x1b[8mprivate\x1b[0mC");
        for query in ["9中文🚀e\u{301}", "文🚀", "中文", "e\u{301}A"] {
            assert_eq!(find(&mut t, query, Older, false).total, 1);
            assert_eq!(t.selection_to_string().as_deref(), Some(query));
        }
        for query in ["AB", "BC", "private", ""] {
            assert_eq!(find(&mut t, query, Older, true).total, 0);
            assert!(t.selection.is_none());
        }
    }

    #[test]
    fn exact_literal_and_prefix_fallback() {
        let mut t = screen("aaab [A].\r\n [a]. ");
        for q in ["aab", " [A].", "[a]."] {
            assert_eq!(find(&mut t, q, Older, false).total, 1);
            assert_eq!(t.selection_to_string().as_deref(), Some(q));
        }
    }

    #[test]
    fn anchor_follows_new_output_and_reveals_history() {
        let mut t = screen("old hit\r\nnew hit\r\n1\r\n2\r\n3\r\n4");
        assert_eq!(find(&mut t, "hit", Older, false).current, 2);
        assert!(t.grid().display_offset() > 0);
        Processor::<StdSyncHandler>::new().advance(&mut t, b"\r\nlast hit");
        assert_eq!(
            find(&mut t, "hit", Older, true),
            Matches {
                current: 1,
                total: 3
            }
        );
        assert_eq!(find(&mut t, "hit", Older, true).current, 3);
        assert_eq!(t.grid().display_offset(), 0);
    }

    #[test]
    #[ignore = "manual release-mode timing for dense scrollback"]
    fn dense_history() {
        let cfg = Config {
            scrolling_history: 10000,
            ..Config::default()
        };
        let mut t = Term::new(cfg, &TermSize::new(100, 30), VoidListener);
        let data = format!("{}hit\r\n", "a".repeat(96)).repeat(10000);
        Processor::<StdSyncHandler>::new().advance(&mut t, data.as_bytes());
        let start = std::time::Instant::now();
        for i in 0..20 {
            let result = find(&mut t, "hit", Older, i != 0);
            assert_eq!(
                result,
                Matches {
                    current: 10000 - i,
                    total: 10000
                }
            );
        }
        eprintln!(
            "mean search time over 10k lines: {:?}",
            start.elapsed() / 20
        );
    }
}
