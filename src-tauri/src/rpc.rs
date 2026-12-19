use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex,
    },
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiRequest {
    pub request_id: String,
    pub action: String,
    pub args: Value,
}

#[derive(Default)]
pub struct Pending {
    pub requests: Mutex<HashMap<String, mpsc::Sender<Value>>>,
    pub ready: AtomicBool,
}

pub fn start(app: AppHandle) -> Result<(), String> {
    super::transport::start(1, move |request| {
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = mpsc::channel();
        let pending = app.state::<Pending>();
        if !pending.ready.load(Ordering::Acquire) {
            return json!({"error":"Application is starting; retry shortly"});
        }
        pending.requests.lock().unwrap().insert(id.clone(), tx);
        let event = UiRequest {
            request_id: id.clone(),
            action: request.action,
            args: request.args,
        };
        let result = if app.emit_to("main", "control-request", event).is_ok() {
            rx.recv_timeout(Duration::from_secs(10))
                .unwrap_or_else(|_| json!({"error":"界面未响应，请确认应用窗口已就绪"}))
        } else {
            json!({"error":"无法连接应用界面"})
        };
        pending.requests.lock().unwrap().remove(&id);
        result
    })
}
