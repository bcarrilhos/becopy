//! Uma operação do começo ao fim, com as perguntas ao usuário no meio.
//!
//! A leitura, as perguntas e a cópia correm em uma thread própria. A interface só consulta
//! [`Operation::status`] de tempos em tempos e responde quando a etapa é uma pergunta.

use crate::net::Source;
use crate::net::download::{self, Download};
use crate::packages::{self, Package};
use crate::plan::Found;
use crate::text::{bytes, plural};
use crate::{Disk, FileList, Issue, Job, Kind, Options, Plan, Policy, Profile, Sample, Snapshot};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

/// Em que ponto a operação está.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stage {
    #[default]
    Reading,
    /// Espera [`Operation::answer_packages`].
    AskPackages,
    /// Espera [`Operation::answer_review`]. A lista está em [`Operation::files`].
    Review,
    /// Espera [`Operation::answer_conflicts`].
    AskConflicts,
    Copying,
    /// Excluindo pastas de pacotes.
    Purging,
    Done,
}
/// O que fazer com os pacotes encontrados.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageChoice {
    /// Ficam de fora e continuam na origem.
    Skip,
    /// Ao mover, ficam de fora e são excluídos da origem. Em uma limpeza, são excluídos.
    Purge,
    /// Vão junto com o resto.
    Include,
}
/// Resumo dos pacotes encontrados.
#[derive(Clone, Debug, Default)]
pub struct PackageSummary {
    pub count: u64,
    pub files: u64,
    pub bytes: u64,
    /// Nomes das pastas, sem repetir.
    pub names: String,
}
/// Retrato da operação em um instante.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub stage: Stage,
    /// Contadores da cópia. Durante a leitura, os totais são os do que já foi encontrado.
    pub copy: Snapshot,
    pub history: Vec<Sample>,
    pub packages: PackageSummary,
    pub conflicts: u64,
    /// Tipo do disco de origem e do de destino.
    pub disks: Option<(Disk, Disk)>,
    pub issue_count: usize,
}

/// O que a operação faz.
#[derive(Clone, Debug)]
pub enum Request {
    Copy {
        options: Options,
        /// Pergunta antes de deixar pacotes de fora.
        ask_packages: bool,
        /// Mostra a lista antes de copiar, para a pessoa tirar o que não quer.
        review: bool,
    },
    /// Copia de outro computador. As origens ficam em `from`; `options.sources` não é usada, nem o
    /// que só faz sentido entre pastas daqui: mover e vincular repetidos.
    Fetch { from: Source, options: Options, ask_packages: bool },
    /// Localiza as pastas de pacotes e exclui depois da confirmação.
    Clean { roots: Vec<PathBuf>, builds: bool },
}
impl Request {
    pub fn is_clean(&self) -> bool {
        matches!(self, Request::Clean { .. })
    }
    pub fn is_move(&self) -> bool {
        matches!(self, Request::Copy { options, .. } if options.move_files)
    }
}

/// A cópia em andamento: entre pastas daqui ou vinda de outro computador.
enum Copier {
    Local(Job),
    Remote(Download),
}
/// Chama o mesmo método no motor que estiver em uso.
macro_rules! each {
    ($copier:expr, $c:ident => $call:expr) => {
        match $copier {
            Copier::Local($c) => $call,
            Copier::Remote($c) => $call,
        }
    };
}
impl Copier {
    fn retry_plan(&self) -> Option<Ready> {
        match self {
            Copier::Local(j) => j.retry_plan().map(|p| Ready::Local(Box::new(p))),
            Copier::Remote(d) => d.retry_plan().map(|p| Ready::Remote(Box::new(p))),
        }
    }
}
/// Um plano pronto para executar.
enum Ready {
    Local(Box<Plan>),
    Remote(Box<download::Plan>),
}

