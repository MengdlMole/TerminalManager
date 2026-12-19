//! Serialize PTY work per terminal, with capacity reserved for both launch and cleanup.
//! Each start has an independent run key. Cancelling or replacing it invalidates
//! its result even when the OS has already started creating the child.
use crate::{
    engine::{GridSize, Run},
    json,
    model::Definition,
    Msg, Sender, Value,
};
use std::{
    collections::{HashMap, VecDeque},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Condvar, Mutex,
    },
    thread,
};

type Job = Box<dyn FnOnce() + Send>;
const WORKERS: usize = 3;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Launch,
    Cleanup,
}

#[derive(Default)]
struct Queue {
    // Keep the entry while a job runs, even when it has no successors yet.
    by_id: HashMap<String, VecDeque<(Kind, Job)>>,
    ready: VecDeque<String>,
    running: [usize; 2],
    closing: bool,
}

impl Queue {
    fn take(&mut self) -> Option<(String, Kind, Job)> {
        // A backlog of starts cannot occupy the last cleanup slot, or vice versa.
        let index = self.ready.iter().position(|id| {
            let kind = self.by_id[id][0].0;
            self.running[kind as usize] < WORKERS - 1
        })?;
        let id = self.ready.remove(index).unwrap();
        let (kind, job) = self.by_id.get_mut(&id).unwrap().pop_front().unwrap();
        self.running[kind as usize] += 1;
        Some((id, kind, job))
    }
    fn finish(&mut self, id: String, kind: Kind) {
        self.running[kind as usize] -= 1;
        if self.by_id[&id].is_empty() {
            self.by_id.remove(&id);
        } else {
            self.ready.push_back(id);
        }
    }
}

#[derive(Default)]
struct Scheduler {
    queue: Mutex<Queue>,
    changed: Condvar,
}
impl Scheduler {
    fn work(&self) {
        let mut queue = self.queue.lock().unwrap();
        loop {
            if let Some((id, kind, job)) = queue.take() {
                drop(queue);
                // Always release the terminal's slot, even if a backend panics.
                if catch_unwind(AssertUnwindSafe(job)).is_err() {
                    eprintln!("终端管理任务异常：{id}");
                }
                queue = self.queue.lock().unwrap();
                queue.finish(id, kind);
                self.changed.notify_all();
            } else if queue.closing && queue.by_id.is_empty() {
                return;
            } else {
                queue = self.changed.wait(queue).unwrap();
            }
        }
    }
}

