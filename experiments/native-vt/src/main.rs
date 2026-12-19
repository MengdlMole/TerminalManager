// Same 10-column fixtures as the shipping xterm renderer. Feed fragmented UTF-8
// and a cursor positioning sequence, with no GUI or PTY influencing the result.
use alacritty_terminal::{
    event::EventListener,
    index::{Column, Line},
    term::{test::TermSize, Config, Term},
    vte::ansi,
};

struct Events;
impl EventListener for Events {}

fn main() {
    for sample in include_str!("../../../tests/wrap.txt").lines() {
        let mut term = Term::new(Config::default(), &TermSize::new(10, 8), Events);
        let mut parser: ansi::Processor = ansi::Processor::new();
        for chunk in format!("\x1b[4;1H{sample}").as_bytes().chunks(3) {
            parser.advance(&mut term, chunk);
        }
        let grid = term.grid();
        assert_eq!(grid[Line(4)][Column(0)].c, 'A', "{sample}");
        assert_eq!(grid.cursor.point.column, Column(1));
        assert_eq!(grid.cursor.point.line, Line(4));
        println!("OK {sample}");
    }
}
