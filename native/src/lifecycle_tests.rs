//! Exercise the same message handlers as the desktop without a window or a
//! control socket. Persistence tests use isolated temporary directories. A gate makes start/cancel races deterministic.
use super::*;
use iced::futures::channel::mpsc::UnboundedReceiver;

fn setup(shell: &str) -> (App, UnboundedReceiver<Msg>, String) {
    let (tx, rx) = iced::futures::channel::mpsc::unbounded();
    let mut ws = Workspace::default();
    let mut d = Definition::new(String::new(), "~".into());
    d.shell = shell.into();
    let id = d.id.clone();
    ws.put(d).unwrap();
    ws.active_id = Some(id.clone());
    let mut app = App::new(ws, tx, WorkspaceFile::ReadOnly);
    assert!(!app.terminal_focused());
    let _ = app.handle(Msg::WindowFocus(true)).unwrap();
    (app, rx, id)
}

fn gate(app: &App, id: &str) -> mpsc::Sender<()> {
    let (tx, rx) = mpsc::channel();
    app.lifecycle.launch(id, move || {
        let _ = rx.recv_timeout(Duration::from_secs(5));
    });
    tx
}

fn request(app: &mut App, id: &str, action: &str) -> mpsc::Receiver<Value> {
    let (tx, rx) = mpsc::channel();
    let _ = app
        .handle(Msg::Request(action.into(), json!({"id":id}), tx))
        .unwrap();
    rx
}