pub struct Lifecycle {
    scheduler: Arc<Scheduler>,
    workers: Vec<thread::JoinHandle<()>>,
}
impl Lifecycle {
    pub fn new() -> Self {
        let scheduler = Arc::new(Scheduler::default());
        let mut workers = Vec::new();
        for i in 0..WORKERS {
            let worker = scheduler.clone();
            workers.push(
                thread::Builder::new()
                    .name(format!("pty-lifecycle-{i}"))
                    .spawn(move || worker.work())
                    .expect("无法启动终端管理线程"),
            );
        }
        Self { scheduler, workers }
    }
    fn enqueue(&self, id: &str, kind: Kind, job: Job) {
        let mut queue = self.scheduler.queue.lock().unwrap();
        if !queue.by_id.contains_key(id) {
            queue.ready.push_back(id.to_owned());
        }
        queue
            .by_id
            .entry(id.to_owned())
            .or_default()
            .push_back((kind, job));
        self.scheduler.changed.notify_one();
    }
    // Only the newest launch for an ID can still have a Pending handle.
    // Remove it before it takes a slot. An in-flight launch checks its flag.
    fn discard_waiting_launch(&self, id: &str) -> bool {
        let mut queue = self.scheduler.queue.lock().unwrap();
        let Some(jobs) = queue.by_id.get_mut(id) else {
            return false;
        };
        if !matches!(jobs.back(), Some((Kind::Launch, _))) {
            return false;
        }
        let discarded = jobs.pop_back();
        if jobs.is_empty() {
            if let Some(index) = queue.ready.iter().position(|key| key == id) {
                queue.ready.remove(index);
                queue.by_id.remove(id);
            }
        }
        drop(queue);
        drop(discarded);
        true
    }
    pub fn cleanup(&self, id: &str, job: impl FnOnce() + Send + 'static) {
        self.enqueue(id, Kind::Cleanup, Box::new(job));
    }
    pub(super) fn launch(&self, id: &str, job: impl FnOnce() + Send + 'static) {
        self.enqueue(id, Kind::Launch, Box::new(job));
    }
    pub fn start(&self, d: Definition, size: GridSize, history: usize, wake: Sender) -> Pending {
        let key = uuid::Uuid::new_v4().to_string();
        let id = d.id.clone();
        let (send, result) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let pending = Pending {
            key: key.clone(),
            result,
            cancelled: cancelled.clone(),
            early_exit: None,
            creation: None,
            replies: Vec::new(),
        };
        self.launch(&id, move || {
            if cancelled.load(Ordering::Acquire) {
                return;
            }
            // A slow cwd lookup must not hold the session lock used by other
            // terminals to acknowledge output. The workspace enforces the limit.
            let run = catch_unwind(AssertUnwindSafe(|| {
                Run::launch(&d, size, history, Arc::default(), wake.clone(), key.clone())
            }))
            .unwrap_or_else(|_| Err("终端启动线程异常".into()));
            if !cancelled.load(Ordering::Acquire) && send.send(run).is_ok() {
                let _ = wake.unbounded_send(Msg::Started(d.id, key));
            }
        });
        pending
    }
}
impl Drop for Lifecycle {
    fn drop(&mut self) {
        self.scheduler.queue.lock().unwrap().closing = true;
        self.scheduler.changed.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}
pub struct Pending {
    pub key: String,
    result: mpsc::Receiver<Result<Run, String>>,
    cancelled: Arc<AtomicBool>,
    // CLI creation stays private until the PTY starts and its definition commits.
    pub creation: Option<(Definition, Option<String>)>,
    pub early_exit: Option<(u32, Option<String>)>,
    pub replies: Vec<(mpsc::Sender<Value>, Value)>,
}
impl Pending {
    pub fn cancel(mut self, lifecycle: &Lifecycle, id: &str) {
        self.cancelled.store(true, Ordering::Release);
        self.reply(Some("启动已取消"));
        if !lifecycle.discard_waiting_launch(id) {
            // The result channel may already contain a live PTY.
            lifecycle.cleanup(id, move || drop(self));
        }
    }
    pub fn result(&self) -> Result<Run, String> {
        self.result
            .try_recv()
            .map_err(|_| "启动结果不可用".to_string())?
    }
    pub fn reply(&mut self, error: Option<&str>) {
        for (tx, ok) in self.replies.drain(..) {
            let _ = tx.send(match error {
                Some(e) => json!({"error":e}),
                None => ok,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn saturation_reserves_capacity_for_the_other_kind_and_drains_on_drop() {
        for (busy, free) in [(Kind::Launch, Kind::Cleanup), (Kind::Cleanup, Kind::Launch)] {
            let pool = Lifecycle::new();
            let (tx, started) = mpsc::channel();
            let mut releases = Vec::new();
            for n in 0..WORKERS {
                let (release, wait) = mpsc::channel::<()>();
                releases.push(release);
                let ready = tx.clone();
                pool.enqueue(
                    &n.to_string(),
                    busy,
                    Box::new(move || {
                        ready.send(n).unwrap();
                        let _ = wait.recv_timeout(Duration::from_secs(5));
                    }),
                );
            }
            let mut first: Vec<_> = (0..WORKERS - 1)
                .map(|_| started.recv_timeout(Duration::from_secs(2)).unwrap())
                .collect();
            first.sort_unstable();
            assert_eq!(first, (0..WORKERS - 1).collect::<Vec<_>>());
            pool.enqueue(
                "unrelated",
                free,
                Box::new(move || tx.send(WORKERS).unwrap()),
            );
            assert_eq!(
                started.recv_timeout(Duration::from_secs(2)).unwrap(),
                WORKERS
            );
            drop(releases);
            drop(pool);
            assert_eq!(started.try_recv().unwrap(), WORKERS - 1);
        }
    }

    #[test]
    fn same_id_jobs_keep_fifo_order_across_kinds_and_worker_panics() {
        let pool = Lifecycle::new();
        let (tx, rx) = mpsc::channel();
        for n in 0..100 {
            let tx = tx.clone();
            let kind = if n % 2 == 0 {
                Kind::Launch
            } else {
                Kind::Cleanup
            };
            pool.enqueue(
                "one",
                kind,
                Box::new(move || {
                    tx.send(n).unwrap();
                    assert_ne!(n, 42, "simulated backend failure");
                }),
            );
        }
        drop(pool);
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            (0..100).collect::<Vec<_>>()
        );
    }
}
