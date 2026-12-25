//! Uma operação com um ou mais destinos.
//!
//! Cada destino tem o próprio [`Job`], com as mesmas garantias de uma cópia comum, e todos correm ao
//! mesmo tempo. Ao mover, a origem precisa continuar inteira até a última cópia: os destinos extras
//! são copiados e conferidos antes, e só se todos derem certo o primeiro move.

use crate::{FileList, Issue, Job, Kind, Plan, Profile, Sample, Snapshot, text};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

#[derive(Default)]
struct State {
    jobs: Vec<Arc<Job>>,
    /// O plano que move, à espera das outras cópias.
    pending: Option<Plan>,
    /// Alguma cópia falhou, então nada foi movido.
    blocked: Option<Issue>,
    profile: Profile,
    paused: bool,
    cancelled: bool,
    finished: bool,
}
type Shared = Arc<Mutex<State>>;

/// Todos os métodos podem ser chamados de qualquer thread.
pub struct Group {
    state: Shared,
    main: Mutex<Option<JoinHandle<()>>>,
}
fn lock(s: &Mutex<State>) -> MutexGuard<'_, State> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

impl Group {
    /// Começa a executar os planos de [`Plan::scan_all`].
    pub fn start(mut plans: Vec<Plan>) -> Group {
        let profile = plans.first().map_or(Profile::default(), |p| p.options.profile);
        let mover = plans.iter().position(|p| p.options.move_files).filter(|_| plans.len() > 1);
        let pending = mover.map(|i| plans.remove(i));
        let jobs = plans.into_iter().map(|p| Arc::new(Job::start(p))).collect();
        let state = Arc::new(Mutex::new(State { jobs, pending, profile, ..Default::default() }));
        let shared = state.clone();
        let main = std::thread::spawn(move || run(&shared));
        Group { state, main: Mutex::new(Some(main)) }
    }
    fn jobs(&self) -> Vec<Arc<Job>> {
        lock(&self.state).jobs.clone()
    }
    pub fn pause(&self, on: bool) {
        let mut s = lock(&self.state);
        s.paused = on;
        s.jobs.iter().for_each(|j| j.pause(on));
    }
    pub fn cancel(&self) {
        let mut s = lock(&self.state);
        s.cancelled = true;
        s.jobs.iter().for_each(|j| j.cancel());
    }
    pub fn set_profile(&self, profile: Profile) {
        let mut s = lock(&self.state);
        s.profile = profile;
        s.jobs.iter().for_each(|j| j.set_profile(profile));
    }
    pub fn finished(&self) -> bool {
        lock(&self.state).finished
    }
    /// Espera terminar. Só uma thread por vez pode esperar; as outras voltam na hora.
    pub fn wait(&self) {
        let main = self.main.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = main {
            let _ = h.join();
        }
    }
    /// Lista de arquivos do destino em andamento ou, se todos terminaram, do último.
    pub fn files(&self) -> Option<Arc<FileList>> {
        let jobs = self.jobs();
        jobs.iter().find(|j| !j.finished()).or(jobs.last()).map(|j| j.files())
    }
    /// Pula arquivos em todos os destinos, pela posição em `list`, que veio de [`Group::files`]. O que
    /// ainda ia ser movido também fica na origem. Os que já terminaram ficam como estão.
    pub fn skip_files(&self, list: &FileList, ids: &[usize]) {
        let ids = ids.iter().filter(|i| **i < list.len() && !list.state(**i).settled());
        let out: HashSet<&Path> = ids.map(|i| list.path(*i)).collect();
        let mut s = lock(&self.state);
        for j in &s.jobs {
            let files = j.files();
            let ids: Vec<usize> = (0..files.len()).filter(|i| out.contains(files.path(*i))).collect();
            j.skip_files(&ids);
        }
        if let Some(p) = &mut s.pending {
            p.remove_paths(&out.into_iter().map(Path::to_path_buf).collect());
        }
    }
    /// Velocidade ao longo da operação. Com vários destinos, a do que tem mais a fazer.
    pub fn history(&self) -> Vec<Sample> {
        let most = self.jobs().into_iter().max_by_key(|j| j.snapshot().work_total);
        most.map_or(Vec::new(), |j| j.history())
    }
    pub fn issues(&self) -> Vec<Issue> {
        let (jobs, blocked) = {
            let s = lock(&self.state);
            (s.jobs.clone(), s.blocked.clone())
        };
        jobs.iter().flat_map(|j| j.issues()).chain(blocked).collect()
    }
    pub fn can_retry(&self) -> bool {
        let s = lock(&self.state);
        // O que a leitura das origens não alcançou não dá para tentar de novo. Se uma cópia ficou sem
        // esses arquivos, mover a origem depois os deixaria faltando nela.
        let hopeless = |j: &Arc<Job>| !j.can_retry() && j.snapshot().files_failed > 0;
        let blocked = s.blocked.is_some() && s.jobs.iter().any(hopeless);
        s.finished && !s.cancelled && !blocked && s.jobs.iter().any(|j| j.can_retry())
    }
    /// Planos com o que falhou, para [`Group::start`]. Vazio se não há o que tentar.
    pub fn retry_plans(&self) -> Vec<Plan> {
        if !self.can_retry() {
            return Vec::new();
        }
        let mut s = lock(&self.state);
        s.blocked = None;
        // O que ainda não foi movido volta no fim: `start` o reconhece pelas opções.
        let failed: Vec<Plan> = s.jobs.iter().filter_map(|j| j.retry_plan()).collect();
        failed.into_iter().chain(s.pending.take()).collect()
    }
    /// Soma dos destinos.
    pub fn snapshot(&self) -> Snapshot {
        let (jobs, mut all) = {
            let s = lock(&self.state);
            let mut all = Snapshot {
                finished: s.finished,
                cancelled: s.cancelled,
                paused: s.paused,
                ..Default::default()
            };
            if let Some(p) = &s.pending {
                let (files, bytes) = (p.file_count() as u64, p.byte_count());
                all.files_total = files;
                all.bytes_total = bytes;
                all.work_total = 2 * bytes; // mover sempre confere
                all.excluded = p.excluded;
                all.files_failed = if s.blocked.is_some() { files.max(1) } else { 0 };
            }
            (s.jobs.clone(), all)
        };
        for s in jobs.iter().map(|j| j.snapshot()) {
            all.cancelled |= s.cancelled;
            // Um destino que terminou não está pausado, mesmo que tenha parado assim.
            all.paused |= s.paused && !s.finished;
            all.reconnecting |= s.reconnecting;
            all.purging |= s.purging;
            all.notice = all.notice.or(s.notice);
            all.current = if s.finished { all.current } else { s.current.or(all.current) };
            all.bytes_total += s.bytes_total;
            all.bytes_done += s.bytes_done;
            all.work_total += s.work_total;
            all.work_done += s.work_done;
            all.files_total += s.files_total;
            all.files_done += s.files_done;
            all.files_skipped += s.files_skipped;
            all.files_failed += s.files_failed;
            all.dup_files += s.dup_files;
            all.dup_bytes += s.dup_bytes;
            all.excluded += s.excluded;
            all.packages_purged += s.packages_purged;
            all.packages_kept += s.packages_kept;
            all.purged_files += s.purged_files;
            all.unlocking += s.unlocking;
            all.speed += s.speed;
            all.threads += if s.finished { 0 } else { s.threads };
            all.seconds = all.seconds.max(s.seconds);
            all.cpu = all.cpu.max(s.cpu);
            all.memory = s.memory;
            if !s.finished {
                all.remaining = match (all.remaining, s.remaining) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
            }
        }
        all
    }
}
impl Drop for Group {
    fn drop(&mut self) {
        self.cancel();
        self.wait();
    }
}

fn run(shared: &Shared) {
    let jobs = lock(shared).jobs.clone();
    jobs.iter().for_each(|j| j.wait());
    let failed: u64 = jobs.iter().map(|j| j.snapshot().files_failed).sum();
    let mut s = lock(shared);
    let ready = failed == 0 && !s.cancelled && !jobs.iter().any(|j| j.snapshot().cancelled);
    if ready && let Some(plan) = s.pending.take() {
        let job = Arc::new(Job::start(plan));
        job.set_profile(s.profile);
        job.pause(s.paused);
        s.jobs.push(job.clone());
        drop(s);
        job.wait();
        s = lock(shared);
    } else if !s.cancelled
        && let Some(plan) = &s.pending
    {
        let failures = text::plural(failed, "falha", "falhas");
        let msg = format!("Nada foi movido para cá: a cópia para os outros destinos teve {failures}");
        s.blocked = Some(Issue { path: plan.options.dest.clone(), msg, kind: Kind::Error });
    }
    s.finished = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_to_do_still_finishes() {
        let g = Group::start(Vec::new());
        g.wait();
        assert!(g.finished() && !g.can_retry() && g.retry_plans().is_empty());
        assert!(g.snapshot().finished && g.history().is_empty());
    }
}
