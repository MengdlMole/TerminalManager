//! PTY bytes are parsed in the reader thread, never on the UI event loop.
mod emoji;
mod keyboard;
use crate::{model::Definition, pty, Msg, Sender};
use alacritty_terminal::{
    event::{Event, EventListener, WindowSize},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point},
    term::{test::TermSize, Config, Term, TermMode},
    vte::ansi::{self, Rgb},
};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc::{self, SyncSender},
    Arc, Mutex,
};
use std::{thread, time::Instant};

pub const BG: u32 = 0x12161d;
pub const FG: u32 = 0xdce2eb;
pub const MINT: u32 = 0x83e1bd;
pub fn palette(index: usize) -> u32 {
    const COLORS: [u32; 16] = [
        0x202633, 0xf3818c, 0x8fd399, 0xf0cc83, 0x84affb, 0xcaa5ef, 0x73d5dc, 0xd6dee9, 0x747f93,
        0xffa9ad, 0xb3f3b6, 0xfce5aa, 0xb1cbff, 0xe6bdf8, 0xa3edef, 0xf8faff,
    ];
    match index {
        0..16 => COLORS[index],
        16..232 => {
            let n = index as u32 - 16;
            let c = |i: u32| if i == 0 { 0 } else { 55 + i * 40 };
            c(n / 36) << 16 | c(n / 6 % 6) << 8 | c(n % 6)
        }
        232..256 => (8 + (index as u32 - 232) * 10) * 0x010101,
        256 => FG,
        257 => BG,
        258 => MINT,
        259..267 => COLORS[index - 259],
        _ => FG,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridSize {
    pub cols: u16,
    pub rows: u16,
    pub w: u16,
    pub h: u16,
}
impl GridSize {
    pub fn new(width: f32, height: f32, font: f32) -> Self {
        let w = (font * 0.625).ceil() as u16;
        let h = (font * 1.46).ceil() as u16;
        Self {
            cols: ((width / w as f32) as u16).clamp(2, 1000),
            rows: ((height / h as f32) as u16).clamp(1, 500),
            w,
            h,
        }
    }
    fn term(self) -> TermSize {
        TermSize::new(self.cols as usize, self.rows as usize)
    }
}

enum Write {
    Data(String),
    Response(String),
    SyncDeadline,
    Resize(GridSize),
}

// Consume only a contiguous run of resize events. An intervening keystroke
// or protocol reply must be delivered before the next size change.
fn coalesce(mut size: GridSize, rx: &mpsc::Receiver<Write>) -> (GridSize, Option<Write>) {
    while let Ok(next) = rx.try_recv() {
        match next {
            Write::Resize(newer) => size = newer,
            other => return (size, Some(other)),
        }
    }
    (size, None)
}

pub struct Listener {
    input: SyncSender<Write>,
    size: Arc<Mutex<GridSize>>,
    activity: Arc<Activity>,
}

pub struct Activity {
    pub bell: AtomicBool,
    pub dirty: AtomicBool,
    focus_reporting: AtomicBool,
    wake: Sender,
    id: String,
}

impl Activity {
    fn new(wake: Sender, id: String) -> Arc<Self> {
        Arc::new(Self {
            bell: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            focus_reporting: AtomicBool::new(false),
            wake,
            id,
        })
    }

    fn notify(&self, flag: &AtomicBool) {
        if !flag.swap(true, Ordering::AcqRel) {
            let _ = self.wake.unbounded_send(Msg::Changed(self.id.clone()));
        }
    }
}
impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let reply = match event {
            Event::PtyWrite(s) => s,
            Event::ColorRequest(i, f) => {
                let n = palette(i);
                f(Rgb {
                    r: (n >> 16) as u8,
                    g: (n >> 8) as u8,
                    b: n as u8,
                })
            }
            Event::TextAreaSizeRequest(f) => {
                let s = *self.size.lock().unwrap();
                f(WindowSize {
                    num_lines: s.rows,
                    num_cols: s.cols,
                    cell_width: s.w,
                    cell_height: s.h,
                })
            }
            Event::Bell => {
                self.activity.notify(&self.activity.bell);
                return;
            }
            _ => return,
        };
        let _ = self.input.try_send(Write::Response(reply));
    }
}

struct ResizeBuffer {
    target: GridSize,
    // None means we already drained a large repaint on the target grid.
    bytes: Option<Vec<u8>>,
}

pub struct Screen {
    pub term: Term<Listener>,
    parser: ansi::Processor,
    keyboard: keyboard::Keyboard,
    applied: Arc<Mutex<GridSize>>,
    resizing: Option<ResizeBuffer>,
    activity: Arc<Activity>,
}
impl Screen {
    fn feed(&mut self, bytes: &[u8]) {
        if let Some(resize) = &mut self.resizing {
            if let Some(queue) = &mut resize.bytes {
                if queue.len() + bytes.len() <= pty::MAX_PENDING {
                    queue.extend_from_slice(bytes);
                    return;
                }
                // Never block the ConPTY output pipe waiting for ResizePseudoConsole.
                // Under sustained output, switch early rather than grow without bound.
                let target = resize.target;
                let pending = resize.bytes.take().unwrap();
                self.apply_size(target);
                self.advance(&pending);
            }
        }
        self.advance(bytes);
    }

