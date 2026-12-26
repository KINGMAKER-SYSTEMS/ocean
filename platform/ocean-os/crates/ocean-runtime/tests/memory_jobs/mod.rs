//! A host that keeps jobs in memory, for tests. The daemon's own tests use it too.

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use ocean_protocol::Message;
use ocean_runtime::jobs::{Folder, Job, JobHost, Runner, Wait, What};
use ocean_runtime::{AgentToolResult, SteeringInbox};
use tokio_util::sync::CancellationToken;

pub struct Host {
    pub temp: tempfile::TempDir,
    pub next: AtomicI64,
    pub inbox: Arc<SteeringInbox>,
    pub news: Mutex<Option<Message>>,
    /// Set when the chat can wait, with whether it goes on by itself.
    pub woken: OnceLock<bool>,
    pub waits: Mutex<Vec<Wait>>,
    runner: Runner,
    /// The jobs that went on after their calls.
    detached: Arc<Mutex<Vec<(i64, CancellationToken)>>>,
}

impl Host {
    pub fn new(runner: Runner) -> Arc<Self> {
        Arc::new(Self {
            temp: tempfile::tempdir().unwrap(),
            next: AtomicI64::new(1),
            inbox: Arc::default(),
            news: Mutex::default(),
            woken: OnceLock::new(),
            waits: Mutex::default(),
            runner,
            detached: Arc::default(),
        })
    }

    pub fn folder(&self, number: i64) -> Folder {
        Folder::at(self.temp.path().join(number.to_string()))
    }

    /// Fires when a job that went on has ended.
    pub fn ended(&self, number: i64) -> CancellationToken {
        let detached = self.detached.lock().unwrap();
        let mut detached = detached.iter();
        detached.find(|job| job.0 == number).unwrap().1.clone()
    }
}

/// Whatever a test does, no command outlives it.
impl Drop for Host {
    fn drop(&mut self) {
        for number in 1..self.next.load(Ordering::SeqCst) {
            let folder = self.folder(number);
            if folder.path().exists() {
                let _ = folder.stop();
                let _ = folder.wait();
            }
        }
    }
}

struct MemoryJob {
    number: i64,
    folder: Folder,
    runner: Runner,
    ended: CancellationToken,
    detached: Arc<Mutex<Vec<(i64, CancellationToken)>>>,
}

#[async_trait]
impl JobHost for Host {
    async fn create(&self, _: &str, _: &str, _: &Path) -> Result<Option<Box<dyn Job>>, String> {
        let number = self.next.fetch_add(1, Ordering::SeqCst);
        let folder = self.folder(number);
        folder.create().unwrap();
        Ok(Some(Box::new(MemoryJob {
            number,
            folder,
            runner: self.runner.clone(),
            ended: CancellationToken::new(),
            detached: self.detached.clone(),
        })))
    }
    async fn message_arrived(&self) {
        self.inbox.message_arrived().await;
    }
    async fn list(&self) -> Result<String, String> {
        Ok("none".into())
    }
    async fn stop(&self, _: &str, _: i64) -> Result<String, String> {
        Err("none".into())
    }
    fn waits(&self) -> &[What] {
        self.woken.get().map_or(&[], |_| &What::ALL)
    }
    fn goes_on_by_itself(&self) -> bool {
        self.woken.get() == Some(&true)
    }
    async fn wait_for(&self, _: &str, wait: Wait, _: &Path) -> Result<AgentToolResult, String> {
        let result = AgentToolResult::text(wait.words());
        self.waits.lock().unwrap().push(wait);
        Ok(result)
    }
    async fn news(&self) -> Option<Message> {
        self.news.lock().unwrap().take()
    }
    async fn saved(&self, _: &[Message]) {}
}

#[async_trait]
impl Job for MemoryJob {
    fn number(&self) -> i64 {
        self.number
    }
    fn folder(&self) -> &Folder {
        &self.folder
    }
    async fn start(
        &mut self,
        command: Command,
        limit: Duration,
    ) -> Result<Option<Command>, String> {
        let Ok(mut child) = self.folder.start(&self.runner, &command, limit) else {
            return Ok(Some(command));
        };
        let (folder, ended) = (self.folder.clone(), self.ended.clone());
        std::thread::spawn(move || {
            folder.wait().unwrap();
            child.wait().unwrap();
            ended.cancel();
        });
        Ok(None)
    }
    fn ended(&self) -> CancellationToken {
        self.ended.clone()
    }
    fn returned(self: Box<Self>) {}
    async fn goes_on(self: Box<Self>) -> Result<(), String> {
        let job = (self.number, self.ended.clone());
        self.detached.lock().unwrap().push(job);
        Ok(())
    }
}
