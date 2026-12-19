use crate::{engine::Screen, json, pty, App, Definition, Msg, Sender, Value};

use std::{
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

// Resolve the exact run on the UI thread. The existing RPC worker waits for
// the grid and builds the reply without scheduling a new thread per read.
pub(super) struct ReadTarget {
    id: String,
    screen: Arc<Mutex<Screen>>,
    lines: i32,
}

impl ReadTarget {
    pub(super) fn read(self) -> Value {
        let text = match self.screen.lock() {
            Ok(screen) => screen.read(self.lines),
            Err(_) => return json!({"error":"终端屏幕状态异常"}),
        };
        json!({"id":self.id,"text":text})
    }
}

pub(super) fn dispatch(tx: &Sender, action: String, args: Value) -> Value {
    let timeout = Duration::from_secs(10);
    if action == "read" {
        let (reply, rx) = mpsc::channel();
        let _ = tx.unbounded_send(Msg::Read(args, reply));
        return match rx.recv_timeout(timeout) {
            Ok(Ok(target)) => target.read(),
            Ok(Err(error)) => json!({"error":error}),
            Err(_) => json!({"error":"读取终端超时或窗口已关闭"}),
        };
    }
    let (reply, rx) = mpsc::channel();
    let _ = tx.unbounded_send(Msg::Request(action, args, reply));
    rx.recv_timeout(timeout)
        .unwrap_or_else(|_| json!({"error":"操作等待超时，请用 tmctl list 确认终端状态后再重试"}))
}

pub(super) struct FocusWait {
    key: String,
    deadline: Instant,
    reply: mpsc::Sender<Value>,
    response: Value,
}

impl App {
    pub(super) fn read_target(&self, args: &Value) -> Result<ReadTarget, String> {
        let id = self.ws.resolve(args["id"].as_str().unwrap_or_default())?.id;
        let run = self.runs.get(&id).ok_or("终端未启动")?;
        Ok(ReadTarget {
            id,
            screen: run.screen.clone(),
            lines: args["lines"].as_u64().unwrap_or(100).clamp(1, 1000) as i32,
        })
    }

    pub(super) fn wait_for_focus(&mut self, reply: mpsc::Sender<Value>, response: Value) {
        let key = self
            .run()
            .expect("focus-wait validated the selected run")
            .key
            .clone();
        self.focus_waits.push(FocusWait {
            key,
            deadline: Instant::now() + Duration::from_secs(3),
            reply,
            response,
        });
    }

    pub(super) fn resolve_focus_waits(&mut self, now: Instant) {
        let focused = self.terminal_focused();
        let current = self
            .ws
            .active_id
            .as_ref()
            .and_then(|id| self.runs.get(id))
            .filter(|r| r.exit.is_none());
        self.focus_waits.retain_mut(|pending| {
            let error = if !current.is_some_and(|run| run.key == pending.key) {
                Some("目标终端已切换、停止或重启")
            } else if now >= pending.deadline {
                Some("终端已选中，但未获得键盘焦点，请检查窗口、系统锁屏和弹窗")
            } else if focused {
                None
            } else {
                return true;
            };
            if let Some(reason) = error {
                pending.response["error"] = json!(reason);
                pending.response["ok"] = json!(false);
            }
            pending.response["focused"] = json!(error.is_none());
            let _ = pending.reply.send(pending.response.take());
            false
        });
    }

    pub(super) fn control(&mut self, action: &str, args: Value) -> Result<Value, String> {
        let string = |key: &str| args[key].as_str().unwrap_or("").to_owned();
        let tags = || {
            args["tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        };
        if action == "list" {
            return Ok(Value::Array(
                self.ws
                    .terminals
                    .iter()
                    .map(|d| {
                        let mut row = json!(d);
                        let run = self.runs.get(&d.id);
                        row["status"] = json!(match run {
                            None if self.starting.contains_key(&d.id) => "starting",
                            None => "stopped",
                            Some(r) if r.exit.is_some() => "exited",
                            Some(_) => "running",
                        });
                        if let Some(r) = run {
                            row["pid"] = json!(r.pid);
                            let size = r.applied_size();
                            row["cols"] = json!(size.cols);
                            row["rows"] = json!(size.rows);
                            row["exitCode"] = json!(r.exit);
                            if let Some(error) = &r.resize_error {
                                row["resizeError"] = json!(error);
                                row["requestedCols"] = json!(r.size.cols);
                                row["requestedRows"] = json!(r.size.rows);
                            }
                        }
                        let active = self.ws.active_id.as_ref() == Some(&d.id);
                        row["active"] = json!(active);
                        row["focused"] = json!(
                            active
                                && self.terminal_focused()
                                && run.is_some_and(|r| r.exit.is_none())
                        );
                        row["focusReporting"] = json!(run.is_some_and(|r| r.focus_reporting()));
                        row
                    })
                    .collect(),
            ));
        }
        if !self.file.writable() && matches!(action, "new" | "rename" | "group" | "tag" | "close") {
            return Err("工作空间尚未启用保存，请先在窗口中检查配置或恢复备份".into());
        }
        if action == "new" {
            let mut d = Definition::new(string("group"), string("cwd"));
            d.name = string("name");
            d.tags = tags();
            d.shell = args["shell"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(pty::default_shell);
            let mut draft = self.ws.clone();
            draft.put(d.clone())?;
            let d = draft.resolve(&d.id)?;
            self.file.check_current(&self.config_dir)?;
            self.queue_start(d.clone(), true);
            return Ok(json!(d));
        }
        let mut d = self.ws.resolve(&string("id"))?;
        let id = d.id.clone();
        match action {
            "start" => self.start(&id)?,
            "focus" | "focus-wait" => {
                if action == "focus-wait" {
                    if !self.runs.get(&id).is_some_and(|r| r.exit.is_none()) {
                        return Err("目标终端未运行，请先启动".into());
                    }
                    // Keep a control worker available for list/stop during a wait.
                    if self.focus_waits.len() >= 2 {
                        return Err("已有两个焦点请求正在等待，请稍后重试".into());
                    }
                }
                let mut next = self.ws.clone();
                next.activate(&d);
                let same = next.active_id == self.ws.active_id;
                self.commit(next)?;
                if same {
                    self.selected(false);
                }
            }
            "send" => {
                let mut data = string("text");
                if args["enter"] == true {
                    data.push('\r')
                }
                self.runs.get(&id).ok_or("终端未运行")?.send(data)?;
                return Ok(json!({"ok":true,"id":id}));
            }
            "rename" | "group" | "tag" => {
                match action {
                    "rename" => d.name = string("name"),
                    "group" => d.group = string("name"),
                    _ => d.tags = tags(),
                }
                let mut next = self.ws.clone();
                next.put(d)?;
                self.commit(next)?;
            }
            "stop" => self.stop(&id),
            "close" => self.remove(&id)?,
            _ => return Err("未知操作".into()),
        }
        Ok(json!({"ok":true,"id":id}))
    }
}