    fn advance(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        const BEGIN: &[u8] = b"\x1b[?2026h";
        let buffered = self.parser.sync_bytes_count();
        let starting = self.deadline().is_none() && bytes.starts_with(BEGIN);
        self.parser.advance(
            &mut emoji::GridInput(&mut self.term, &mut self.keyboard),
            bytes,
        );
        // Only suppress a notification if the entire chunk is still pending.
        // A chunk can end one frame and open another, or include a visible prefix.
        if self.deadline().is_some() {
            let remaining = self.parser.sync_bytes_count();
            if remaining == buffered + bytes.len()
                || (starting && remaining == bytes.len() - BEGIN.len())
            {
                return;
            }
        }
        self.publish_output();
    }

    fn publish_output(&self) {
        // Publish the last parsed mode even when the unread marker was already
        // set. Listing terminals must not acquire each parser's screen lock.
        let enabled = self.term.mode().contains(TermMode::FOCUS_IN_OUT);
        if self.activity.focus_reporting.load(Ordering::Relaxed) != enabled {
            self.activity
                .focus_reporting
                .store(enabled, Ordering::Release);
        }
        self.activity.notify(&self.activity.dirty);
    }

    fn flush_sync(&mut self) {
        let pending = self.parser.sync_bytes_count();
        self.parser
            .stop_sync(&mut emoji::GridInput(&mut self.term, &mut self.keyboard));
        if pending > 0 {
            self.publish_output();
        }
    }
    fn apply_size(&mut self, size: GridSize) {
        // VTE buffers raw bytes during DEC mode 2026. End that batch before
        // changing geometry so old cursor moves, wraps and queries use the old
        // grid. Size queries re-lock applied, so never hold it across stop_sync.
        if self.deadline().is_some() && *self.applied.lock().unwrap() != size {
            self.flush_sync();
        }
        self.term.resize(size.term());
        *self.applied.lock().unwrap() = size;
    }
    fn complete_resize(&mut self, size: GridSize) {
        let pending = self.resizing.take();
        self.apply_size(size);
        if let Some(bytes) = pending.and_then(|r| r.bytes) {
            self.advance(&bytes);
        }
    }
    fn deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }
    fn expire(&mut self, now: Instant) -> bool {
        if self.deadline().is_some_and(|d| d <= now) {
            self.flush_sync();
            true
        } else {
            false
        }
    }
    pub fn read(&self, lines: i32) -> String {
        let end = self.term.grid().cursor.point.line;
        let start = Line((end.0 - lines.clamp(1, 1000) + 1).max(self.term.topmost_line().0));
        self.term.bounds_to_string(
            Point::new(start, Column(0)),
            Point::new(end, self.term.last_column()),
        )
    }
}
fn resize_pty(
    screen: &Mutex<Screen>,
    size: GridSize,
    resize: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let previous = {
        let mut screen = screen.lock().unwrap();
        let previous = *screen.applied.lock().unwrap();
        if previous.cols == size.cols && previous.rows == size.rows {
            // A font change can affect pixel reports without changing PTY geometry.
            screen.apply_size(size);
            return Ok(());
        }
        screen.resizing = Some(ResizeBuffer {
            target: size,
            bytes: Some(Vec::new()),
        });
        previous
    };
    // A repaint can arrive before the OS call returns. Keep draining the pipe,
    // but don't interpret those bytes with the stale cursor and column count.
    let result = resize();
    let mut screen = screen.lock().unwrap();
    if screen.resizing.is_some() {
        screen.complete_resize(if result.is_ok() { size } else { previous });
    }
    result
}