enum Answer {
    Packages(PackageChoice),
    Policy(Policy),
    Reviewed,
    Continue,
}
#[derive(Default)]
struct State {
    status: Status,
    answer: Option<Answer>,
    job: Option<Arc<Copier>>,
    /// Lista em revisão. Durante a cópia, quem tem a lista é `job`.
    files: Option<Arc<FileList>>,
    /// Relatório até o começo da cópia. Depois, quem tem o relatório é `job`.
    issues: Vec<Issue>,
    profile: Profile,
}
struct Shared {
    state: Mutex<State>,
    answered: Condvar,
    cancel: AtomicBool,
    finished: AtomicBool,
    found: Mutex<Arc<Found>>,
    /// Arquivos excluídos em uma limpeza.
    removed: AtomicU64,
}

pub struct Operation {
    pub request: Request,
    shared: Arc<Shared>,
    main: Option<JoinHandle<()>>,
}
impl Operation {
    pub fn start(request: Request) -> Operation {
        let profile = match &request {
            Request::Copy { options, .. } | Request::Fetch { options, .. } => options.profile,
            Request::Clean { .. } => Profile::default(),
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(State { profile, ..Default::default() }),
            answered: Condvar::new(),
            cancel: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            found: Mutex::default(),
            removed: AtomicU64::new(0),
        });
        let mut o = Operation { request, shared, main: None };
        let request = o.request.clone();
        o.spawn(move |s| match request {
            Request::Copy { options, ask_packages, review } => s.copy(options, ask_packages, review),
            Request::Fetch { from, options, ask_packages } => s.fetch(from, options, ask_packages),
            Request::Clean { roots, builds } => s.clean(&roots, builds),
        });
        o
    }
    fn spawn(&mut self, work: impl FnOnce(&Shared) + Send + 'static) {
        let s = self.shared.clone();
        s.finished.store(false, Relaxed);
        self.main = Some(std::thread::spawn(move || {
            let run = std::panic::AssertUnwindSafe(|| work(&s));
            if std::panic::catch_unwind(run).is_err() {
                // Um defeito do programa não pode deixar a janela esperando para sempre.
                s.error(PathBuf::new(), "Erro interno. A operação foi cancelada".into());
                s.cancel.store(true, Relaxed);
            }
            s.lock().status.stage = Stage::Done;
            s.finished.store(true, Relaxed);
        }));
    }

    pub fn status(&self) -> Status {
        self.shared.status()
    }
    pub fn finished(&self) -> bool {
        self.shared.finished.load(Relaxed)
    }
    /// Linhas do relatório a partir de uma posição, para a interface buscar só as novas.
    pub fn issues(&self, from: usize) -> Vec<Issue> {
        let (job, own) = {
            let s = self.shared.lock();
            (s.job.clone(), s.issues.clone())
        };
        let mut all = job.map_or(own, |j| each!(&*j, j => j.issues()));
        all.drain(..from.min(all.len()));
        all
    }
    /// Arquivos da operação, na revisão ou durante a cópia. Uma nova tentativa tem uma lista nova.
    pub fn files(&self) -> Option<Arc<FileList>> {
        let s = self.shared.lock();
        match s.job.as_deref() {
            Some(Copier::Local(j)) => Some(j.files()),
            // A lista de outro computador ainda não aparece na tela.
            Some(Copier::Remote(_)) => None,
            None => s.files.clone(),
        }
    }
    /// Pula arquivos durante a cópia, pela posição na lista.
    pub fn skip_files(&self, ids: &[usize]) {
        let job = self.shared.lock().job.clone();
        if let Some(Copier::Local(j)) = job.as_deref() {
            j.skip_files(ids);
        }
    }
    /// Na revisão, tira arquivos da lista ou os devolve.
    pub fn set_removed(&self, ids: &[usize], removed: bool) {
        let s = self.shared.lock();
        if let (Stage::Review, Some(files)) = (s.status.stage, &s.files) {
            ids.iter().for_each(|i| files.set_unwanted(*i, removed));
        }
    }
    /// Termina a revisão e segue com o que ficou na lista.
    pub fn answer_review(&self) {
        self.shared.answer(Stage::Review, Answer::Reviewed);
    }
    pub fn answer_packages(&self, choice: PackageChoice) {
        self.shared.answer(Stage::AskPackages, Answer::Packages(choice));
    }
    pub fn answer_conflicts(&self, policy: Policy) {
        self.shared.answer(Stage::AskConflicts, Answer::Policy(policy));
    }
    /// Pausa ou continua. Se a operação parou por um aviso, continuar é seguir assim mesmo.
    pub fn pause(&self, on: bool) {
        let job = self.shared.lock().job.clone();
        match job {
            Some(j) => each!(&*j, j => j.pause(on)),
            None if !on => self.shared.answer(Stage::Copying, Answer::Continue),
            None => {}
        }
    }
    /// Cancela. O que já foi concluído fica no destino.
    pub fn cancel(&self) {
        if self.finished() {
            return;
        }
        let s = self.shared.lock();
        self.shared.cancel.store(true, Relaxed);
        if let Some(j) = &s.job {
            each!(&**j, j => j.cancel());
        }
        self.shared.answered.notify_all();
    }
    pub fn set_profile(&self, profile: Profile) {
        let mut s = self.shared.lock();
        s.profile = profile;
        if let Some(j) = &s.job {
            each!(&**j, j => j.set_profile(profile));
        }
    }
    /// Há arquivos que falharam e podem ser tentados de novo?
    pub fn can_retry(&self) -> bool {
        self.finished() && self.shared.lock().job.as_ref().is_some_and(|j| each!(&**j, j => j.can_retry()))
    }
    /// Tenta de novo só o que falhou. `false` se não há o que tentar.
    pub fn retry(&mut self) -> bool {
        if !self.can_retry() {
            return false;
        }
        let job = self.shared.lock().job.clone();
        let Some(plan) = job.and_then(|j| j.retry_plan()) else { return false };
        self.join();
        self.shared.lock().status.stage = Stage::Copying;
        self.spawn(move |s| s.execute(plan));
        true
    }
    fn join(&mut self) {
        if let Some(h) = self.main.take() {
            let _ = h.join();
        }
    }
}
impl Drop for Operation {
    fn drop(&mut self) {
        self.cancel();
        self.join();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }
    fn error(&self, path: PathBuf, msg: String) {
        let mut s = self.lock();
        s.issues.push(Issue { path, msg, kind: Kind::Error });
        s.status.copy.files_failed += 1;
    }
    /// Guarda a resposta, se a pergunta ainda for esta.
    fn answer(&self, stage: Stage, a: Answer) {
        let mut s = self.lock();
        if s.status.stage == stage {
            s.answer = Some(a);
            self.answered.notify_all();
        }
    }
    /// Mostra uma etapa que é uma pergunta e espera a resposta. `None` se a operação foi cancelada.
    fn ask(&self, prepare: impl FnOnce(&mut Status)) -> Option<Answer> {
        let mut s = self.lock();
        s.answer = None;
        prepare(&mut s.status);
        loop {
            if self.cancelled() {
                return None;
            }
            if let Some(a) = s.answer.take() {
                return Some(a);
            }
            s = self.answered.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }
    /// Volta para a etapa de leitura, com a contagem zerada.
    fn start_reading(&self) -> Arc<Found> {
        let found = Arc::new(Found::default());
        *self.found.lock().unwrap_or_else(|e| e.into_inner()) = found.clone();
        self.lock().status.stage = Stage::Reading;
        found
    }

    fn status(&self) -> Status {
        let (mut status, job, issues) = {
            let s = self.lock();
            (s.status.clone(), s.job.clone(), s.issues.len())
        };
        status.issue_count = issues;
        status.copy.cancelled = self.cancelled();
        if let Some(j) = job {
            (status.copy, status.history) = each!(&*j, j => (j.snapshot(), j.history()));
            if status.stage == Stage::Copying && status.copy.purging {
                status.stage = Stage::Purging;
            }
        } else if status.stage == Stage::Reading {
            let f = self.found.lock().unwrap_or_else(|e| e.into_inner());
            status.copy.files_total = f.files.load(Relaxed);
            status.copy.bytes_total = f.bytes.load(Relaxed);
        } else {
            status.copy.purged_files = self.removed.load(Relaxed);
        }
        status
    }

    // ------------------------------------------------------------ cópia

    fn copy(&self, options: Options, ask_packages: bool, review: bool) {
        let Some(mut plan) = self.scan(options) else { return };
        if ask_packages && plan.packages().next().is_some() {
            let summary = self.summarize(&plan);
            let answer = self.ask_packages(summary, plan.byte_count());
            match answer {
                Some(Answer::Packages(PackageChoice::Include)) => {
                    let everything =
                        Options { skip_packages: false, skip_builds: false, ..plan.options().clone() };
                    let Some(p) = self.scan(everything) else { return };
                    plan = p;
                }
                Some(Answer::Packages(choice)) => plan.set_purge(choice == PackageChoice::Purge),
                _ => return,
            }
        }
        if review && plan.file_count() > 0 {
            let files = Arc::new(FileList::new(&plan));
            self.lock().files = Some(files.clone());
            let answer = self.ask(|s| s.stage = Stage::Review);
            if answer.is_none() {
                return;
            }
            plan.remove(|i| files.unwanted(i));
        }
        let (files, size) = (plan.file_count() as u64, plan.byte_count());
        let Some(policy) = self.ask_conflicts(plan.conflict_count() as u64, files) else { return };
        if let Some(p) = policy {
            plan.set_policy(p);
        }
        if self.ask_space(plan.missing_space(), files, size) {
            self.execute(Ready::Local(Box::new(plan)));
        }
    }
    /// As mesmas etapas de [`Shared::copy`], com as origens em outro computador.
    fn fetch(&self, from: Source, options: Options, ask_packages: bool) {
        let Some(mut plan) = self.scan_remote(&from, options) else { return };
        if ask_packages && !plan.packages.is_empty() {
            let answer = self.ask_packages(summary(&plan.packages), plan.byte_count());
            match answer {
                Some(Answer::Packages(PackageChoice::Include)) => {
                    let everything =
                        Options { skip_packages: false, skip_builds: false, ..plan.options.clone() };
                    let Some(p) = self.scan_remote(&from, everything) else { return };
                    plan = p;
                }
                Some(Answer::Packages(_)) => {}
                _ => return,
            }
        }
        let (files, size) = (plan.file_count(), plan.byte_count());
        let Some(policy) = self.ask_conflicts(plan.conflict_count(), files) else { return };
        if let Some(p) = policy {
            plan.options.policy = p;
        }
        if self.ask_space(plan.missing_space(), files, size) {
            self.execute(Ready::Remote(Box::new(plan)));
        }
    }
    fn scan_remote(&self, from: &Source, options: Options) -> Option<download::Plan> {
        let found = self.start_reading();
        let plan = download::Plan::scan(from.clone(), options, &self.cancel, &found)
            .map_err(|e| self.error(from.remote.host.name.clone().into(), e))
            .ok()?;
        let mut s = self.lock();
        s.status.disks = Some((Disk::Net, plan.dst_disk));
        s.issues = plan.issues.clone();
        drop(s);
        (!self.cancelled()).then_some(plan)
    }

    // ------------------------------------------------------------ perguntas

    /// `rest` = bytes do que vai ser copiado de qualquer jeito.
    fn ask_packages(&self, found: PackageSummary, rest: u64) -> Option<Answer> {
        self.ask(|s| {
            s.stage = Stage::AskPackages;
            s.copy.bytes_total = rest + found.bytes;
            s.packages = found;
        })
    }
    /// O que fazer com os que já existem. `Some(None)` = não há nenhum. `None` = cancelada.
    fn ask_conflicts(&self, conflicts: u64, files: u64) -> Option<Option<Policy>> {
        if conflicts == 0 {
            return Some(None);
        }
        let answer = self.ask(|s| {
            s.stage = Stage::AskConflicts;
            s.conflicts = conflicts;
            s.copy.files_total = files;
        });
        match answer {
            Some(Answer::Policy(p)) => Some(Some(p)),
            _ => None,
        }
    }
    /// Avisa se faltar espaço. `false` = cancelada.
    fn ask_space(&self, missing: Option<u64>, files: u64, size: u64) -> bool {
        let Some(n) = missing else { return true };
        let notice = format!("Faltam {} no destino. Libere espaço ou continue assim mesmo.", bytes(n));
        let answer = self.ask(|s| {
            s.stage = Stage::Copying;
            s.copy = Snapshot {
                files_total: files,
                bytes_total: size,
                work_total: size,
                paused: true,
                notice: Some(notice),
                ..Default::default()
            };
        });
        answer.is_some()
    }
    /// Lê as origens. `None` se foi cancelada ou se o destino é inválido.
    fn scan(&self, options: Options) -> Option<Plan> {
        let found = self.start_reading();
        let dest = options.dest.clone();
        let plan = Plan::scan_counting(options, &self.cancel, &found)
            .map_err(|e| self.error(dest, format!("Destino inválido: {e}")))
            .ok()?;
        let mut s = self.lock();
        s.status.disks = Some(plan.disks());
        s.issues = plan.issues.clone();
        drop(s);
        (!self.cancelled()).then_some(plan)
    }
    fn summarize(&self, plan: &Plan) -> PackageSummary {
        let measured = plan.packages().map(|p| {
            let (files, bytes) = packages::measure(p, &self.cancel);
            Package { path: p.into(), files, bytes }
        });
        summary(&measured.collect::<Vec<_>>())
    }
    /// Executa o plano até o fim. Também usada na nova tentativa.
    fn execute(&self, plan: Ready) {
        {
            let mut s = self.lock();
            if self.cancelled() {
                return;
            }
            let job = match plan {
                Ready::Local(p) => Copier::Local(Job::start(*p)),
                Ready::Remote(p) => Copier::Remote(Download::start(*p)),
            };
            each!(&job, j => j.set_profile(s.profile));
            s.job = Some(Arc::new(job));
            s.files = None;
            s.status.stage = Stage::Copying;
        }
        let job = self.lock().job.clone();
        if let Some(j) = job {
            each!(&*j, j => j.wait());
        }
    }

    // ------------------------------------------------------------ limpeza

    fn clean(&self, roots: &[PathBuf], builds: bool) {
        let found = self.start_reading();
        let mut all: Vec<Package> = Vec::new();
        for r in roots {
            if r.is_dir() {
                all.extend(packages::find_counting(r, builds, &self.cancel, &found));
            } else {
                self.error(r.clone(), "Não é uma pasta".into());
            }
        }
        if all.is_empty() || self.cancelled() {
            return;
        }
        let lines = all.iter().map(|p| {
            let msg = format!("{}, {}", plural(p.files, "arquivo", "arquivos"), bytes(p.bytes));
            Issue { path: p.path.clone(), msg, kind: Kind::Excluded }
        });
        self.lock().issues.extend(lines);
        let answer = self.ask(|s| {
            s.stage = Stage::AskPackages;
            s.packages = summary(&all);
        });
        if !matches!(answer, Some(Answer::Packages(PackageChoice::Purge))) {
            return;
        }
        {
            let mut s = self.lock();
            s.status.stage = Stage::Purging;
            s.issues.retain(|i| i.kind != Kind::Excluded);
        }
        for p in all {
            if self.cancelled() {
                return;
            }
            let ok = packages::remove(&p.path, &self.cancel, &self.removed);
            let (msg, kind) = if ok {
                ("Excluída", Kind::Excluded)
            } else if self.cancelled() {
                ("Cancelado antes de excluir tudo", Kind::Warning)
            } else {
                ("Não foi possível excluir tudo. Algum arquivo está em uso ou sem permissão", Kind::Warning)
            };
            let mut s = self.lock();
            let n = &mut s.status.copy;
            *(if ok { &mut n.packages_purged } else { &mut n.packages_kept }) += 1;
            s.issues.push(Issue { path: p.path, msg: msg.into(), kind });
        }
    }
}

fn summary(all: &[Package]) -> PackageSummary {
    const NAMES: usize = 4;
    let mut names: Vec<String> =
        all.iter().filter_map(|p| Some(p.path.file_name()?.to_string_lossy().into_owned())).collect();
    names.sort();
    names.dedup();
    let more = if names.len() > NAMES { "…" } else { "" };
    names.truncate(NAMES);
    PackageSummary {
        count: all.len() as u64,
        files: all.iter().map(|p| p.files).sum(),
        bytes: all.iter().map(|p| p.bytes).sum(),
        names: names.join(", ") + more,
    }
}
