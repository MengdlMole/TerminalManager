#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
mod control;
mod engine;
mod keys;
mod lifecycle;
#[cfg(test)]
mod lifecycle_tests;
mod model;
mod paste;
use paste::Paste;
mod search;
mod sidebar;
mod surface;
mod switcher;
mod view;
#[cfg(windows)]
mod windows_icon;
mod workspace_file;
use terminal_core as pty;
use workspace_file::WorkspaceFile;
#[path = "../../src-tauri/src/storage.rs"]
mod storage;
#[path = "../../src-tauri/src/transport.rs"]
mod transport;

use engine::{GridSize, Run};
use iced::{
    clipboard, event,
    keyboard::{self, key::Named, Key},
    widget::operation,
    window, Event, Size, Subscription, Task, Theme,
};
use model::{Definition, Workspace};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

type Sender = iced::futures::channel::mpsc::UnboundedSender<Msg>;
#[derive(Debug, Clone)]
enum Dialog {
    New,
    Edit(String),
    Group(String),
    Stop(String),
    Delete(String),
    Archive(String, Option<String>),
    Archives,
    RemoveGroup(String),
    Quit,
    Discard,
    Restore,
    ConfirmPaste(String, Paste),
    Search,
    Find,
    Settings,
}
#[derive(Debug, Clone)]
enum Msg {
    Changed(String),
    Exited(String, u32, Option<String>),
    Error(String, String),
    Dismiss,
    Input(String, String),
    Key(keyboard::Event, event::Status),
    TerminalKey {
        key: String,
        exited: bool,
        event: keyboard::Event,
    },
    ConfirmPaste(Paste),
    Paste(String, Paste),
    Resize(String, GridSize),
    Resized(String, GridSize, Result<(), String>),
    Scroll(String, alacritty_terminal::grid::Scroll),
    Seek(String, usize),
    Open(Dialog),
    Close,
    Field(usize, String),
    Submit,
    Find(search::Direction),
    AddDir,
    DropDir(usize),
    Select(String),
    Start(String),
    Started(String, String),
    CancelStart(String, String),
    Collapse(String),
    Pin(String),
    Filter(sidebar::Filter),
    Unarchive(String),
    NewIn(String),
    Duplicate(String),
    Toggle,
    Drag(bool),
    Move(f32),
    Window(Size),
    #[cfg(windows)]
    InstallIcon(window::Id),
    WindowFocus(bool),
    Request(String, Value, mpsc::Sender<Value>),
    Read(Value, mpsc::Sender<Result<control::ReadTarget, String>>),
    Quit,
    Flush,
    RetrySave,
    Zoom(f32),
    Copy,
}
struct App {
    ws: Workspace,
    switcher: switcher::Switcher,
    window_focused: bool,
    focus_owner: Option<String>,
    focus_waits: Vec<control::FocusWait>,
    runs: HashMap<String, Run>,
    starting: HashMap<String, lifecycle::Pending>,
    lifecycle: lifecycle::Lifecycle,
    sender: Sender,
    dialog: Option<Dialog>,
    fields: Vec<String>,
    error: Option<String>,
    file: WorkspaceFile,
    config_dir: std::path::PathBuf,
    unsaved: bool,
    save_after: Option<Instant>,
    filter: sidebar::Filter,
    reveal: bool,
    hidden: bool,
    dragging: bool,
    width: f32,
    height: f32,
    find_result: Option<search::Matches>,
    // Release the instance lock after all lifecycle workers have drained.
    instance_lock: Option<std::fs::File>,
}
fn main() -> iced::Result {
    iced::application(App::boot, App::update, App::view)
        .window(window::Settings {
            size: Size::new(1180., 760.),
            min_size: Some(Size::new(780., 490.)),
            exit_on_close_request: false,
            ..Default::default()
        })
        .title("Terminal Manager  ·  Native")
        .theme(|_: &App| Theme::Dark)
        .subscription(App::subscription)
        .run()
}
impl Drop for App {
    fn drop(&mut self) {
        for (id, pending) in self.starting.drain() {
            pending.cancel(&self.lifecycle, &id);
        }
        for (id, run) in self.runs.drain() {
            self.lifecycle.cleanup(&id, move || drop(run));
        }
        if self.instance_lock.is_some() {
            let _ = std::fs::remove_file(self.config_dir.join("control.json"));
        }
    }
}
impl App {
    fn boot() -> (Self, Task<Msg>) {
        let lock = storage::prepare().unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1)
        });
        let (ws, file, mut error) = match WorkspaceFile::load() {
            Ok((ws, file)) => (ws, file, None),
            Err(e) => (
                Workspace::default(),
                WorkspaceFile::ReadOnly,
                Some(format!("读取失败，已禁用保存：{e}")),
            ),
        };
        let (sender, rx) = iced::futures::channel::mpsc::unbounded();
        let tx = sender.clone();
        if let Err(e) = transport::start(3, move |r| control::dispatch(&tx, r.action, r.args)) {
            error = Some(e)
        }
        let mut app = Self::new(ws, sender, file);
        app.instance_lock = Some(lock);
        app.error = error;
        (app, Task::batch([Task::run(rx, |m| m), sidebar::reveal()]))
    }
    fn new(ws: Workspace, sender: Sender, file: WorkspaceFile) -> Self {
        let mut switcher = switcher::Switcher::default();
        if let Some(id) = &ws.active_id {
            switcher.visit(id);
        }
        Self {
            switcher,
            // Restoring a selection does not grant OS keyboard focus.
            window_focused: false,
            focus_owner: None,
            focus_waits: Vec::new(),
            instance_lock: None,
            ws,
            runs: HashMap::new(),
            starting: HashMap::new(),
            lifecycle: lifecycle::Lifecycle::new(),
            sender,
            dialog: None,
            fields: vec![],
            error: None,
            file,
            config_dir: storage::config_dir(),
            unsaved: false,
            save_after: None,
            filter: sidebar::Filter::All,
            reveal: false,
            hidden: false,
            dragging: false,
            width: 1180.,
            height: 760.,
            find_result: None,
        }
    }
    fn subscription(&self) -> Subscription<Msg> {
        Subscription::batch([
            if self.save_after.is_some() || !self.focus_waits.is_empty() {
                iced::time::every(Duration::from_millis(125)).map(|_| Msg::Flush)
            } else {
                Subscription::none()
            },
            #[cfg(windows)]
            window::open_events().map(Msg::InstallIcon),
            window::close_requests().map(|_| Msg::Quit),
            event::listen_with(|e, status, _| match e {
                Event::Keyboard(ref k @ keyboard::Event::KeyPressed { ref key, .. })
                    if status == event::Status::Ignored
                        || matches!(key, Key::Named(Named::Escape | Named::Tab)) =>
                {
                    Some(Msg::Key(k.clone(), status))
                }
                Event::Window(window::Event::Focused) => Some(Msg::WindowFocus(true)),
                Event::Window(window::Event::Unfocused) => Some(Msg::WindowFocus(false)),
                Event::Window(window::Event::Resized(s)) => Some(Msg::Window(s)),
                _ => None,
            }),
            if self.dragging {
                event::listen_with(|e, _, _| match e {
                    Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
                        Some(Msg::Move(position.x))
                    }
                    Event::Mouse(iced::mouse::Event::ButtonReleased(_))
                    | Event::Window(window::Event::Unfocused) => Some(Msg::Drag(false)),
                    _ => None,
                })
            } else {
                Subscription::none()
            },
        ])
    }
    fn sidebar(&self) -> f32 {
        if self.hidden {
            0.
        } else {
            self.ws.sidebar_width.min((self.width - 430.).max(220.))
        }
    }
    // Navigation should not fsync the workspace on every key repeat.
    // Metadata edits and exit still commit a full snapshot immediately.
    fn schedule_save(&mut self) {
        if self.file.writable() {
            self.save_after = Some(Instant::now() + Duration::from_millis(250));
        }
    }
    fn save(&mut self) -> Result<(), String> {
        self.save_after = None;
        self.unsaved = true;
        if self.file.writable() {
            self.file.save(&self.config_dir, &self.ws)?;
            self.unsaved = false;
        }
        Ok(())
    }
    fn quit_after_save(&mut self) -> Task<Msg> {
        if !self.file.writable() {
            if self.unsaved {
                let focus = self.open(Dialog::Discard);
                self.error = Some("工作空间尚未启用保存，退出会丢失本次修改。".into());
                return focus;
            }
            return iced::exit();
        }
        match self.save() {
            Ok(()) => iced::exit(),
            Err(error) => {
                let focus = self.open(Dialog::Discard);
                self.error = Some(error);
                focus
            }
        }
    }
    fn run(&self) -> Option<&Run> {
        self.runs.get(self.ws.active_id.as_ref()?)
    }
    fn selected(&mut self, changed: bool) {
        self.reveal = true;
        if changed && matches!(self.dialog, Some(Dialog::ConfirmPaste(..))) {
            self.dialog = None;
        }
        if let Some(id) = &self.ws.active_id {
            if let Some(r) = self.runs.get(id) {
                r.activity.bell.store(false, Ordering::Relaxed)
            }
            self.switcher.visit(id);
        }
        self.find_result = None;
    }
    fn select(&mut self, id: &str) -> Result<(), String> {
        let d = self.ws.resolve(id)?;
        let changed = self.ws.active_id.as_ref() != Some(&d.id);
        self.ws.activate(&d);
        self.selected(changed);
        Ok(())
    }
    // Do not disturb pending UI saves, navigation or running PTYs on failure.
    fn commit(&mut self, next: Workspace) -> Result<(), String> {
        if self.file.writable() {
            self.file.save(&self.config_dir, &next)?;
        }
        let changed = self.ws.active_id != next.active_id;
        self.ws = next;
        self.save_after = None;
        self.unsaved = !self.file.writable();
        if changed {
            self.selected(true);
        }
        Ok(())
    }
    fn start(&mut self, id: &str) -> Result<(), String> {
        let d = self.ws.resolve(id)?;
        if self.starting.contains_key(&d.id)
            || self.runs.get(&d.id).is_some_and(|r| r.exit.is_none())
        {
            return Ok(());
        }
        if let Some(old) = self.runs.remove(&d.id) {
            self.lifecycle.cleanup(&d.id, move || drop(old));
        }
        self.queue_start(d, false);
        Ok(())
    }
    fn queue_start(&mut self, d: Definition, create: bool) {
        let size = self.run().map(|r| r.size).unwrap_or_else(|| {
            GridSize::new(
                self.width - self.sidebar() - 32.,
                self.height - 121.,
                self.ws.font_size,
            )
        });
        let id = d.id.clone();
        let creation = create.then(|| (d.clone(), self.ws.active_id.clone()));
        let mut pending = self
            .lifecycle
            .start(d, size, self.ws.scrollback, self.sender.clone());
        pending.creation = creation;
        self.starting.insert(id, pending);
    }
    fn started(&mut self, id: String, key: String) {
        if !self.starting.get(&id).is_some_and(|p| p.key == key) {
            return;
        }
        let mut pending = self.starting.remove(&id).unwrap();
        match pending.result() {
            Ok(mut run) => {
                if let Some((d, previous)) = pending.creation.take() {
                    // Merge into the latest workspace. UI edits may have happened
                    // while the lifecycle worker was opening this shell.
                    let mut next = self.ws.clone();
                    if next.active_id == previous || next.active_id.is_none() {
                        next.activate(&d);
                    }
                    if let Err(e) = next.put(d).and_then(|_| self.commit(next)) {
                        self.error = Some(e.clone());
                        self.lifecycle.cleanup(&id, move || {
                            drop(run);
                            pending.reply(Some(&e));
                        });
                        return;
                    }
                }
                if let Some((code, error)) = pending.early_exit.take() {
                    run.finish(code);
                    if let Some(e) = error {
                        self.error = Some(e)
                    }
                }
                self.runs.insert(id, run);
                pending.reply(None);
            }
            Err(e) => {
                let name = pending
                    .creation
                    .as_ref()
                    .map(|(d, _)| d.name.clone())
                    .or_else(|| self.ws.resolve(&id).ok().map(|d| d.name))
                    .unwrap_or(id);
                pending.reply(Some(&e));
                self.error = Some(format!("{name} 启动失败：{e}"));
            }
        }
    }
    fn stop(&mut self, id: &str) {
        if let Some(pending) = self.starting.remove(id) {
            pending.cancel(&self.lifecycle, id);
        }
        if self.ws.active_id.as_deref() == Some(id)
            && matches!(self.dialog, Some(Dialog::ConfirmPaste(..)))
        {
            self.dialog = None;
        }
        let Some(removed) = self.runs.remove(id) else {
            return;
        };
        #[cfg(target_os = "macos")]
        let last = self.runs.is_empty() && self.starting.is_empty();
        self.lifecycle.cleanup(id, move || {
            drop(removed);
            #[cfg(target_os = "macos")]
            if last {
                // The macOS allocator retains many freed rows after high-output jobs.
                // Only request reclamation once the last terminal has gone away.
                unsafe extern "C" {
                    fn malloc_zone_pressure_relief(
                        zone: *mut std::ffi::c_void,
                        goal: usize,
                    ) -> usize;
                }
                // SAFETY: malloc/malloc.h specifies NULL for all zones and 0 for maximal relief.
                unsafe {
                    malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
                }
            }
        });
    }
    fn remove(&mut self, id: &str) -> Result<(), String> {
        self.detach(id, false)
    }
    fn detach(&mut self, id: &str, archive: bool) -> Result<(), String> {
        let mut next = self.ws.clone();
        let index = next
            .terminals
            .iter()
            .position(|d| d.id == id)
            .ok_or("终端已移除")?;
        let definition = next.terminals.remove(index);
        if archive {
            next.archived.push(definition);
        }
        if next.active().is_none() {
            next.active_id = None;
            if let Some(d) = self.switcher.results(&next, "").first().copied().cloned() {
                next.activate(&d);
            }
        }
        self.commit(next)?;
        self.switcher.remove(id);
        self.stop(id);
        Ok(())
    }
    fn open(&mut self, dialog: Dialog) -> Task<Msg> {
        self.error = None;
        self.fields = vec![String::new(); 5];
        match &dialog {
            Dialog::New => {
                let group = self
                    .ws
                    .active()
                    .map(|d| d.group.clone())
                    .or_else(|| self.ws.groups.first().cloned())
                    .unwrap_or_default();
                self.fields = vec![
                    format!("Terminal {}", self.ws.terminals.len() + 1),
                    group.clone(),
                    self.dir(&group),
                    pty::default_shell(),
                    String::new(),
                ];
            }
            Dialog::Edit(id) => {
                if let Ok(d) = self.ws.resolve(id) {
                    self.fields = vec![d.name, d.group, d.cwd, d.shell, d.tags.join(", ")]
                }
            }
            Dialog::Group(g) => {
                self.fields = vec![g.clone()];
                if let Some(v) = self.ws.group_directories.get(g) {
                    self.fields.extend(v.clone())
                }
                if self.fields.len() == 1 {
                    self.fields.push(String::new())
                }
            }
            Dialog::Settings => {
                self.fields[0] = self.ws.font_size.to_string();
                self.fields[1] = self.ws.scrollback.to_string()
            }
            Dialog::Search => self.switcher.reset(),
            Dialog::Find => self.find_result = None,
            _ => {}
        }
        self.dialog = Some(dialog);
        operation::focus("first")
    }
    fn dir(&self, group: &str) -> String {
        self.ws
            .group_directories
            .get(group)
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_else(|| pty::home_dir().to_string_lossy().into_owned())
    }
    fn submit(&mut self) -> Result<Task<Msg>, String> {
        let Some(dialog) = self.dialog.clone() else {
            return Ok(Task::none());
        };
        let f = &self.fields;
        match dialog {
            Dialog::New | Dialog::Edit(_) => {
                let mut d = Definition::new(f[1].trim().into(), f[2].trim().into());
                if let Dialog::Edit(id) = &dialog {
                    if !self.ws.terminals.iter().any(|t| t.id == *id) {
                        return Err("终端已删除".into());
                    }
                    d.pinned = self.ws.resolve(id)?.pinned;
                    d.id = id.clone()
                }
                d.name = f[0].clone();
                d.shell = f[3].trim().into();
                d.tags = f[4].split([',', '，']).map(String::from).collect();
                let id = d.id.clone();
                let mut next = self.ws.clone();
                next.activate(&d);
                next.put(d)?;
                self.commit(next)?;
                self.reveal = true;
                if matches!(dialog, Dialog::New) {
                    // UI definitions remain editable if the shell later fails.
                    self.start(&id)?
                }
            }
            Dialog::Group(old) => {
                let mut next = self.ws.clone();
                next.group(&old, f[0].trim(), f[1..].to_vec())?;
                self.commit(next)?;
            }
            Dialog::RemoveGroup(g) => {
                let mut next = self.ws.clone();
                next.remove_group(&g);
                self.commit(next)?;
            }
            Dialog::Stop(id) => self.stop(&id),
            Dialog::Delete(id) => self.remove(&id)?,
            Dialog::Archive(id, key) => {
                if !self.file.writable() {
                    return Err("请先恢复工作空间或解决保存问题，再归档终端".into());
                }
                if self.instance(&id) != key {
                    return Err("终端实例已变化，请取消后重新确认".into());
                }
                self.detach(&id, true)?;
            }
            Dialog::Archives => {}
            Dialog::Quit => return Ok(self.quit_after_save()),
            Dialog::Discard => return Ok(iced::exit()),
            // Only the explicit confirmation button may deliver this snapshot.
            Dialog::ConfirmPaste(..) => return Ok(Task::none()),
            Dialog::Restore => {
                self.file.restore(&self.config_dir, &self.ws)?;
                self.unsaved = false;
                self.dialog = None;
                self.error = None;
                return Ok(Task::none());
            }
            Dialog::Search => {
                let results = self.switcher.results(&self.ws, &f[0]);
                if let Some(d) = results.get(self.switcher.index(&results)) {
                    return self.handle(Msg::Select(d.id.clone()));
                }
                return Ok(Task::none());
            }
            Dialog::Settings => {
                let size = f[0]
                    .parse::<u16>()
                    .ok()
                    .filter(|v| (10..=24).contains(v))
                    .ok_or("字号范围 10–24")?;
                let lines = f[1]
                    .parse::<usize>()
                    .ok()
                    .filter(|v| (500..=10000).contains(v))
                    .ok_or("历史行数范围 500–10000")?;
                let mut next = self.ws.clone();
                next.font_size = size as f32;
                next.scrollback = lines;
                self.commit(next)?;
            }
            Dialog::Find => return self.handle(Msg::Find(search::Direction::Older)),
        }
        self.dialog = None;
        self.error = None;
        Ok(Task::none())
    }
    fn update(&mut self, msg: Msg) -> Task<Msg> {
        let task = self.handle(msg).unwrap_or_else(|e| {
            self.error = Some(e);
            Task::none()
        });
        if std::mem::take(&mut self.reveal) && !self.hidden {
            Task::batch([task, sidebar::reveal()])
        } else {
            task
        }
    }
    fn terminal_focused(&self) -> bool {
        self.window_focused && self.dialog.is_none()
    }

    fn sync_focus(&mut self) {
        // Track logical selection so starting or restarting an already selected
        // shell does not inject a synthetic FocusIn into its startup input.
        let next = self
            .ws
            .active_id
            .as_ref()
            .filter(|_| self.terminal_focused());
        if self.focus_owner.as_ref() == next {
            return;
        }
        if let Some(run) = self.focus_owner.as_ref().and_then(|id| self.runs.get(id)) {
            run.report_focus(false);
        }
        if let Some(run) = next.and_then(|id| self.runs.get(id)) {
            run.report_focus(true);
        }
        self.focus_owner = next.cloned();
    }

    fn handle(&mut self, msg: Msg) -> Result<Task<Msg>, String> {
        let result = self.dispatch(msg);
        if self.reveal
            && self
                .ws
                .active_id
                .as_ref()
                .is_some_and(|id| !self.visible(id))
        {
            self.filter = sidebar::Filter::All;
        }
        self.sync_focus();
        if !self.focus_waits.is_empty() {
            self.resolve_focus_waits(Instant::now());
        }
        result
    }

    fn dispatch(&mut self, msg: Msg) -> Result<Task<Msg>, String> {
        match msg {
            #[cfg(windows)]
            Msg::InstallIcon(id) => return Ok(window::run(id, windows_icon::install).discard()),
            Msg::WindowFocus(focused) => self.window_focused = focused,
            Msg::Changed(id) => {
                if let Some(r) = self.run().filter(|r| r.key == id) {
                    r.activity.bell.store(false, Ordering::Relaxed);
                }
            }
            Msg::Started(id, key) => self.started(id, key),
            Msg::CancelStart(id, key) => {
                if self.starting.get(&id).is_some_and(|p| p.key == key) {
                    self.stop(&id)
                }
            }
            Msg::Exited(id, code, e) => {
                if matches!(&self.dialog,Some(Dialog::ConfirmPaste(key,_)) if key==&id) {
                    self.dialog = None;
                }
                if let Some(p) = self.starting.values_mut().find(|p| p.key == id) {
                    p.early_exit = Some((code, e));
                    return Ok(Task::none());
                }
                if let Some(r) = self.runs.values_mut().find(|r| r.key == id) {
                    r.finish(code);
                    if e.is_some() {
                        self.error = e
                    }
                }
            }
            Msg::Error(key, e) => {
                if let Some((id, _)) = self
                    .runs
                    .iter()
                    .find(|(_, r)| r.key == key && r.exit.is_none())
                {
                    let name = self.ws.resolve(id)?.name;
                    self.error = Some(format!("{name}：{e}"));
                }
            }
            Msg::Dismiss => self.error = None,
            Msg::Input(key, data) => {
                if let Some(r) = self.input_target(&key) {
                    r.send(data)?
                }
            }
            Msg::TerminalKey { key, exited, event } => {
                if self.terminal_focused()
                    && self
                        .run()
                        .is_some_and(|r| r.key == key && r.exit.is_some() == exited)
                {
                    return self.key(event);
                }
            }
            Msg::ConfirmPaste(snapshot) => {
                if let Some(Dialog::ConfirmPaste(key, pending)) = &self.dialog {
                    if self.window_focused && pending.same_snapshot(&snapshot) {
                        let key = key.clone();
                        self.dialog = None;
                        self.sync_focus();
                        if let Some(r) = self.input_target(&key) {
                            r.send(snapshot.encode(r.bracketed_paste()))?;
                        }
                    }
                }
            }
            Msg::Paste(key, paste) => {
                if let Some(r) = self.input_target(&key) {
                    let bracketed = r.bracketed_paste();
                    if paste.needs_confirmation(bracketed) {
                        return Ok(self.open(Dialog::ConfirmPaste(key, paste)));
                    }
                    r.send(paste.encode(bracketed))?;
                }
            }
            Msg::Copy => {
                if let Some(s) = self
                    .run()
                    .and_then(|r| r.screen.lock().unwrap().term.selection_to_string())
                    .filter(|s| !s.is_empty())
                {
                    return Ok(clipboard::write(s));
                }
            }
            Msg::Key(k, status) => {
                // Dialog navigation may need captured Tab/Escape. Never forward
                // those keys to the shell when the input method consumed them.
                if self.dialog.is_some()
                    || (status == event::Status::Ignored && self.run().is_none())
                {
                    return self.key(k);
                }
            }
            Msg::Seek(key, target) => {
                if let Some(r) = self.run().filter(|r| r.key == key) {
                    // Compute the delta at dispatch time. Multiple pointer events
                    // may have been queued against the very same frame.
                    let mut screen = r.screen.lock().unwrap();
                    let current = screen.term.grid().display_offset();
                    let delta = target as i32 - current as i32;
                    if delta != 0 {
                        screen
                            .term
                            .scroll_display(alacritty_terminal::grid::Scroll::Delta(delta));
                    }
                }
            }
            Msg::Scroll(key, scroll) => {
                if let Some(r) = self.run().filter(|r| r.key == key) {
                    r.screen.lock().unwrap().term.scroll_display(scroll);
                }
            }
            Msg::Resized(key, size, result) => {
                if let Some(r) = self
                    .runs
                    .values_mut()
                    .find(|r| r.key == key && r.size == size && r.exit.is_none())
                {
                    r.resize_error = result.err();
                }
            }
            Msg::Resize(key, size) => {
                if let Some(r) = self.runs.values_mut().find(|r| r.key == key) {
                    r.resize(size)?
                }
            }
            Msg::Window(s) => {
                self.width = s.width;
                self.height = s.height
            }
            Msg::Toggle => {
                self.hidden = !self.hidden;
                self.reveal = !self.hidden;
            }
            Msg::Filter(filter) => {
                self.filter = filter;
                return Ok(operation::scroll_to(
                    sidebar::LIST,
                    operation::AbsoluteOffset { x: 0., y: 0. },
                ));
            }
            Msg::Pin(id) => {
                let mut next = self.ws.clone();
                let d = next
                    .terminals
                    .iter_mut()
                    .find(|d| d.id == id)
                    .ok_or("终端已移除")?;
                d.pinned = !d.pinned;
                if !d.pinned {
                    next.collapsed.retain(|g| g != &d.group);
                }
                self.commit(next)?;
                self.reveal = true;
            }
            Msg::Unarchive(id) => {
                if !self.file.writable() {
                    return Err("请先恢复工作空间或解决保存问题，再恢复终端".into());
                }
                let mut next = self.ws.clone();
                let index = next
                    .archived
                    .iter()
                    .position(|d| d.id == id)
                    .ok_or("未找到归档")?;
                let d = next.archived.remove(index);
                next.activate(&d);
                next.put(d)?;
                self.commit(next)?;
                self.dialog = None;
                self.error = None;
            }
            Msg::Drag(start) => {
                self.dragging = start;
                if !start {
                    self.save()?
                }
            }
            Msg::Move(x) => {
                if self.dragging {
                    self.ws.sidebar_width = x.clamp(220., 520.)
                }
            }
            Msg::Open(d) => return Ok(self.open(d)),
            Msg::Close => {
                self.dialog = None;
                self.error = None;
            }
            Msg::Find(direction) => {
                if !matches!(self.dialog, Some(Dialog::Find)) {
                    return Ok(Task::none());
                }
                let query = &self.fields[0];
                if query.is_empty() {
                    return Ok(operation::focus("first"));
                }
                let result = {
                    let run = self.run().ok_or("终端已关闭")?;
                    let mut screen = run.screen.lock().unwrap();
                    search::find(
                        &mut screen.term,
                        query,
                        direction,
                        self.find_result.is_some_and(|m| m.total > 0),
                    )
                };
                self.find_result = Some(result);
                return Ok(operation::focus("first"));
            }
            Msg::Field(i, s) => {
                if matches!(self.dialog, Some(Dialog::Find))
                    && self.find_result.is_some_and(|m| m.total > 0)
                {
                    if let Some(run) = self.run() {
                        run.screen.lock().unwrap().term.selection = None;
                    }
                }
                if i == 1
                    && matches!(self.dialog, Some(Dialog::New))
                    && self.ws.groups.contains(&s)
                    && self.fields[2] == self.dir(&self.fields[1])
                {
                    self.fields[2] = self.dir(&s)
                }
                if let Some(field) = self.fields.get_mut(i) {
                    *field = s
                }
                self.find_result = None;
                if matches!(self.dialog, Some(Dialog::Archives)) {
                    return Ok(operation::scroll_to(
                        "dialog-body",
                        operation::AbsoluteOffset { x: 0., y: 0. },
                    ));
                }
                if matches!(self.dialog, Some(Dialog::Search)) {
                    self.switcher.reset();
                    return Ok(operation::scroll_to(
                        switcher::LIST,
                        iced::widget::scrollable::AbsoluteOffset { x: 0., y: 0. },
                    ));
                }
            }
            Msg::AddDir => {
                if self.fields.len() < 33 {
                    self.fields.push(String::new())
                }
            }
            Msg::DropDir(i) => {
                if i > 0 && i < self.fields.len() {
                    self.fields.remove(i);
                }
            }
            Msg::Submit => return self.submit(),
            Msg::Select(id) => {
                self.select(&id)?;
                self.dialog = None;
                self.error = None;
                self.schedule_save();
            }
            Msg::Start(id) => {
                self.error = None;
                self.start(&id)?
            }
            Msg::Duplicate(id) => {
                let d = self.ws.resolve(&id)?;
                let task = self.open(Dialog::New);
                self.fields = vec![
                    format!("{} 副本", d.name),
                    d.group,
                    d.cwd,
                    d.shell,
                    d.tags.join(", "),
                ];
                return Ok(task);
            }
            Msg::NewIn(g) => {
                let task = self.open(Dialog::New);
                self.fields[2] = self.dir(&g);
                self.fields[1] = g;
                return Ok(task);
            }
            Msg::Collapse(g) => {
                if self.ws.collapsed.contains(&g) {
                    self.ws.collapsed.retain(|v| v != &g)
                } else {
                    self.ws.collapsed.push(g)
                }
                self.save()?
            }
            Msg::Read(args, reply) => {
                let _ = reply.send(self.read_target(&args));
            }
            Msg::Request(action, args, tx) => {
                let result = self.control(&action, args);
                let focus = matches!(action.as_str(), "focus" | "focus-wait") && result.is_ok();
                let response = result.unwrap_or_else(|e| json!({"error":e}));
                if matches!(action.as_str(), "new" | "start") {
                    if let Some(pending) = response["id"]
                        .as_str()
                        .and_then(|id| self.starting.get_mut(id))
                    {
                        pending.replies.push((tx, response));
                        return Ok(Task::none());
                    }
                }
                if focus && action == "focus-wait" {
                    self.wait_for_focus(tx, response);
                } else if matches!(action.as_str(), "close" | "stop") && response["ok"] == true {
                    let id = response["id"].as_str().unwrap().to_owned();
                    self.lifecycle.cleanup(&id, move || {
                        let _ = tx.send(response);
                    });
                } else {
                    let _ = tx.send(response);
                }
                if focus {
                    return Ok(window::oldest()
                        .and_then(|id| window::minimize(id, false).chain(window::gain_focus(id))));
                }
            }
            Msg::Quit => {
                if !self.starting.is_empty() || self.runs.values().any(|r| r.exit.is_none()) {
                    return Ok(self.open(Dialog::Quit));
                }
                return Ok(self.quit_after_save());
            }
            Msg::RetrySave => {
                self.save()?;
                self.error = None;
            }
            Msg::Flush => {
                if self.save_after.is_some_and(|at| at <= Instant::now()) {
                    self.save()?
                }
            }
            Msg::Zoom(delta) => {
                self.ws.font_size = (self.ws.font_size + delta).clamp(10., 24.);
                self.schedule_save();
            }
        }
        Ok(Task::none())
    }
    fn switcher_rows(&self) -> usize {
        ((self.height - 210.) / switcher::ROW_HEIGHT)
            .floor()
            .clamp(3., 7.) as usize
    }

    fn input_target(&self, key: &str) -> Option<&Run> {
        self.run()
            .filter(|r| self.terminal_focused() && r.key == key && r.exit.is_none())
    }

    fn key(&mut self, event: keyboard::Event) -> Result<Task<Msg>, String> {
        let keyboard::Event::KeyPressed {
            key,
            modifiers: m,
            location,
            text,
            ..
        } = event
        else {
            return Ok(Task::none());
        };
        if matches!(self.dialog, Some(Dialog::Search)) {
            let rows = self.switcher_rows();
            let delta = match key {
                Key::Named(Named::ArrowUp) => -1,
                Key::Named(Named::ArrowDown) => 1,
                Key::Named(Named::PageUp) => -(rows as isize),
                Key::Named(Named::PageDown) => rows as isize,
                Key::Named(Named::Enter) => return self.submit(),
                _ => 0,
            };
            if delta != 0 {
                let results = self.switcher.results(&self.ws, &self.fields[0]);
                let next = self.switcher.step(&results, delta);
                let top = next.saturating_sub(rows / 2);
                return Ok(operation::scroll_to(
                    switcher::LIST,
                    iced::widget::scrollable::AbsoluteOffset {
                        x: 0.,
                        y: top as f32 * switcher::ROW_HEIGHT,
                    },
                ));
            }
        }
        if matches!(self.dialog, Some(Dialog::Find))
            && matches!(key, Key::Named(Named::Enter | Named::F3))
        {
            return self.handle(Msg::Find(if m.shift() {
                search::Direction::Newer
            } else {
                search::Direction::Older
            }));
        }
        if self.dialog.is_some() {
            return match key {
                Key::Named(Named::Escape) => self.handle(Msg::Close),
                Key::Named(Named::Tab) => Ok(if m.shift() {
                    operation::focus_previous()
                } else {
                    operation::focus_next()
                }),
                _ => Ok(Task::none()),
            };
        }
        if key == Key::Named(Named::Tab) && m.control() && !self.ws.terminals.is_empty() {
            let n = self.ws.terminals.len();
            let i = self
                .ws
                .terminals
                .iter()
                .position(|d| Some(&d.id) == self.ws.active_id.as_ref())
                .unwrap_or(0);
            return self.handle(Msg::Select(
                self.ws.terminals[(i + if m.shift() { n - 1 } else { 1 }) % n]
                    .id
                    .clone(),
            ));
        }
        if key == Key::Named(Named::Insert) && m == keyboard::Modifiers::CTRL {
            return self.handle(Msg::Copy);
        }
        if let Key::Character(c) = key.as_ref() {
            if m.command() && !m.alt() && (cfg!(target_os = "macos") || m.shift()) {
                match c.to_ascii_lowercase().as_str() {
                    "t" if m.shift() => return Ok(self.open(Dialog::New)),
                    "k" => return Ok(self.open(Dialog::Search)),
                    "f" if self.run().is_some() => return Ok(self.open(Dialog::Find)),
                    "c" => return self.handle(Msg::Copy),
                    "b" => return self.handle(Msg::Toggle),
                    _ => {}
                }
            }
            if m.command() && !m.alt() && !m.shift() && c == "0" {
                self.ws.font_size = Workspace::default().font_size;
                self.schedule_save();
                return Ok(Task::none());
            }
            if m.command() && !m.alt() && matches!(c, "+" | "=" | "-") {
                return self.handle(Msg::Zoom(if c == "-" { -1. } else { 1. }));
            }
        }
        if let Some(r) = self.run().filter(|r| r.exit.is_none()) {
            if let Some(s) = keys::encode(&key, location, m, text.as_deref(), r.mode()) {
                r.send(s)?
            }
        } else if key == Key::Named(Named::Enter) {
            if let Some(id) = self.ws.active_id.clone() {
                self.start(&id)?
            } else {
                return Ok(self.open(Dialog::New));
            }
        }
        Ok(Task::none())
    }
}