fn wait_ready(app: &mut App, rx: &mut UnboundedReceiver<Msg>) {
    let until = Instant::now() + Duration::from_secs(10);
    while !app.starting.is_empty() {
        assert!(Instant::now() < until, "startup never completed");
        if let Ok(msg) = rx.try_recv() {
            let _ = app.handle(msg).unwrap();
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn duplicate_start_cancel_and_stale_result_do_not_replace_a_new_run() {
    let (mut app, mut rx, id) = setup("tm-nonexistent-shell-for-testing");
    let release = gate(&app, &id);
    let first = request(&mut app, &id, "start");
    let key = app.starting[&id].key.clone();
    let second = request(&mut app, &id, "start");
    assert_eq!(app.starting[&id].key, key);
    assert!(first.try_recv().is_err());
    assert_eq!(
        app.control("list", json!({})).unwrap()[0]["status"],
        "starting"
    );
    let _ = app
        .handle(Msg::CancelStart(id.clone(), key.clone()))
        .unwrap();
    for reply in [first, second] {
        assert_eq!(reply.try_recv().unwrap()["error"], "启动已取消");
    }
    let retry = request(&mut app, &id, "start");
    let _ = app.handle(Msg::Started(id.clone(), key.clone())).unwrap();
    let _ = app.handle(Msg::CancelStart(id.clone(), key)).unwrap();
    assert!(app.starting.contains_key(&id));
    release.send(()).unwrap();
    wait_ready(&mut app, &mut rx);
    assert!(retry.try_recv().unwrap()["error"].is_string());
    assert!(app.runs.is_empty());
    assert_eq!(app.ws.terminals.len(), 1);
}

#[test]
fn delete_queued_launch_preserves_other_terminal_and_rejects_stale_events() {
    let (mut app, _rx, id) = setup("tm-nonexistent-shell-for-testing");
    let other = Definition::new(String::new(), "~".into());
    app.ws.put(other.clone()).unwrap();
    let release = gate(&app, &id);
    app.start(&id).unwrap();
    let key = app.starting[&id].key.clone();
    let _ = app.handle(Msg::Select(other.id.clone())).unwrap();
    app.remove(&id).unwrap();
    release.send(()).unwrap();
    let _ = app.handle(Msg::Started(id, key.clone())).unwrap();
    let _ = app
        .handle(Msg::Exited(key, 3, Some("stale".into())))
        .unwrap();
    assert!(app.starting.is_empty() && app.runs.is_empty() && app.error.is_none());
    assert_eq!(app.ws.active_id, Some(other.id));
}

#[cfg(unix)]
#[test]
fn early_exit_before_ready_keeps_code_and_late_cancel_drops_created_shell() {
    let (mut app, mut rx, id) = setup("/usr/bin/true");
    let reply = request(&mut app, &id, "start");
    let mut ready = None;
    let limit = Instant::now() + Duration::from_secs(5);
    while ready.is_none() || app.starting[&id].early_exit.is_none() {
        assert!(Instant::now() < limit);
        match rx.try_recv() {
            Ok(msg @ Msg::Started(..)) => ready = Some(msg),
            Ok(msg) => {
                let _ = app.handle(msg).unwrap();
            }
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    let _ = app.handle(ready.unwrap()).unwrap();
    assert_eq!(reply.try_recv().unwrap()["ok"], true);
    assert_eq!(app.runs[&id].exit, Some(0));
    app.ws.terminals[0].shell = "/bin/sh".into();
    let second = request(&mut app, &id, "start");
    let limit = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < limit);
        if let Ok(msg @ Msg::Started(..)) = rx.try_recv() {
            app.stop(&id);
            let _ = app.handle(msg).unwrap();
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(second.try_recv().unwrap()["error"].is_string());
    assert!(app.runs.is_empty());
}

#[cfg(unix)]
#[test]
fn blocked_launch_does_not_block_input_and_output_in_another_terminal() {
    let (mut app, mut rx, id) = setup("/bin/sh");
    app.start(&id).unwrap();
    wait_ready(&mut app, &mut rx);
    let mut slow = Definition::new(String::new(), "~".into());
    slow.shell = "/bin/sh".into();
    app.ws.put(slow.clone()).unwrap();
    let release = gate(&app, &slow.id);
    let reply = request(&mut app, &slow.id, "start");
    let _ = app.handle(Msg::Select(id.clone())).unwrap();
    app.control(
        "send",
        json!({"id":id,"text":"printf 'active_%s\\n' ready","enter":true}),
    )
    .unwrap();
    let limit = Instant::now() + Duration::from_secs(4);
    loop {
        let output = app
            .read_target(&json!({"id":id,"lines":10}))
            .unwrap()
            .read();
        if output["text"].as_str().unwrap().contains("active_ready") {
            break;
        }
        assert!(
            Instant::now() < limit,
            "no output while another terminal was starting"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(reply.try_recv().is_err());
    release.send(()).unwrap();
    wait_ready(&mut app, &mut rx);
    assert_eq!(reply.try_recv().unwrap()["ok"], true);
    assert_eq!(app.ws.active_id, Some(id));
    assert_eq!(app.runs.len(), 2);
}

fn press(key: Key, modifiers: keyboard::Modifiers, status: event::Status) -> Msg {
    Msg::Key(
        keyboard::Event::KeyPressed {
            modified_key: key.clone(),
            key,
            physical_key: keyboard::key::Physical::Unidentified(
                keyboard::key::NativeCode::Unidentified,
            ),
            location: keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        },
        status,
    )
}

#[test]
fn captured_tab_does_not_switch_terminals_and_dialog_escape_still_works() {
    let (mut app, _rx, first) = setup("unused");
    let mut second = Definition::new(String::new(), "~".into());
    second.name = "second".into();
    let second_id = second.id.clone();
    app.ws.put(second).unwrap();
    app.ws.active_id = Some(first.clone());
    let tab = |status| press(Key::Named(Named::Tab), keyboard::Modifiers::CTRL, status);
    let _ = app.handle(tab(event::Status::Captured)).unwrap();
    assert_eq!(app.ws.active_id, Some(first));
    let _ = app.handle(tab(event::Status::Ignored)).unwrap();
    assert_eq!(app.ws.active_id, Some(second_id));
    app.dialog = Some(Dialog::Search);
    let _ = app
        .handle(press(
            Key::Named(Named::Escape),
            keyboard::Modifiers::NONE,
            event::Status::Captured,
        ))
        .unwrap();
    assert!(app.dialog.is_none());
}

#[test]
fn reset_font_size_preserves_altgr_text_shortcuts() {
    use keyboard::Modifiers;
    let (mut app, _rx, _) = setup("unused");
    app.ws.font_size = 22.;
    let zero = |mods| press(Key::Character("0".into()), mods, event::Status::Ignored);
    let _ = app
        .handle(zero(Modifiers::COMMAND | Modifiers::ALT))
        .unwrap();
    assert_eq!(app.ws.font_size, 22.);
    let _ = app.handle(zero(Modifiers::COMMAND)).unwrap();
    assert_eq!(app.ws.font_size, Workspace::default().font_size);
}

#[cfg(unix)]
#[test]
fn search_keys_navigate_without_sending_enter_to_the_pty() {
    use keyboard::Modifiers;
    let (mut app, mut rx, id) = setup("/bin/sh");
    app.start(&id).unwrap();
    wait_ready(&mut app, &mut rx);
    // Split the marker in the command so terminal echo cannot count as a hit.
    app.run()
        .unwrap()
        .send(
            "printf 'tm%s tm%s\\n' FIND FIND; read -r input; printf 'guard_%s\\n' \"$input\"\r"
                .into(),
        )
        .unwrap();
    wait_for(&app, "tmFIND tmFIND");
    let _ = app.open(Dialog::Find);
    let _ = app.handle(Msg::Field(0, "tmFIND".into())).unwrap();
    for (mods, n) in [
        (Modifiers::NONE, 2),
        (Modifiers::NONE, 1),
        (Modifiers::SHIFT, 2),
    ] {
        let _ = app
            .handle(press(
                Key::Named(Named::Enter),
                mods,
                event::Status::Ignored,
            ))
            .unwrap();
        assert_eq!(
            app.find_result,
            Some(search::Matches {
                current: n,
                total: 2
            })
        );
    }
    let _ = app.handle(Msg::Field(0, "absent".into())).unwrap();
    assert!(app.find_result.is_none());
    assert!(app
        .run()
        .unwrap()
        .screen
        .lock()
        .unwrap()
        .term
        .selection
        .is_none());
    let _ = app.handle(Msg::Close).unwrap();
    app.run().unwrap().send("ok\r".into()).unwrap();
    wait_for(&app, "guard_ok");
    app.stop(&id);
}

#[test]
fn switcher_prefers_last_terminal_and_preserves_workspace_order() {
    let (mut app, _rx, first) = setup("unused");
    let second = Definition::new("Backend".into(), "/api".into());
    let third = Definition::new("Tools".into(), "/tools".into());
    app.ws.put(second.clone()).unwrap();
    app.ws.put(third.clone()).unwrap();
    app.select(&third.id).unwrap();
    app.select(&second.id).unwrap();
    app.ws.collapsed.push("Tools".into());
    let _ = app.open(Dialog::Search);
    let _ = app.handle(Msg::Submit).unwrap();
    assert_eq!(app.ws.active_id.as_ref(), Some(&third.id));
    assert!(app.ws.collapsed.is_empty());
    assert_eq!(app.ws.terminals[0].id, first);
    let _ = app.open(Dialog::Search);
    let _ = app.handle(Msg::Submit).unwrap();
    assert_eq!(app.ws.active_id.as_ref(), Some(&second.id));
    app.remove(&second.id).unwrap();
    assert_eq!(app.ws.active_id.as_ref(), Some(&third.id));
    app.remove(&third.id).unwrap();
    assert_eq!(app.ws.active_id, Some(first));
}

#[test]
fn switcher_handles_filter_changes_paging_and_removal() {
    let (mut app, _rx, first) = setup("unused");
    for i in 0..14 {
        let mut d = Definition::new("Tools".into(), format!("/projects/{i}"));
        d.name = format!("worker {i}");
        d.tags = vec!["build".into()];
        app.ws.put(d).unwrap();
    }
    let _ = app.open(Dialog::Search);
    let key = |n| {
        press(
            Key::Named(n),
            keyboard::Modifiers::NONE,
            event::Status::Ignored,
        )
    };
    let _ = app.handle(key(Named::PageDown)).unwrap();
    let _ = app.handle(key(Named::ArrowUp)).unwrap();
    let _ = app.handle(key(Named::Enter)).unwrap();
    assert_eq!(app.ws.active().unwrap().name, "worker 6");
    let _ = app.open(Dialog::Search);
    let _ = app.handle(Msg::Field(0, "no match".into())).unwrap();
    let _ = app.handle(key(Named::ArrowDown)).unwrap();
    let _ = app.handle(Msg::Submit).unwrap();
    assert!(matches!(app.dialog, Some(Dialog::Search)));
    let _ = app.handle(Msg::Field(0, "TOOLS build".into())).unwrap();
    let _ = app.handle(key(Named::ArrowUp)).unwrap();
    let selected = app.ws.terminals.last().unwrap().id.clone();
    app.remove(&first).unwrap();
    let _ = app.handle(Msg::Submit).unwrap();
    assert_eq!(app.ws.active_id, Some(selected));
    let _ = app.open(Dialog::Search);
    let _ = app.handle(key(Named::ArrowDown)).unwrap();
    let _ = app.handle(Msg::Field(0, "worker 1".into())).unwrap();
    let _ = app.handle(Msg::Submit).unwrap();
    assert_eq!(app.ws.active().unwrap().name, "worker 1");
}

#[cfg(unix)]
#[test]
fn background_bell_and_history_survive_switching() {
    use alacritty_terminal::grid::Scroll;
    let (mut app, mut rx, first) = setup("/bin/sh");
    let mut second = Definition::new("Tools".into(), "~".into());
    second.shell = "/bin/sh".into();
    app.ws.put(second.clone()).unwrap();
    app.start(&first).unwrap();
    app.start(&second.id).unwrap();
    wait_ready(&mut app, &mut rx);
    app.run()
        .unwrap()
        .send("awk 'BEGIN{for(i=0;i<100;i++) print i; print \"done_\" 100}'\r".into())
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !app
        .run()
        .unwrap()
        .screen
        .lock()
        .unwrap()
        .read(6)
        .contains("done_100")
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let offset = {
        let mut screen = app.run().unwrap().screen.lock().unwrap();
        screen.term.scroll_display(Scroll::Delta(10));
        screen.term.grid().display_offset()
    };
    assert_eq!(offset, 10);
    app.runs[&second.id]
        .send("printf '\\007'\r".into())
        .unwrap();
    while app.alert(&second.id) != Some(view::Alert::Bell) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    app.select(&second.id).unwrap();
    assert_eq!(app.alert(&second.id), None);
    assert!(!app.run().unwrap().activity.bell.load(Ordering::Relaxed));
    let _ = app.open(Dialog::Search);
    let _ = app.handle(Msg::Submit).unwrap();
    assert_eq!(app.ws.active_id, Some(first));
    assert_eq!(
        app.run()
            .unwrap()
            .screen
            .lock()
            .unwrap()
            .term
            .grid()
            .display_offset(),
        offset
    );
}

#[cfg(unix)]
#[test]
fn scrollback_keeps_visible_text_until_explicit_return() {
    use alacritty_terminal::{
        grid::Scroll,
        index::{Column, Line},
    };
    let (mut app, _rx, id) = setup("/bin/sh");
    let sessions = std::sync::Arc::new(pty::Terminals::default());
    let run = Run::start(
        app.ws.active().unwrap(),
        GridSize::new(878., 639., 14.),
        3000,
        sessions.clone(),
        app.sender.clone(),
    )
    .unwrap();
    app.runs.insert(id, run);
    let key = app.run().unwrap().key.clone();
    // The child waits for the reader to scroll before producing another burst.
    // Use raw PTY input through the shared session so this doesn't simulate
    // a user keystroke, which intentionally jumps back to the live prompt.
    app.run().unwrap().send("awk 'BEGIN{for(i=1;i<=160;i++) print i; print \"ready_\" 160}'; read -r go; printf 'more_%s\\n' \"$go\"\r".into()).unwrap();
    let wait = |app: &App, expected: &str| {
        let deadline = Instant::now() + Duration::from_secs(6);
        while !app
            .run()
            .unwrap()
            .screen
            .lock()
            .unwrap()
            .read(6)
            .contains(expected)
        {
            assert!(Instant::now() < deadline, "missing {expected}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait(&app, "ready_160");
    let offset = |app: &App| {
        app.run()
            .unwrap()
            .screen
            .lock()
            .unwrap()
            .term
            .grid()
            .display_offset()
    };
    let top = |app: &App| {
        let screen = app.run().unwrap().screen.lock().unwrap();
        let y = Line(-(screen.term.grid().display_offset() as i32));
        screen.term.bounds_to_string(
            alacritty_terminal::index::Point::new(y, Column(0)),
            alacritty_terminal::index::Point::new(y, Column(5)),
        )
    };
    for target in [50, 90, 60] {
        let _ = app.handle(Msg::Seek(key.clone(), target)).unwrap();
        assert_eq!(offset(&app), target);
    }
    let pinned = top(&app);
    assert!(!pinned.is_empty());
    sessions.get(&key).unwrap().write(b"123\r").unwrap();
    wait(&app, "more_123");
    assert!(offset(&app) > 60);
    assert_eq!(top(&app), pinned);
    let _ = app
        .handle(Msg::Scroll("old-run".into(), Scroll::Bottom))
        .unwrap();
    assert_eq!(top(&app), pinned);
    let _ = app
        .handle(Msg::Scroll(key.clone(), Scroll::Bottom))
        .unwrap();
    assert_eq!(offset(&app), 0);
}

#[cfg(unix)]
#[test]
fn resize_failure_can_retry_same_size_without_a_new_window_event() {
    let (mut app, mut rx, id) = setup("/bin/sh");
    app.start(&id).unwrap();
    wait_ready(&mut app, &mut rx);
    let run = app.run().unwrap();
    let key = run.key.clone();
    let original = run.size;
    let target = GridSize {
        cols: original.cols - 1,
        ..original
    };
    // Simulate the UI having requested a change which the PTY rejected.
    app.runs.get_mut(&id).unwrap().size = target;
    let _ = app
        .handle(Msg::Resized(key.clone(), original, Err("stale".into())))
        .unwrap();
    assert!(app.run().unwrap().resize_error.is_none());
    let _ = app
        .handle(Msg::Resized(key.clone(), target, Err("rejected".into())))
        .unwrap();
    let state = app.control("list", json!({})).unwrap();
    assert_eq!(state[0]["cols"], original.cols);
    assert_eq!(state[0]["requestedCols"], target.cols);
    assert_eq!(state[0]["resizeError"], "rejected");
    let _ = app.handle(Msg::Resize(key, target)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.run().unwrap().applied_size() != target {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.run().unwrap().resize_error.is_none());
}

#[cfg(unix)]
fn wait_for(app: &App, expected: &str) {
    let until = Instant::now() + Duration::from_secs(5);
    while !app
        .run()
        .unwrap()
        .screen
        .lock()
        .unwrap()
        .read(15)
        .contains(expected)
    {
        assert!(Instant::now() < until, "missing {expected}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(unix)]
#[test]
fn input_stays_ordered_and_bound_to_one_shell_instance() {
    let (mut app, mut rx, first) = setup("/bin/sh");
    let mut other = Definition::new(String::new(), "~".into());
    other.shell = "/bin/sh".into();
    other.name = "second".into();
    let second = other.id.clone();
    app.ws.put(other).unwrap();
    let prepare = |app: &mut App, rx: &mut UnboundedReceiver<Msg>, id: &str| {
        app.select(id).unwrap();
        app.start(id).unwrap();
        wait_ready(app, rx);
        let run = &app.runs[id];
        run.send("stty -echo; printf '\\033[?2004lready_%s\\n' OK; read -r input; printf 'got_<%s>\\n' \"$input\"\r".into()).unwrap();
        wait_for(app, "ready_OK");
        run.key.clone()
    };
    let paste = |s: &str| Paste::new(s.into()).unwrap().unwrap();
    let enter = || {
        press(
            Key::Named(Named::Enter),
            keyboard::Modifiers::NONE,
            event::Status::Ignored,
        )
    };
    let keypress = |key: &str| {
        let Msg::Key(event, _) = enter() else {
            unreachable!()
        };
        Msg::TerminalKey {
            key: key.into(),
            exited: false,
            event,
        }
    };
    let deliver = |app: &mut App, msg| {
        let _ = app.handle(msg).unwrap();
    };
    let a = prepare(&mut app, &mut rx, &first);
    let b = prepare(&mut app, &mut rx, &second);
    for msg in [
        Msg::Input(a.clone(), "ime".into()),
        Msg::Paste(a.clone(), paste("wrong")),
        keypress(&a),
        enter(),
        Msg::Paste(b.clone(), paste("中文🚀")),
        keypress(&b),
    ] {
        deliver(&mut app, msg);
    }
    wait_for(&app, "got_<中文🚀>");
    app.select(&first).unwrap();
    let stale = paste("wrong\n");
    deliver(&mut app, Msg::Paste(a.clone(), stale.clone()));
    assert!(matches!(app.dialog, Some(Dialog::ConfirmPaste(..))));
    app.select(&second).unwrap();
    assert!(app.dialog.is_none());
    app.select(&first).unwrap();
    deliver(&mut app, Msg::Paste(a.clone(), paste("wrong\n")));
    deliver(&mut app, Msg::ConfirmPaste(stale));
    deliver(&mut app, enter());
    deliver(&mut app, Msg::Submit);
    assert!(matches!(app.dialog, Some(Dialog::ConfirmPaste(..))));
    app.stop(&first);
    assert!(app.dialog.is_none());
    let new = prepare(&mut app, &mut rx, &first);
    assert_ne!(a, new);
    deliver(&mut app, keypress(&a));
    deliver(&mut app, Msg::Paste(a, paste("stale")));
    let approved = paste("approved\r\n");
    deliver(&mut app, Msg::Paste(new, approved.clone()));
    deliver(&mut app, Msg::ConfirmPaste(approved));
    assert!(app.dialog.is_none());
    wait_for(&app, "got_<approved>");
    app.stop(&first);
    app.stop(&second);
}

struct Scratch(std::path::PathBuf);
impl Scratch {
    fn attach(app: &mut App) -> Self {
        let dir = std::env::temp_dir().join(format!("tm-commit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        app.config_dir = dir.clone();
        app.file = WorkspaceFile::Writable(None);
        Self(dir)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn failed_metadata_commits_preserve_selection_pending_saves_and_startup() {
    let (mut app, _rx, first) = setup("unused");
    let dir = Scratch::attach(&mut app);
    let other = Definition::new("group".into(), "~".into());
    app.ws.put(other.clone()).unwrap();
    app.ws.collapsed.push(other.group.clone());
    app.save().unwrap();
    let release = gate(&app, &first);
    app.start(&first).unwrap();
    let key = app.starting[&first].key.clone();
    app.schedule_save();
    let scheduled = app.save_after;
    let old = json!(app.ws);
    let path = dir.0.join("workspace.json");
    let original = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"external edit").unwrap();
    for action in ["rename", "group", "tag", "close", "focus", "new"] {
        let id = if action == "focus" { &other.id } else { &first };
        assert!(app
            .control(action, json!({"id":id,"name":"new","tags":["new"]}))
            .is_err());
        assert_eq!(json!(app.ws), old);
        assert_eq!(app.save_after, scheduled);
        assert_eq!(app.starting.len(), 1);
        assert_eq!(app.starting[&first].key, key);
    }
    for dialog in [
        Dialog::New,
        Dialog::Edit(first.clone()),
        Dialog::Group(String::new()),
    ] {
        let _ = app.open(dialog);
        app.fields[0] = "unsaved".into();
        assert!(app.submit().is_err());
        assert_eq!(json!(app.ws), old);
        assert_eq!(app.starting.len(), 1);
        assert!(app.dialog.is_some());
        assert_eq!(app.fields[0], "unsaved");
    }
    let _ = app.open(Dialog::Delete(first.clone()));
    assert!(app.submit().is_err());
    assert_eq!(app.starting[&first].key, key);
    assert_eq!(std::fs::read(&path).unwrap(), b"external edit");
    std::fs::write(&path, original).unwrap();
    let _ = app.submit().unwrap();
    assert!(app.starting.is_empty());
    assert_eq!(app.ws.active_id, Some(other.id));
    assert_eq!(
        json!(app.ws),
        serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap()
    );
    release.send(()).unwrap();
}

#[test]
fn invalid_cli_creation_can_be_retried_without_leaving_definitions() {
    let (mut app, mut rx, _) = setup("unused");
    let dir = Scratch::attach(&mut app);
    let before = json!(app.ws);
    for _ in 0..2 {
        let (tx, reply) = mpsc::channel();
        let _ = app
            .handle(Msg::Request(
                "new".into(),
                json!({"name":"bad","group":"temp","cwd":dir.0.join("missing")}),
                tx,
            ))
            .unwrap();
        wait_ready(&mut app, &mut rx);
        assert!(reply.try_recv().unwrap()["error"].is_string());
        assert_eq!(json!(app.ws), before);
        assert!(app.runs.is_empty());
        assert!(std::fs::read_dir(&dir.0).unwrap().next().is_none());
    }
}

#[cfg(unix)]
#[test]
fn cli_creation_commits_only_after_start_and_merges_recent_edits() {
    let (mut app, mut rx, first) = setup("/bin/sh");
    let dir = Scratch::attach(&mut app);
    let args = json!({"name":"new","shell":"/bin/sh","cwd":dir.0});
    let block = dir.0.join("workspace.json.tmp");
    std::fs::create_dir(&block).unwrap();
    let (tx, reply) = mpsc::channel();
    let _ = app
        .handle(Msg::Request("new".into(), args.clone(), tx))
        .unwrap();
    wait_ready(&mut app, &mut rx);
    assert!(reply.recv_timeout(Duration::from_secs(5)).unwrap()["error"].is_string());
    assert!(app.runs.is_empty());
    assert_eq!(app.ws.active_id.as_ref(), Some(&first));
    assert_eq!(app.ws.terminals.len(), 1);
    assert!(!dir.0.join("workspace.json.bak").exists());
    std::fs::remove_dir(block).unwrap();

    // No Started message is dispatched until wait_ready pumps the event queue.
    let (tx, reply) = mpsc::channel();
    let _ = app.handle(Msg::Request("new".into(), args, tx)).unwrap();
    assert_eq!(app.ws.terminals.len(), 1);
    let other = Definition::new("latest".into(), "~".into());
    app.ws.put(other.clone()).unwrap();
    app.select(&other.id).unwrap();
    app.ws.font_size = 19.;
    wait_ready(&mut app, &mut rx);
    let reply = reply.try_recv().unwrap();
    let id = reply["id"].as_str().unwrap();
    assert!(app.runs.contains_key(id));
    assert_eq!(app.ws.terminals.len(), 3);
    assert_eq!(app.ws.active_id, Some(other.id));
    assert_eq!(app.ws.font_size, 19.);
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(dir.0.join("workspace.json")).unwrap())
            .unwrap(),
        json!(app.ws)
    );
    app.stop(id);
}

#[cfg(unix)]
#[test]
fn a_blocked_start_does_not_delay_another_shell_start_stop_or_restart() {
    let (mut app, mut rx, slow) = setup("/bin/sh");
    let mut fast = Definition::new(String::new(), "~".into());
    fast.shell = "/bin/sh".into();
    let id = fast.id.clone();
    app.ws.put(fast).unwrap();
    let release = gate(&app, &slow);
    let pending = request(&mut app, &slow, "start");
    let limit = Instant::now() + Duration::from_secs(4);
    let mut previous = None;
    for _ in 0..2 {
        let start = request(&mut app, &id, "start");
        while app.starting.contains_key(&id) {
            assert!(Instant::now() < limit, "unrelated launch stalled");
            if let Ok(msg) = rx.try_recv() {
                let _ = app.handle(msg).unwrap();
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(start.try_recv().unwrap()["ok"], true);
        let run = &app.runs[&id];
        assert_ne!(previous.as_ref(), Some(&run.key));
        previous = Some(run.key.clone());
        app.select(&id).unwrap();
        app.control(
            "send",
            json!({"id":id,"text":"printf 'live_%s\\n' OK","enter":true}),
        )
        .unwrap();
        wait_for(&app, "live_OK");
        let reply = request(&mut app, &id, "stop");
        assert_eq!(
            reply
                .recv_timeout(limit.saturating_duration_since(Instant::now()))
                .unwrap()["ok"],
            true
        );
        assert!(!app.runs.contains_key(&id));
    }
    assert!(pending.try_recv().is_err());
    release.send(()).unwrap();
    wait_ready(&mut app, &mut rx);
    assert_eq!(pending.try_recv().unwrap()["ok"], true);
}

#[test]
fn stop_reply_and_restart_wait_for_same_terminal_cleanup_only() {
    let (mut app, mut rx, id) = setup("tm-nonexistent-shell-for-testing");
    let (release, blocked) = mpsc::channel();
    app.lifecycle.cleanup(&id, move || {
        let _ = blocked.recv_timeout(Duration::from_secs(5));
    });
    let stop = request(&mut app, &id, "stop");
    let start = request(&mut app, &id, "start");
    let (tx, other) = mpsc::channel();
    app.lifecycle.cleanup("other", move || {
        tx.send(()).unwrap();
    });
    other.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(stop.try_recv().is_err());
    assert!(start.try_recv().is_err());
    assert!(rx.try_recv().is_err());
    release.send(()).unwrap();
    wait_ready(&mut app, &mut rx);
    assert_eq!(stop.try_recv().unwrap()["ok"], true);
    assert!(start.try_recv().unwrap()["error"].is_string());
}

#[test]
fn queued_cancel_and_stop_reply_do_not_need_a_free_launch_slot() {
    let (mut app, _rx, id) = setup("unused");
    let a = gate(&app, "blocked-a");
    let b = gate(&app, "blocked-b");
    for _ in 0..20 {
        let start = request(&mut app, &id, "start");
        let stop = request(&mut app, &id, "stop");
        assert_eq!(start.try_recv().unwrap()["error"], "启动已取消");
        assert_eq!(
            stop.recv_timeout(Duration::from_secs(2)).unwrap()["ok"],
            true
        );
    }
    assert!(app.starting.is_empty());
    a.send(()).unwrap();
    b.send(()).unwrap();
}

#[cfg(unix)]
#[test]
fn keyboard_negotiation_reaches_raw_pty_and_restores_legacy_input() {
    use keyboard::Modifiers;
    let (mut app, mut rx, id) = setup("/bin/sh");
    app.start(&id).unwrap();
    wait_ready(&mut app, &mut rx);
    let key = app.runs[&id].key.clone();
    let deliver = |app: &mut App, k, m| {
        let Msg::Key(event, _) = press(k, m, event::Status::Captured) else {
            unreachable!()
        };
        let _ = app
            .handle(Msg::TerminalKey {
                key: key.clone(),
                exited: false,
                event,
            })
            .unwrap();
    };
    // The terminal answers the mode query before any simulated keypress.
    let bytes = b"\x1b[?1u\x1b[13;2u\x1b[99;5u\t";
    let cmd = format!("stty raw -echo; printf '\\033[>1u\\033[?uready_%s' ON; dd bs=1 count={} 2>/dev/null | od -An -tx1 | tr -d '[:space:]'; printf '\\033[<uready_%s' OFF; dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d '[:space:]'; stty sane\r",bytes.len());
    app.runs[&id].send(cmd).unwrap();
    wait_for(&app, "ready_ON");
    deliver(&mut app, Key::Named(Named::Enter), Modifiers::SHIFT);
    deliver(&mut app, Key::Character("c".into()), Modifiers::CTRL);
    deliver(&mut app, Key::Named(Named::Tab), Modifiers::NONE);
    let hex = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    wait_for(&app, &format!("{hex}ready_OFF"));
    deliver(&mut app, Key::Named(Named::Enter), Modifiers::SHIFT);
    wait_for(&app, "ready_OFF0a");
    app.stop(&id);
}

#[cfg(unix)]
#[test]
fn focus_reports_follow_window_dialog_and_terminal_ownership() {
    use alacritty_terminal::{
        grid::Scroll,
        index::{Column, Line, Point, Side},
        selection::{Selection, SelectionType},
    };
    let (mut app, mut rx, first) = setup("/bin/sh");
    let mut other = Definition::new(String::new(), "~".into());
    other.shell = "/bin/sh".into();
    let second = other.id.clone();
    app.ws.put(other).unwrap();
    app.start(&first).unwrap();
    app.start(&second).unwrap();
    wait_ready(&mut app, &mut rx);
    let key = app.runs[&first].key.clone();
    let deliver = |app: &mut App, msg| {
        let _ = app.handle(msg).unwrap();
    };
    let expected = b"\x1b[O\x1b[I\x1b[O\x1b[I\x1b[O\x1b[I!";
    let command = format!("awk 'BEGIN{{for(i=0;i<100;i++) print i}}'; stty raw -echo; printf '\\033[?1004hready_%s' FIRST; dd bs=1 count={} 2>/dev/null | od -An -tx1 | tr -d '[:space:]'; printf '\\033[?1004lreset_%s' OK; dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d '[:space:]'; stty sane\r",expected.len());
    app.runs[&first].send(command).unwrap();
    app.runs[&second].send("stty raw -echo; printf '\\033[?1004lready_%s' SECOND; dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d '[:space:]'; stty sane\r".into()).unwrap();
    wait_for(&app, "ready_FIRST");
    {
        let mut screen = app.runs[&first].screen.lock().unwrap();
        screen.term.scroll_display(Scroll::Delta(10));
        let point = Point::new(Line(0), Column(0));
        let mut selection = Selection::new(SelectionType::Simple, point, Side::Left);
        selection.update(point, Side::Right);
        screen.term.selection = Some(selection);
    }
    // Repeated window events and switching while unfocused must not produce
    // additional reports. Stale IME and paste messages are ignored too.
    for msg in [
        Msg::WindowFocus(false),
        Msg::WindowFocus(false),
        Msg::Input(key.clone(), "stale".into()),
        Msg::Paste(key.clone(), Paste::new("bad".into()).unwrap().unwrap()),
        Msg::Select(second.clone()),
        Msg::Select(first.clone()),
        Msg::Open(Dialog::Search),
        Msg::WindowFocus(true),
        Msg::Close,
        Msg::WindowFocus(true),
        Msg::Select(first.clone()),
        Msg::Open(Dialog::Find),
        Msg::Close,
        Msg::Select(second.clone()),
    ] {
        deliver(&mut app, msg);
    }
    wait_for(&app, "ready_SECOND");
    let rows = app.control("list", json!({})).unwrap();
    assert_eq!(rows[0]["focusReporting"], true);
    assert_eq!(rows[0]["focused"], false);
    assert_eq!(rows[1]["focusReporting"], false);
    assert_eq!(rows[1]["focused"], true);
    let other_key = app.runs[&second].key.clone();
    deliver(&mut app, Msg::Input(other_key, "!".into()));
    wait_for(&app, "ready_SECOND21");
    let reply = request(&mut app, &first, "focus");
    assert_eq!(reply.try_recv().unwrap()["ok"], true);
    {
        let screen = app.runs[&first].screen.lock().unwrap();
        assert_eq!(screen.term.grid().display_offset(), 10);
        assert!(screen.term.selection.is_some());
    }
    deliver(&mut app, Msg::Input(key.clone(), "!".into()));
    let hex = expected
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    wait_for(&app, &format!("{hex}reset_OK"));
    deliver(&mut app, Msg::WindowFocus(false));
    let rows = app.control("list", json!({})).unwrap();
    assert_eq!(rows[0]["active"], true);
    assert_eq!(rows[0]["focused"], false);
    assert_eq!(rows[0]["focusReporting"], false);
    deliver(&mut app, Msg::WindowFocus(true));
    deliver(&mut app, Msg::Input(key, "!".into()));
    wait_for(&app, "reset_OK21");
    app.stop(&first);
    app.stop(&second);
}

#[cfg(unix)]
#[test]
fn focus_is_restored_before_confirmed_paste() {
    let (mut app, mut rx, id) = setup("/bin/sh");
    app.start(&id).unwrap();
    wait_ready(&mut app, &mut rx);
    let run = &app.runs[&id];
    let key = run.key.clone();
    run.send("stty raw -echo; printf '\\033[?1004h\\033[?2004lready_%s' ON; dd bs=1 count=8 2>/dev/null | od -An -tx1 | tr -d '[:space:]'; printf '\\033[?1004l'; stty sane\r".into()).unwrap();
    wait_for(&app, "ready_ON");
    let paste = Paste::new("A\n".into()).unwrap().unwrap();
    let _ = app.handle(Msg::Paste(key, paste.clone())).unwrap();
    assert!(matches!(app.dialog, Some(Dialog::ConfirmPaste(..))));
    let _ = app.handle(Msg::ConfirmPaste(paste)).unwrap();
    // FocusOut, FocusIn, A, CR.
    wait_for(&app, "ready_ON1b5b4f1b5b49410d");
    app.stop(&id);
}

#[cfg(unix)]
#[test]
fn focus_wait_observes_actual_keyboard_ownership_and_keeps_control_available() {
    let (mut app, mut rx, id) = setup("/bin/sh");
    let _ = app.handle(Msg::WindowFocus(false)).unwrap();
    let stopped = request(&mut app, &id, "focus-wait");
    assert!(stopped.try_recv().unwrap()["error"].is_string());
    app.start(&id).unwrap();
    wait_ready(&mut app, &mut rx);
    let first = request(&mut app, &id, "focus-wait");
    let second = request(&mut app, &id, "focus-wait");
    assert!(first.try_recv().is_err());
    assert!(request(&mut app, &id, "focus-wait").try_recv().unwrap()["error"].is_string());
    let row = &request(&mut app, &id, "list").try_recv().unwrap()[0];
    assert_eq!(row["active"], true);
    assert_eq!(row["focused"], false);
    let _ = app.handle(Msg::Open(Dialog::Search)).unwrap();
    let _ = app.handle(Msg::WindowFocus(true)).unwrap();
    assert!(second.try_recv().is_err());
    let _ = app.handle(Msg::Close).unwrap();
    for reply in [first, second, request(&mut app, &id, "focus-wait")] {
        assert_eq!(
            reply.try_recv().unwrap(),
            json!({"id":id,"ok":true,"focused":true})
        );
    }
    assert!(app.focus_waits.is_empty());
}

#[cfg(unix)]
#[test]
fn focus_wait_timeout_switch_and_restart_never_acknowledge_a_different_run() {
    let (mut app, mut rx, id) = setup("/bin/sh");
    let other = Definition::new(String::new(), "~".into());
    app.ws.put(other.clone()).unwrap();
    app.start(&id).unwrap();
    wait_ready(&mut app, &mut rx);
    let _ = app.handle(Msg::WindowFocus(false)).unwrap();
    let timeout = request(&mut app, &id, "focus-wait");
    app.resolve_focus_waits(Instant::now() + Duration::from_secs(4));
    let failed = timeout.try_recv().unwrap();
    assert_eq!(failed["focused"], false);
    assert_eq!(failed["ok"], false);
    assert_eq!(app.ws.active_id.as_ref(), Some(&id));
    assert!(app.runs.contains_key(&id));
    let switched = request(&mut app, &id, "focus-wait");
    let _ = app.handle(Msg::Select(other.id.clone())).unwrap();
    assert!(switched.try_recv().unwrap()["error"].is_string());
    let old = request(&mut app, &id, "focus-wait");
    let original = app.runs[&id].key.clone();
    app.stop(&id);
    app.start(&id).unwrap();
    wait_ready(&mut app, &mut rx);
    assert_ne!(app.runs[&id].key, original);
    let _ = app.handle(Msg::WindowFocus(true)).unwrap();
    assert_eq!(old.try_recv().unwrap()["focused"], false);
    assert!(app.focus_waits.is_empty());
}

#[cfg(unix)]
#[test]
fn list_remains_responsive_while_read_waits_for_a_busy_background_grid() {
    let (mut app, mut rx, id) = setup("/bin/sh");
    let other = Definition::new("other".into(), "~".into());
    app.ws.put(other.clone()).unwrap();
    app.start(&id).unwrap();
    wait_ready(&mut app, &mut rx);
    app.runs[&id]
        .send("printf '\\033[?1004hready_%s' LIST\r".into())
        .unwrap();
    wait_for(&app, "ready_LIST");
    let _ = app.handle(Msg::Select(other.id.clone())).unwrap();
    let tx = app.sender.clone();
    let args = json!({"id":id,"lines":10});
    let reader = std::thread::spawn(move || control::dispatch(&tx, "read".into(), args));
    let until = Instant::now() + Duration::from_secs(3);
    let read = loop {
        if let Ok(msg @ Msg::Read(..)) = rx.try_recv() {
            break msg;
        }
        assert!(Instant::now() < until, "read was never dispatched");
        std::thread::sleep(Duration::from_millis(1));
    };
    let screen = app.runs[&id].screen.clone();
    let (ready, locked) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _guard = screen.lock().unwrap();
        ready.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(1)).is_ok()
    });
    locked.recv().unwrap();
    let start = Instant::now();
    let _ = app.handle(read).unwrap();
    assert!(!reader.is_finished());
    let rows = request(&mut app, &id, "list").try_recv().unwrap();
    let elapsed = start.elapsed();
    let _ = release.send(());
    assert!(
        worker.join().unwrap(),
        "list waited for the grid for {elapsed:?}"
    );
    let result = reader.join().unwrap();
    assert!(result["text"].as_str().unwrap().contains("ready_LIST"));
    assert_eq!(rows[0]["focusReporting"], true);
    assert_eq!(rows[0]["active"], false);
    assert_eq!(rows[1]["active"], true);
}

#[cfg(unix)]
#[test]
fn read_target_survives_restart_without_following_the_new_shell() {
    let (mut app, mut rx, id) = setup("/bin/sh");
    let args = json!({"id":id,"lines":10});
    assert!(app.read_target(&args).is_err());
    app.start(&id).unwrap();
    wait_ready(&mut app, &mut rx);
    app.runs[&id].send("printf 'old_%s' A\r".into()).unwrap();
    wait_for(&app, "old_A");
    let (tx, reply) = mpsc::channel();
    let _ = app.handle(Msg::Read(args.clone(), tx)).unwrap();
    let old = reply.try_recv().unwrap().unwrap();
    app.stop(&id);
    app.start(&id).unwrap();
    wait_ready(&mut app, &mut rx);
    app.runs[&id].send("printf 'new_%s' B\r".into()).unwrap();
    wait_for(&app, "new_B");
    let text = old.read();
    let text = text["text"].as_str().unwrap();
    assert!(text.contains("old_A"));
    assert!(!text.contains("new_B"));
    let new = app.read_target(&args).unwrap().read();
    assert!(new["text"].as_str().unwrap().contains("new_B"));
}

#[test]
fn archive_round_trip_keeps_metadata_and_excludes_archived_from_navigation() {
    let (mut app, _rx, id) = setup("unused");
    let dir = Scratch::attach(&mut app);
    let other = Definition::new("other".into(), "~".into());
    app.ws.put(other.clone()).unwrap();
    let _ = app.update(Msg::Pin(id.clone()));
    let _ = app.open(Dialog::Edit(id.clone()));
    app.fields[0] = "project".into();
    app.fields[1] = "work".into();
    app.fields[4] = "api".into();
    let _ = app.submit().unwrap();
    assert!(app.ws.active().unwrap().pinned);
    let _ = app.open(Dialog::Archive(id.clone(), None));
    let _ = app.submit().unwrap();
    assert_eq!(app.ws.active_id.as_ref(), Some(&other.id));
    assert!(app.ws.resolve(&id).is_err());
    assert!(app.switcher.results(&app.ws, "project").is_empty());
    assert_eq!(
        app.control("list", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(app.start(&id).is_err());
    let path = dir.0.join("workspace.json");
    let saved = Workspace::decode(&std::fs::read(&path).unwrap()).unwrap();
    assert!(saved.archived[0].matches("work api project"));
    app.ws.group("work", "renamed", vec![]).unwrap();
    let _ = app.update(Msg::Filter(sidebar::Filter::Running));
    let _ = app.handle(Msg::Unarchive(id.clone())).unwrap();
    assert_eq!(app.filter, sidebar::Filter::All);
    assert!(!app.runs.contains_key(&id) && !app.starting.contains_key(&id));
    let saved = Workspace::decode(&std::fs::read(path).unwrap()).unwrap();
    assert!(saved.archived.is_empty());
    let restored = saved.active().unwrap();
    assert_eq!(restored.id, id);
    assert!(restored.pinned && restored.matches("renamed api project"));
}

#[test]
fn archive_frees_a_slot_and_failed_restore_preserves_the_archive() {
    let (mut app, _rx, id) = setup("unused");
    let _dir = Scratch::attach(&mut app);
    let _ = app.open(Dialog::Archive(id.clone(), None));
    let _ = app.submit().unwrap();
    assert!(app.ws.active_id.is_none());
    for _ in 0..128 {
        app.ws
            .put(Definition::new(String::new(), "~".into()))
            .unwrap();
    }
    assert!(app.handle(Msg::Unarchive(id.clone())).is_err());
    assert_eq!(app.ws.archived[0].id, id);
    assert_eq!(app.ws.terminals.len(), 128);
    let mut data = json!(app.ws);
    data["archived"][0]["id"] = data["terminals"][0]["id"].clone();
    assert!(Workspace::decode(&serde_json::to_vec(&data).unwrap()).is_err());
}

#[cfg(unix)]
#[test]
fn archive_confirmation_guards_live_instance_and_saves_before_stopping() {
    let (mut app, mut rx, id) = setup("/bin/sh");
    let dir = Scratch::attach(&mut app);
    app.save().unwrap();
    app.start(&id).unwrap();
    wait_ready(&mut app, &mut rx);
    let _ = app.open(Dialog::Archive(id.clone(), app.instance(&id)));
    let _ = app.handle(Msg::Close).unwrap();
    assert!(app.runs.contains_key(&id));
    let _ = app.open(Dialog::Archive(id.clone(), app.instance(&id)));
    app.stop(&id);
    app.start(&id).unwrap();
    wait_ready(&mut app, &mut rx);
    assert!(app.submit().is_err());
    let key = app.instance(&id);
    let _ = app.open(Dialog::Archive(id.clone(), key.clone()));
    let path = dir.0.join("workspace.json");
    let data = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"external").unwrap();
    assert!(app.submit().is_err());
    assert_eq!(app.instance(&id), key);
    assert!(app.ws.archived.is_empty());
    std::fs::write(&path, data).unwrap();
    let _ = app.submit().unwrap();
    assert!(!app.runs.contains_key(&id));
    assert_eq!(app.ws.archived[0].id, id);
}

#[test]
fn filters_include_pending_starts_and_reveal_hidden_selections() {
    let (mut app, _rx, id) = setup("unused");
    let other = Definition::new("tools".into(), "~".into());
    app.ws.put(other.clone()).unwrap();
    app.ws.collapsed.push(other.group.clone());
    let release = gate(&app, &id);
    app.start(&id).unwrap();
    let _ = app.update(Msg::Filter(sidebar::Filter::Stopped));
    assert!(app.visible(&other.id) && !app.visible(&id));
    let _ = app.update(Msg::Filter(sidebar::Filter::Running));
    assert!(app.visible(&id) && !app.visible(&other.id));
    let _ = app.update(Msg::Select(other.id));
    assert_eq!(app.filter, sidebar::Filter::All);
    assert!(app.ws.collapsed.is_empty());
    app.stop(&id);
    release.send(()).unwrap();
}