pub struct Run {
    pub screen: Arc<Mutex<Screen>>,
    pub pid: Option<u32>,
    pub key: String,
    pub exit: Option<u32>,
    pub activity: Arc<Activity>,
    pub size: GridSize,
    pub resize_error: Option<String>,
    input: SyncSender<Write>,
    queued_bytes: Arc<AtomicUsize>,
    applied: Arc<Mutex<GridSize>>,
    sessions: Arc<pty::Terminals>,
}
impl Drop for Run {
    fn drop(&mut self) {
        self.sessions.close(&self.key);
    }
}
impl Run {
    #[cfg(test)]
    pub fn start(
        d: &Definition,
        size: GridSize,
        history: usize,
        sessions: Arc<pty::Terminals>,
        wake: Sender,
    ) -> Result<Self, String> {
        Self::launch(
            d,
            size,
            history,
            sessions,
            wake,
            uuid::Uuid::new_v4().to_string(),
        )
    }
    pub fn launch(
        d: &Definition,
        size: GridSize,
        history: usize,
        sessions: Arc<pty::Terminals>,
        wake: Sender,
        key: String,
    ) -> Result<Self, String> {
        let (input, rx) = mpsc::sync_channel(1024);
        let activity = Activity::new(wake.clone(), key.clone());
        let applied = Arc::new(Mutex::new(size));
        let listener = Listener {
            input: input.clone(),
            size: applied.clone(),
            activity: activity.clone(),
        };
        let term = Term::new(
            Config {
                scrolling_history: history,
                ..Default::default()
            },
            &size.term(),
            listener,
        );
        let screen = Arc::new(Mutex::new(Screen {
            term,
            parser: ansi::Processor::new(),
            keyboard: keyboard::Keyboard::new(input.clone()),
            applied: applied.clone(),
            resizing: None,
            activity: activity.clone(),
        }));
        let display = Arc::downgrade(&screen);
        let table = Arc::downgrade(&sessions);
        let (read_key, exit_key) = (key.clone(), key.clone());
        let clock = input.clone();
        let result = sessions.spawn(
            pty::SpawnOptions {
                id: key.clone(),
                logical_id: d.id.clone(),
                cwd: d.cwd.clone(),
                shell: d.shell.clone(),
                cols: size.cols,
                rows: size.rows,
            },
            move |bytes| {
                let Some(screen) = display.upgrade() else {
                    return Ok(());
                };
                {
                    let mut screen = screen.lock().unwrap();
                    let waiting = screen.deadline().is_some();
                    screen.feed(&bytes);
                    // Wake only on a transition. When an app never terminates a
                    // synchronized update, the writer flushes it at the VT deadline.
                    if !waiting && screen.deadline().is_some() {
                        let _ = clock.try_send(Write::SyncDeadline);
                    }
                }
                if let Some(s) = table.upgrade() {
                    s.get(&read_key)?.flow.ack(bytes.len())
                }
                Ok(())
            },
            {
                let signal = wake.clone();
                let unblock = input.clone();
                move |code, error| {
                    // A retained screen owns a sender even after EOF. Wake the
                    // writer so it can observe session.exited and release its handle.
                    let _ = unblock.try_send(Write::SyncDeadline);
                    let _ = signal.unbounded_send(Msg::Exited(exit_key.clone(), code, error));
                }
            },
        )?;
        let session = sessions.get(&key)?;
        let mut deferred = None;
        let live = Arc::downgrade(&screen);
        let queued_bytes = Arc::new(AtomicUsize::new(0));
        let outstanding = queued_bytes.clone();
        let worker_id = key.clone();
        let worker = thread::Builder::new()
            .name("pty-input".into())
            .spawn(move || loop {
                if session.exited.load(Ordering::Acquire) || live.strong_count() == 0 {
                    break;
                }
                // Check expiry even when input keeps the queue continuously ready.
                let deadline = live.upgrade().and_then(|s| {
                    let mut screen = s.lock().unwrap();
                    if screen.deadline().is_some() {
                        screen.expire(Instant::now());
                    }
                    screen.deadline()
                });
                let cmd = if let Some(next) = deferred.take() {
                    next
                } else if let Some(when) = deadline {
                    match rx.recv_timeout(when.saturating_duration_since(Instant::now())) {
                        Ok(cmd) => cmd,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    }
                } else if let Ok(cmd) = rx.recv() {
                    cmd
                } else {
                    break;
                };
                let result = match cmd {
                    Write::SyncDeadline => continue,
                    Write::Response(data) => session.write(data.as_bytes()),
                    Write::Data(data) => {
                        let result = session.write(data.as_bytes());
                        outstanding.fetch_sub(data.len(), Ordering::Relaxed);
                        result
                    }
                    Write::Resize(size) => {
                        let (size, next) = coalesce(size, &rx);
                        deferred = next;
                        let Some(display) = live.upgrade() else {
                            break;
                        };
                        let result =
                            resize_pty(&display, size, || session.resize(size.cols, size.rows));
                        let _ = wake.unbounded_send(Msg::Resized(worker_id.clone(), size, result));
                        continue;
                    }
                };
                if let Err(e) = result {
                    let _ = wake.unbounded_send(Msg::Error(worker_id.clone(), e));
                }
            });
        if let Err(e) = worker {
            sessions.close(&key);
            return Err(e.to_string());
        }
        Ok(Self {
            screen,
            pid: result.pid,
            key,
            exit: None,
            activity,
            size,
            resize_error: None,
            input,
            queued_bytes,
            applied,
            sessions,
        })
    }
    pub fn resize(&mut self, size: GridSize) -> Result<(), String> {
        if self.size == size && self.resize_error.is_none() {
            return Ok(());
        }
        if self.exit.is_some() {
            self.screen.lock().unwrap().apply_size(size);
        } else {
            self.input
                .try_send(Write::Resize(size))
                .map_err(|_| "尺寸更新队列已满或终端已结束".to_string())?;
        }
        self.resize_error = None;
        self.size = size;
        Ok(())
    }
    pub fn applied_size(&self) -> GridSize {
        *self.applied.lock().unwrap()
    }

    pub fn finish(&mut self, code: u32) {
        self.exit = Some(code);
        self.resize_error = None;
        self.pid = None;
        self.sessions.close(&self.key);
        // A process can exit between the start and end of a synchronized
        // screen update. Keep its final output readable without a live worker.
        let mut screen = self.screen.lock().unwrap();
        screen.complete_resize(self.size);
        if let Some(deadline) = screen.deadline() {
            screen.expire(deadline);
        }
    }

    pub fn focus_reporting(&self) -> bool {
        self.exit.is_none() && self.activity.focus_reporting.load(Ordering::Acquire)
    }

