//! Andamento dos trabalhos que não são cópias: checksums e exclusão segura.

use crate::{Issue, Kind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// Contadores que a interface lê enquanto o trabalho corre em outra thread.
#[derive(Debug, Default)]
pub struct Progress {
    pub files_total: AtomicU64,
    pub bytes_total: AtomicU64,
    pub files_done: AtomicU64,
    pub files_failed: AtomicU64,
    pub bytes_done: AtomicU64,
    cancelled: AtomicBool,
    paused: AtomicBool,
    text: Mutex<Text>,
}
#[derive(Debug, Default)]
struct Text {
    current: Option<PathBuf>,
    issues: Vec<Issue>,
}
impl Progress {
    fn text(&self) -> MutexGuard<'_, Text> {
        self.text.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Relaxed);
    }
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }
    pub fn pause(&self, on: bool) {
        self.paused.store(on, Relaxed);
    }
    pub fn paused(&self) -> bool {
        self.paused.load(Relaxed)
    }
    /// Arquivo em que alguma thread está agora.
    pub fn current(&self) -> Option<PathBuf> {
        self.text().current.clone()
    }
    pub fn issues(&self) -> Vec<Issue> {
        self.text().issues.clone()
    }
    /// Espera enquanto estiver pausado. `false` se foi cancelado.
    pub(crate) fn proceed(&self) -> bool {
        while self.paused() && !self.cancelled() {
            std::thread::sleep(Duration::from_millis(50));
        }
        !self.cancelled()
    }
    pub(crate) fn begin(&self, path: &Path) {
        self.text().current = Some(path.into());
    }
    pub(crate) fn note(&self, path: &Path, msg: impl Into<String>, kind: Kind) {
        self.text().issues.push(Issue { path: path.into(), msg: msg.into(), kind });
    }
    pub(crate) fn fail(&self, path: &Path, msg: impl Into<String>) {
        self.files_failed.fetch_add(1, Relaxed);
        self.note(path, msg, Kind::Error);
    }
}
