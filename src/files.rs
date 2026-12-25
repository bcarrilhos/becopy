//! Lista dos arquivos de uma operação, com o estado de cada um.
//!
//! As threads de cópia mudam os estados e a interface os lê ao mesmo tempo, sem trava: cada linha
//! tem o próprio valor atômico, e a lista em si não muda depois de criada.

use crate::plan::{Entry, Plan};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileState {
    /// Ainda não começou, ou espera uma nova tentativa.
    Waiting,
    Copying,
    Verifying,
    Done,
    /// Repetido, vinculado a outro já copiado.
    Linked,
    Skipped,
    Failed,
}
const STATES: [FileState; 7] = [
    FileState::Waiting,
    FileState::Copying,
    FileState::Verifying,
    FileState::Done,
    FileState::Linked,
    FileState::Skipped,
    FileState::Failed,
];
impl FileState {
    /// Já tem um resultado?
    pub fn settled(self) -> bool {
        !matches!(self, FileState::Waiting | FileState::Copying | FileState::Verifying)
    }
}

#[derive(Debug)]
struct Row {
    path: PathBuf,
    size: u64,
    root: usize,
    state: AtomicU8,
    /// A pessoa não quer este arquivo.
    unwanted: AtomicBool,
}
/// Os arquivos de uma operação, na ordem do plano. A posição identifica o arquivo.
#[derive(Debug, Default)]
pub struct FileList {
    rows: Vec<Row>,
    /// Pasta de onde veio cada item escolhido, para mostrar só o caminho a partir dela.
    bases: Vec<PathBuf>,
    /// Um arquivo em andamento. Só troca quando ele termina.
    current: AtomicUsize,
}
impl FileList {
    pub(crate) fn new(plan: &Plan) -> FileList {
        let row = |f: &Entry| Row {
            path: f.src.clone(),
            size: f.size,
            root: f.root,
            state: AtomicU8::new(FileState::Waiting as u8),
            unwanted: AtomicBool::new(false),
        };
        FileList {
            rows: plan.files.iter().map(row).collect(),
            bases: plan.roots.iter().map(|r| r.src.parent().unwrap_or(&r.src).to_path_buf()).collect(),
            current: AtomicUsize::new(0),
        }
    }
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
    pub fn path(&self, i: usize) -> &Path {
        &self.rows[i].path
    }
    /// Caminho a partir da pasta em que o item foi escolhido.
    pub fn name(&self, i: usize) -> &Path {
        let r = &self.rows[i];
        r.path.strip_prefix(&self.bases[r.root]).unwrap_or(&r.path)
    }
    pub fn size(&self, i: usize) -> u64 {
        self.rows[i].size
    }
    pub fn state(&self, i: usize) -> FileState {
        STATES[usize::from(self.rows[i].state.load(Relaxed))]
    }
    /// A pessoa mandou pular ou tirou da lista? O estado só vira `Skipped` quando o motor obedece.
    pub fn unwanted(&self, i: usize) -> bool {
        self.rows[i].unwanted.load(Relaxed)
    }
    /// Caminhos, entre estas posições, do que a pessoa não quer.
    pub(crate) fn unwanted_paths(&self, ids: impl IntoIterator<Item = usize>) -> HashSet<PathBuf> {
        ids.into_iter().filter(|i| self.unwanted(*i)).map(|i| self.rows[i].path.clone()).collect()
    }
    /// Posição de um arquivo em andamento, para a lista acompanhar a cópia.
    pub fn current(&self) -> usize {
        self.current.load(Relaxed)
    }
    /// Quantidade e bytes dos arquivos que continuam na lista.
    pub fn wanted(&self) -> (u64, u64) {
        let rows = self.rows.iter().filter(|r| !r.unwanted.load(Relaxed));
        rows.fold((0, 0), |(n, bytes), r| (n + 1, bytes + r.size))
    }
    /// Tira da lista ou devolve. Vale antes de a cópia começar; depois, use `Job::skip_files`.
    pub(crate) fn set_unwanted(&self, i: usize, on: bool) {
        if let Some(r) = self.rows.get(i) {
            r.unwanted.store(on, Relaxed);
        }
    }
    pub(crate) fn set(&self, i: usize, state: FileState) {
        self.rows[i].state.store(state as u8, Relaxed);
        if state == FileState::Copying {
            self.follow(i);
        }
    }
    /// O arquivo está em andamento. Passa a ser o atual, se o atual já parou.
    pub(crate) fn follow(&self, i: usize) {
        if !matches!(self.state(self.current()), FileState::Copying | FileState::Verifying) {
            self.current.store(i, Relaxed);
        }
    }
}