    pub fn report_focus(&self, focused: bool) {
        if self.exit.is_some() || !self.mode().contains(TermMode::FOCUS_IN_OUT) {
            return;
        }
        // Protocol traffic must not clear the selection or scroll to bottom.
        let report = if focused { "\x1b[I" } else { "\x1b[O" };
        let _ = self.input.try_send(Write::Response(report.into()));
    }

    pub fn send(&self, data: String) -> Result<(), String> {
        if self.exit.is_some() {
            return Err("终端已退出".into());
        }
        if data.len() > 1024 * 1024 {
            return Err("单次输入不能超过 1 MiB".into());
        }
        let bytes = data.len();
        if self.queued_bytes.fetch_add(bytes, Ordering::Relaxed) + bytes > 2 * 1024 * 1024
            || self.input.try_send(Write::Data(data)).is_err()
        {
            self.queued_bytes.fetch_sub(bytes, Ordering::Relaxed);
            return Err("终端输入队列已满或已关闭".into());
        }
        let mut screen = self.screen.lock().unwrap();
        screen.term.selection = None;
        if screen.term.grid().display_offset() != 0 {
            screen.term.scroll_display(Scroll::Bottom)
        }
        Ok(())
    }
    pub fn mode(&self) -> TermMode {
        let screen = self.screen.lock().unwrap();
        screen.keyboard.mode(*screen.term.mode())
    }
    pub fn bracketed_paste(&self) -> bool {
        self.mode().contains(TermMode::BRACKETED_PASTE)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resize_cannot_overtake_input_or_protocol_replies() {
        let (tx, rx) = mpsc::sync_channel(8);
        let first = GridSize::new(900., 500., 14.);
        let second = GridSize { cols: 80, ..first };
        let third = GridSize { cols: 120, ..first };
        tx.send(Write::Resize(second)).unwrap();
        tx.send(Write::Data("key".into())).unwrap();
        tx.send(Write::Resize(third)).unwrap();
        tx.send(Write::Response("reply".into())).unwrap();
        let (size, next) = coalesce(first, &rx);
        assert_eq!(size, second);
        assert!(matches!(next,Some(Write::Data(s)) if s=="key"));
        let (size, next) = coalesce(second, &rx);
        assert_eq!(size, third);
        assert!(matches!(next,Some(Write::Response(s)) if s=="reply"));
    }

    #[cfg(unix)]
    #[test]
    fn shell_exit_releases_writer_and_session_but_keeps_final_screen() {
        let (tx, mut rx) = iced::futures::channel::mpsc::unbounded();
        let sessions = Arc::new(pty::Terminals::default());
        let mut d = Definition::new(String::new(), "~".into());
        d.shell = "/bin/sh".into();
        let mut run = Run::start(
            &d,
            GridSize::new(810., 600., 14.),
            500,
            sessions.clone(),
            tx,
        )
        .unwrap();
        run.send("printf '\\033[?2026hfinal_%s' marker; exit 7\r".into())
            .unwrap();
        let limit = Instant::now() + std::time::Duration::from_secs(5);
        while Instant::now() < limit {
            if let Ok(Msg::Exited(id, code, error)) = rx.try_recv() {
                assert_eq!(id, run.key);
                assert_eq!(code, 7);
                assert!(error.is_none());
                run.finish(code);
                break;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(run.exit, Some(7));
        assert!(run.pid.is_none() && sessions.get(&run.key).is_err());
        assert!(run.screen.lock().unwrap().read(8).contains("final_marker"));
        while Instant::now() < limit {
            if matches!(
                run.input.try_send(Write::SyncDeadline),
                Err(mpsc::TrySendError::Disconnected(_))
            ) {
                return;
            }
            thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("writer still connected after EOF")
    }

    fn screen() -> (Screen, mpsc::Receiver<Write>) {
        let (wake, _) = iced::futures::channel::mpsc::unbounded();
        screen_with_wake(wake)
    }

    fn screen_with_wake(wake: Sender) -> (Screen, mpsc::Receiver<Write>) {
        let (input, rx) = mpsc::sync_channel(16);
        let size = GridSize {
            cols: 10,
            rows: 8,
            w: 9,
            h: 21,
        };
        let applied = Arc::new(Mutex::new(size));
        let activity = Activity::new(wake, "test".into());
        let listener = Listener {
            input: input.clone(),
            activity: activity.clone(),
            size: applied.clone(),
        };
        (
            Screen {
                term: Term::new(Config::default(), &size.term(), listener),
                parser: ansi::Processor::new(),
                keyboard: keyboard::Keyboard::new(input.clone()),
                applied,
                activity,
                resizing: None,
            },
            rx,
        )
    }
    #[test]
    fn resize_and_immediate_repaint_use_one_grid_for_wrap_and_replies() {
        let (display, rx) = screen();
        let display = Mutex::new(display);
        let previous = GridSize {
            cols: 10,
            rows: 8,
            w: 9,
            h: 21,
        };
        let target = GridSize {
            cols: 8,
            rows: 6,
            ..previous
        };
        resize_pty(&display, target, || {
            // A TUI can repaint before resize returns. Its row 4 is now 8 cells wide.
            for part in "\x1b[4;1H1234中文A\x1b[6n\x1b[18t\x1b[14t"
                .as_bytes()
                .chunks(3)
            {
                display.lock().unwrap().feed(part);
            }
            Ok(())
        })
        .unwrap();
        let response = || match rx.try_recv().unwrap() {
            Write::Response(s) => s,
            _ => panic!("unexpected response"),
        };
        assert_eq!(response(), "\x1b[5;2R");
        assert_eq!(response(), "\x1b[8;6;8t");
        assert_eq!(response(), "\x1b[4;126;72t");
        assert_eq!(
            display.lock().unwrap().term.grid()[Line(4)][Column(0)].c,
            'A'
        );
    }

    #[test]
    fn synchronized_repaint_queries_use_the_grid_at_arrival() {
        let (mut screen, rx) = screen();
        let target = GridSize {
            cols: 8,
            ..*screen.applied.lock().unwrap()
        };
        // The same content fits on row 4 before the resize, but wraps after it.
        screen.feed("\x1b[?2026h\x1b[4;1H1234中文A\x1b[6n\x1b[18t".as_bytes());
        assert!(rx.try_recv().is_err());
        let display = Mutex::new(screen);
        resize_pty(&display, target, || {
            display
                .lock()
                .unwrap()
                .feed("\x1b[4;1H1234中文B\x1b[6n\x1b[18t\x1b[?2026l".as_bytes());
            Ok(())
        })
        .unwrap();
        for expected in ["\x1b[4;10R", "\x1b[8;8;10t", "\x1b[5;2R", "\x1b[8;8;8t"] {
            let Write::Response(actual) = rx.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(actual, expected);
        }
        let screen = display.lock().unwrap();
        assert_eq!(screen.term.grid()[Line(4)][Column(0)].c, 'B');
        assert!(screen.deadline().is_none());
    }

    #[test]
    fn widening_cannot_move_a_synchronized_alternate_screen_row_up() {
        let (mut s, rx) = screen();
        let wide = *s.applied.lock().unwrap();
        s.apply_size(GridSize { cols: 8, ..wide });
        s.feed(b"\x1b[?1049h\x1b[?2026h");
        for part in "\x1b[4;1H1234中文A\x1b[6n".as_bytes().chunks(1) {
            s.feed(part);
        }
        let display = Mutex::new(s);
        resize_pty(&display, wide, || Ok(())).unwrap();
        let mut screen = display.lock().unwrap();
        screen.feed(b"\x1b[?2026l");
        let grid = screen.term.grid();
        assert_eq!(grid[Line(4)][Column(0)].c, 'A');
        assert_eq!(grid[Line(3)][Column(8)].c, ' ');
        assert!(matches!(rx.try_recv(), Ok(Write::Response(s)) if s=="\x1b[5;2R"));
    }

    #[test]
    fn failed_resize_does_not_break_a_synchronized_frame() {
        let (mut s, rx) = screen();
        let old = *s.applied.lock().unwrap();
        s.feed(b"\x1b[?2026hbefore\x1b[18t");
        let deadline = s.deadline().unwrap();
        let display = Mutex::new(s);
        let result = resize_pty(&display, GridSize { cols: 8, ..old }, || {
            display.lock().unwrap().feed(b"after");
            Err("failed".into())
        });
        assert!(result.is_err());
        let mut s = display.lock().unwrap();
        assert_eq!(s.deadline(), Some(deadline));
        assert!(rx.try_recv().is_err());
        assert!(s.expire(deadline));
        assert_eq!(s.read(2), "beforeafter");
        assert!(matches!(rx.try_recv(), Ok(Write::Response(s)) if s=="\x1b[8;8;10t"));
    }

    #[test]
    fn sync_resize_preserves_partial_utf8_and_next_frame_deadline() {
        let (mut s, rx) = screen();
        let old = *s.applied.lock().unwrap();
        s.feed(b"\x1b[?2026h\x1b[14t\xe4\xb8");
        let display = Mutex::new(s);
        resize_pty(&display, GridSize { w: 12, ..old }, || panic!("pixel only")).unwrap();
        let mut s = display.lock().unwrap();
        s.feed(b"\xad\x1b[?2026l\x1b[?2026hB\x1b[14t");
        assert_eq!(s.read(1), "中");
        assert!(matches!(rx.try_recv(),Ok(Write::Response(s)) if s=="\x1b[4;168;90t"));
        assert!(rx.try_recv().is_err());
        let deadline = s.deadline().unwrap();
        assert!(s.expire(deadline));
        assert_eq!(s.read(1), "中B");
        assert!(matches!(rx.try_recv(),Ok(Write::Response(s)) if s=="\x1b[4;168;120t"));
    }

    #[test]
    fn failed_resize_preserves_old_width_and_drains_split_utf8_once() {
        let (display, rx) = screen();
        let display = Mutex::new(display);
        let target = GridSize {
            cols: 8,
            rows: 6,
            w: 10,
            h: 24,
        };
        let bytes = "12345678中A\x1b[6n\x1b[14t".as_bytes();
        display.lock().unwrap().feed(&bytes[..9]);
        let result = resize_pty(&display, target, || {
            display.lock().unwrap().feed(&bytes[9..]);
            assert!(rx.try_recv().is_err());
            Err("resize failed".into())
        });
        assert!(result.is_err());
        let display = display.lock().unwrap();
        assert_eq!(display.term.columns(), 10);
        assert_eq!(display.read(2), "12345678中A");
        assert!(matches!(rx.try_recv(),Ok(Write::Response(s)) if s=="\x1b[2;2R"));
        assert!(matches!(rx.try_recv(),Ok(Write::Response(s)) if s=="\x1b[4;168;90t"));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn huge_resize_repaint_does_not_block_or_duplicate_output() {
        let (display, rx) = screen();
        let display = Mutex::new(display);
        let target = GridSize {
            cols: 8,
            rows: 6,
            w: 10,
            h: 24,
        };
        resize_pty(&display, target, || {
            let mut s = display.lock().unwrap();
            s.feed(&vec![0; pty::MAX_PENDING - 4]);
            s.feed(b"1234");
            s.feed(b"5678A\x1b[6n");
            assert!(s.resizing.as_ref().unwrap().bytes.is_none());
            s.feed(b"B");
            Ok(())
        })
        .unwrap();
        assert_eq!(display.lock().unwrap().read(2), "12345678AB");
        assert!(matches!(rx.try_recv(),Ok(Write::Response(s)) if s=="\x1b[2;2R"));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn pixel_only_change_updates_queries_without_resizing_pty() {
        let (display, rx) = screen();
        let display = Mutex::new(display);
        let target = GridSize {
            cols: 10,
            rows: 8,
            w: 12,
            h: 25,
        };
        resize_pty(&display, target, || panic!("unnecessary resize")).unwrap();
        display.lock().unwrap().feed(b"\x1b[14t");
        assert!(matches!(rx.try_recv(),Ok(Write::Response(s)) if s=="\x1b[4;200;120t"));
    }

    #[test]
    fn fixed_width_emoji_wrap_and_cursor_reply() {
        let mut errors = Vec::new();
        for emoji in include_str!("../tests/emoji.txt").lines() {
            let (mut s, rx) = screen();
            let text = format!("12345678{emoji}A");
            for chunk in format!("\x1b[4;1H{text}\x1b[6n").as_bytes().chunks(1) {
                s.feed(chunk);
            }
            let Write::Response(reply) = rx.try_recv().unwrap() else {
                panic!()
            };
            if reply != "\x1b[5;2R"
                || s.term.grid()[Line(4)][Column(0)].c != 'A'
                || s.read(2) != text
            {
                errors.push((emoji, reply, s.read(2)));
            }
        }
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn emoji_at_last_column_wraps_as_a_unit_and_keeps_selection() {
        for emoji in include_str!("../tests/emoji.txt").lines() {
            let (mut s, _) = screen();
            let text = format!("123456789{emoji}A");
            for part in format!("\x1b[8;1H{text}").as_bytes().chunks(2) {
                s.feed(part);
            }
            assert_eq!(s.read(2), text);
            assert_eq!(
                s.term.grid().cursor.point,
                Point::new(Line(7), Column(3)),
                "{emoji}"
            );
            let hits =
                crate::search::find(&mut s.term, emoji, crate::search::Direction::Older, false);
            assert_eq!(hits.total, 1);
            assert_eq!(s.term.selection_to_string().as_deref(), Some(emoji));
        }
    }

    #[test]
    fn emoji_during_sync_timeout_and_overwrite() {
        let (mut s, _) = screen();
        s.feed("\x1b[?2026h\x1b[32m👩‍💻\x1b[0m👍🏽B".as_bytes());
        assert!(s.expire(s.deadline().unwrap()));
        assert_eq!(s.read(1), "👩‍💻👍🏽B");
        assert_eq!(s.term.grid().cursor.point.column, Column(5));
        s.feed(b"\rABCD");
        assert_eq!(s.read(1), "ABCDB");
        s.feed("\r\x1b[K❤A⚠B中文".as_bytes());
        assert_eq!(s.term.grid().cursor.point.column, Column(8));
    }

    #[test]
    fn mixed_emoji_reflow_without_losing_text_or_color() {
        use alacritty_terminal::vte::ansi::{Color, NamedColor};
        let (mut s, _) = screen();
        let text = "1234⚠️👩🏽‍💻❤️A";
        s.feed(format!("\x1b[31m{text}\x1b[0m").as_bytes());
        assert_eq!(
            s.term.grid()[Line(0)][Column(4)].fg,
            Color::Named(NamedColor::Red)
        );
        for cols in [7, 12, 10] {
            s.apply_size(GridSize {
                cols,
                rows: 8,
                w: 9,
                h: 21,
            });
            let hits =
                crate::search::find(&mut s.term, text, crate::search::Direction::Older, false);
            assert_eq!(hits.total, 1, "{cols} columns");
            assert_eq!(s.term.selection_to_string().as_deref(), Some(text));
        }
    }

    #[test]
    fn fragmented_text_matches_wrap_fixtures() {
        for sample in include_str!("../../tests/wrap.txt").lines() {
            let (mut screen, _) = screen();
            for chunk in format!("\x1b[4;1H{sample}").as_bytes().chunks(3) {
                screen.feed(chunk)
            }
            assert_eq!(screen.term.grid()[Line(4)][Column(0)].c, 'A');
            assert_eq!(
                screen.term.grid().cursor.point,
                Point::new(Line(4), Column(1))
            );
        }
    }
    #[test]
    fn cursor_reply_and_fullscreen_restore() {
        let (mut screen, rx) = screen();
        screen.feed(b"abc\x1b[6");
        screen.feed(b"n\x1b[?1049h\x1b[Halt\x1b[?2004h");
        assert!(matches!(rx.try_recv(),Ok(Write::Response(s)) if s=="\x1b[1;4R"));
        assert!(screen
            .term
            .mode()
            .contains(TermMode::ALT_SCREEN | TermMode::BRACKETED_PASTE));
        assert_eq!(screen.read(1), "alt");
        screen.feed(b"\x1b[?1049l");
        assert_eq!(screen.read(1), "abc");
    }
    #[test]
    fn sync_fragments_only_notify_on_commit_even_with_adjacent_frames() {
        let (wake, mut events) = iced::futures::channel::mpsc::unbounded();
        let (mut s, _) = screen_with_wake(wake);
        s.feed(b"\x1b[?2026hA");
        for byte in "中文\x1b[?2026".as_bytes().chunks(1) {
            s.feed(byte);
        }
        assert!(events.try_recv().is_err());
        assert!(!s.activity.dirty.load(Ordering::Acquire));
        s.feed(b"l\x1b[?2026hB");
        assert_eq!(s.read(1), "A中文");
        assert!(matches!(events.try_recv(), Ok(Msg::Changed(id)) if id=="test"));
        s.activity.dirty.store(false, Ordering::Release);
        s.feed(b"C");
        assert!(events.try_recv().is_err());
        s.feed(b"\x1b[?2026l");
        assert_eq!(s.read(1), "A中文BC");
        assert!(matches!(events.try_recv(), Ok(Msg::Changed(_))));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn sync_timeouts_coalesce_until_draw_but_bells_still_notify() {
        let (wake, mut events) = iced::futures::channel::mpsc::unbounded();
        let (mut s, _) = screen_with_wake(wake);
        for _ in 0..100 {
            s.feed(b"\x1b[?2026h\rprogress");
            assert!(s.expire(s.deadline().unwrap()));
        }
        assert_eq!(s.read(1), "progress");
        assert!(matches!(events.try_recv(), Ok(Msg::Changed(_))));
        assert!(events.try_recv().is_err());
        s.feed(b"\x07\x07");
        assert!(s.activity.bell.load(Ordering::Relaxed));
        assert!(matches!(events.try_recv(), Ok(Msg::Changed(_))));
        assert!(events.try_recv().is_err());
        s.activity.dirty.store(false, Ordering::Release);
        s.feed(b"\x1b[?2026h!");
        assert!(events.try_recv().is_err());
        assert!(s.expire(s.deadline().unwrap()));
        assert!(matches!(events.try_recv(), Ok(Msg::Changed(_))));
        assert_eq!(s.read(1), "progress!");
    }

    #[test]
    fn sync_visible_prefix_and_resize_flush_each_wake_the_view() {
        let (wake, mut events) = iced::futures::channel::mpsc::unbounded();
        let (mut s, _) = screen_with_wake(wake);
        s.feed(b"X\x1b[?2026hY");
        assert_eq!(s.read(1), "X");
        assert!(matches!(events.try_recv(), Ok(Msg::Changed(_))));
        s.activity.dirty.store(false, Ordering::Release);
        let old = *s.applied.lock().unwrap();
        s.apply_size(GridSize { cols: 9, ..old });
        assert_eq!(s.read(1), "XY");
        assert!(matches!(events.try_recv(), Ok(Msg::Changed(_))));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn keyboard_negotiation_is_per_run_and_per_screen() {
        let (mut s, rx) = screen();
        let (other, _) = screen();
        for (seq, expected) in [
            ("", 0),
            ("\x1b[>31u", 1),
            ("\x1b[?1049h", 0),
            ("\x1b[=1;2u", 1),
            ("\x1b[>0u", 0),
            ("\x1b[<u", 1),
            ("\x1b[=1;3u", 0),
            ("\x1b[?1049l", 1),
            ("\x1b[<u", 0),
            ("\x1b[=30u", 0),
            ("\x1b[>1u\x1bc", 0),
        ] {
            for byte in format!("{seq}\x1b[?u").as_bytes().chunks(1) {
                s.feed(byte);
            }
            let Write::Response(reply) = rx.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(reply, format!("\x1b[?{expected}u"), "{seq:?}");
            assert_eq!(
                s.keyboard
                    .mode(*s.term.mode())
                    .contains(TermMode::DISAMBIGUATE_ESC_CODES),
                expected == 1
            );
            assert!(!other
                .keyboard
                .mode(*other.term.mode())
                .contains(TermMode::DISAMBIGUATE_ESC_CODES));
        }
    }

    #[test]
    fn keyboard_stack_is_bounded_and_sync_timeout_preserves_negotiation() {
        let (mut s, rx) = screen();
        for _ in 0..100 {
            s.feed(b"\x1b[>1u");
        }
        s.feed(b"\x1b[<33u\x1b[?u");
        assert!(matches!(rx.try_recv(),Ok(Write::Response(s)) if s=="\x1b[?0u"));
        s.feed(b"\x1b[?2026h\x1b[>1u\x1b[?u");
        assert!(rx.try_recv().is_err());
        assert!(s.expire(s.deadline().unwrap()));
        assert!(matches!(rx.try_recv(),Ok(Write::Response(s)) if s=="\x1b[?1u"));
    }

    #[test]
    fn unfinished_synchronized_update_is_flushed() {
        let (mut screen, _) = screen();
        screen.feed(b"\x1b[?2026hhello");
        let deadline = screen.deadline().unwrap();
        assert_eq!(screen.read(1), "");
        assert!(screen.expire(deadline));
        assert_eq!(screen.read(1), "hello");
        assert!(screen.deadline().is_none());
    }
    #[cfg(windows)]
    #[test]
    fn pwsh_conpty_answers_cursor_queries_and_reports_resized_width() {
        let (tx, _rx) = iced::futures::channel::mpsc::unbounded();
        let mut d = Definition::new(String::new(), "~".into());
        d.shell = "pwsh.exe".into();
        let mut run =
            Run::start(&d, GridSize::new(900., 504., 14.), 500, Arc::default(), tx).unwrap();
        let limit = Instant::now() + std::time::Duration::from_secs(30);
        while Instant::now() < limit && !run.screen.lock().unwrap().read(16).contains(">") {
            thread::sleep(std::time::Duration::from_millis(50));
        }
        for (cols, rows) in [(96, 28), (72, 21), (118, 32)] {
            let size = GridSize {
                cols,
                rows,
                w: 9,
                h: 21,
            };
            run.resize(size).unwrap();
            run.send(
                "Write-Output ('TM_' + [Console]::WindowWidth + 'x' + [Console]::WindowHeight + '_' + [char]0x4e2d + [char]0x6587)\r"
                    .into(),
            ).unwrap();
            let marker = format!("TM_{cols}x{rows}_中文");
            let limit = Instant::now() + std::time::Duration::from_secs(12);
            loop {
                let output = run.screen.lock().unwrap().read(20);
                if output.contains(&marker) {
                    assert_eq!(run.applied_size(), size);
                    assert_eq!(run.screen.lock().unwrap().term.columns(), usize::from(cols));
                    break;
                }
                assert!(Instant::now() < limit, "expected {marker}, got {output}");
                thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    #[cfg(unix)]
    #[test]
    fn resize_then_input_observes_last_pty_and_grid_size() {
        let (tx, _rx) = iced::futures::channel::mpsc::unbounded();
        let sessions = Arc::new(pty::Terminals::default());
        let mut d = Definition::new(String::new(), "~".into());
        d.shell = "/bin/sh".into();
        let mut run = Run::start(
            &d,
            GridSize::new(810., 600., 14.),
            500,
            sessions.clone(),
            tx,
        )
        .unwrap();
        for cols in 80..120 {
            run.resize(GridSize {
                cols,
                rows: 32,
                w: 9,
                h: 21,
            })
            .unwrap()
        }
        run.send("printf 'grid_%s\\n' \"$(stty size)\"\r".into())
            .unwrap();
        for _ in 0..200 {
            if run.screen.lock().unwrap().read(8).contains("grid_32 119") {
                assert_eq!(run.screen.lock().unwrap().term.columns(), 119);
                let screen = Arc::downgrade(&run.screen);
                drop(run);
                for _ in 0..100 {
                    if screen.upgrade().is_none() {
                        break;
                    }
                    thread::sleep(std::time::Duration::from_millis(5));
                }
                assert!(screen.upgrade().is_none());
                assert!(!sessions.has_running());
                return;
            }
            thread::sleep(std::time::Duration::from_millis(25))
        }
        panic!("unexpected output: {}", run.screen.lock().unwrap().read(8));
    }

    #[test]
    fn focus_reporting_tracks_committed_output_even_while_dirty() {
        let (mut s, _rx) = screen();
        let reporting = |s: &Screen| s.activity.focus_reporting.load(Ordering::Acquire);
        s.feed(b"\x1b[?100");
        assert!(!reporting(&s));
        s.feed(b"4h");
        assert!(reporting(&s));
        s.feed(b"\x1b[?2026h\x1b[?1004l");
        assert!(reporting(&s));
        assert!(s.expire(s.deadline().unwrap()));
        assert!(!reporting(&s));
        let old = *s.applied.lock().unwrap();
        s.feed(b"\x1b[?2026h\x1b[?1004h");
        assert!(!reporting(&s));
        s.apply_size(GridSize { cols: 8, ..old });
        assert!(reporting(&s));
        s.feed(b"\x1bc");
        assert!(!reporting(&s));
    }

    #[test]
    fn styled_ai_output_preserves_utf8_and_columns_across_byte_splits() {
        let (mut s, _rx) = screen();
        for byte in "\x1b[1;3m回答\x1b[0m✓🚀A".as_bytes() {
            s.feed(std::slice::from_ref(byte));
        }
        assert!(s.read(1).contains("回答✓🚀A"));
        assert_eq!(s.term.grid()[Line(0)][Column(7)].c, 'A');
    }
}
