//! Shared loopback transport. Only authenticated local requests reach dispatch.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::Duration,
};

const MAX_REQUEST: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub struct Endpoint {
    pub port: u16,
    pub token: String,
}

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub token: String,
    pub action: String,
    pub args: Value,
}

pub fn start(
    workers: usize,
    dispatch: impl Fn(Request) -> Value + Send + Sync + 'static,
) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let endpoint = Endpoint {
        port: listener.local_addr().unwrap().port(),
        token: uuid::Uuid::new_v4().to_string(),
    };
    super::storage::atomic_write("control.json", &serde_json::to_vec(&endpoint).unwrap())?;
    // Desktop state is still mutated on the UI thread. A native CLI waiting
    // for PTY startup should not prevent list, send or stop on another terminal.
    let shared = std::sync::Arc::new((listener, endpoint, dispatch));
    for _ in 0..workers {
        let shared = shared.clone();
        thread::spawn(move || {
            let (listener, endpoint, dispatch) = &*shared;
            for stream in listener.incoming().flatten() {
                let _ = serve(stream, &endpoint.token, dispatch);
            }
        });
    }
    Ok(())
}

fn serve(
    mut stream: TcpStream,
    token: &str,
    dispatch: &impl Fn(Request) -> Value,
) -> Result<(), String> {
    use std::io::Read;
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new((&stream).take(MAX_REQUEST + 1))
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    if line.len() as u64 > MAX_REQUEST {
        return Err("request too large".into());
    }
    let response = match serde_json::from_str::<Request>(&line) {
        Ok(request) if request.token == token => dispatch(request),
        _ => json!({"error":"无效请求或凭据"}),
    };
    let mut body = serde_json::to_vec(&response).map_err(|e| e.to_string())?;
    body.push(b'\n');
    stream.write_all(&body).map_err(|e| e.to_string())
}
