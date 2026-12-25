//! Copia arquivos de outro computador para uma pasta daqui.
//!
//! Segue as etapas e as regras do motor (`plan` e `job`): lê tudo antes, grava em um temporário e só
//! então dá o nome definitivo. Se a conexão cair, espera e continua do ponto em que parou.
//!
//! Várias conexões ajudam nos arquivos pequenos, em que o tempo é quase todo de espera. Os grandes
//! vão até dois por vez: um só já costuma encher a rede, e o disco do outro lado pode ser um HD.

use super::client::{Connection, Header, Item, Remote};
use super::{NetError, safe_name};
use crate::buffer::{Buffer, PAGE};
use crate::error::{Cause, Failure, Reaction};
use crate::eta::Eta;
use crate::packages::{self, Category, Package};
use crate::paths::{self, name_key};
use crate::plan::{Found, Issue, Kind};
use crate::platform::{self, Attrs, read_full, write_full};
use crate::tuner::Tuner;
use crate::{Disk, Options, Policy, Profile, Sample, Snapshot};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use xxhash_rust::xxh3::Xxh3Default;

/// A partir daqui o arquivo é grande.
const BIG: u64 = 16 << 20;
const BIG_AT_ONCE: usize = 2;
/// Pastas dentro de pastas. Evita que um servidor com defeito invente uma árvore sem fim.
const DEPTH_MAX: usize = 200;
/// Diferença de datas que ainda conta como igual. É a precisão do FAT.
const TOLERANCE: Duration = Duration::from_secs(2);
const HISTORY_MAX: usize = 1000;
/// Tentativas de reconectar antes de pausar e avisar.
const RECONNECT: u32 = 4;
const RETRIES: u32 = 2;
const VERIFY_BUFFER: usize = 1 << 20;

/// O que buscar em outro computador.
#[derive(Clone, Debug)]
pub struct Source {
    pub remote: Arc<Remote>,
    /// Caminhos como "Fotos/2024", a partir das pastas compartilhadas.
    pub paths: Vec<String>,
}

#[derive(Clone, Debug)]
struct RemoteFile {
    path: String,
    dst: PathBuf,
    size: u64,
    modified: i64,
    exists: bool,
}
#[derive(Clone, Debug)]
struct RemoteDir {
    dst: PathBuf,
    modified: i64,
    create: bool,
    made: bool,
}

/// O que será feito. Nada foi gravado ainda.
pub(crate) struct Plan {
    source: Source,
    pub options: Options,
    files: Vec<RemoteFile>,
    dirs: Vec<RemoteDir>,
    pub packages: Vec<Package>,
    pub issues: Vec<Issue>,
    failed: u64,
    excluded: u64,
    pub dst_disk: Disk,
}

/// Pasta a ler.
struct Task {
    path: String,
    dst: PathBuf,
    existed: bool,
    filter: bool,
    depth: usize,
}

impl Plan {
    /// Lê as pastas do outro computador. Falhas em um item entram em `issues`; só a perda da
    /// conexão ou um destino inválido impedem o plano.
    pub fn scan(
        source: Source,
        mut options: Options,
        cancel: &AtomicBool,
        found: &Found,
    ) -> Result<Plan, String> {
        options.dest = paths::full(&options.dest).map_err(|e| format!("Destino inválido: {e}"))?;
        let dst_disk = platform::disk_info(paths::nearest(&options.dest)).kind;
        let mut plan = Plan {
            options,
            files: Vec::new(),
            dirs: Vec::new(),
            packages: Vec::new(),
            issues: Vec::new(),
            failed: 0,
            excluded: 0,
            dst_disk,
            source,
        };
        plan.read_all(cancel, found).map_err(|e| e.message())?;
        Ok(plan)
    }
    fn read_all(&mut self, cancel: &AtomicBool, found: &Found) -> Result<(), NetError> {
        let mut c = self.source.remote.connect()?;
        let mut used = HashSet::new();
        let mut queue = Vec::new();
        for path in self.source.paths.clone() {
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", &path));
            let list = match c.list(parent) {
                Ok(l) => l,
                Err(NetError::Refused(r)) => {
                    self.error(&path, NetError::Refused(r).message());
                    continue;
                }
                Err(e) => return Err(e),
            };
            let Some(item) = list.items.iter().find(|i| i.name == name) else {
                self.error(&path, "Não existe mais no outro computador");
                continue;
            };
            if !safe_name(name) {
                self.error(&path, BAD_NAME);
                continue;
            }
            // Dois itens escolhidos com o mesmo nome: o segundo recebe um número.
            let plain = self.options.dest.join(name);
            let mut dst = plain.clone();
            let mut n = 2;
            while used.contains(&name_key(dst.as_os_str())) || (n > 2 && paths::exists(&dst)) {
                dst = paths::numbered(&plain, n);
                n += 1;
            }
            used.insert(name_key(dst.as_os_str()));
            let there = dst.symlink_metadata().ok().map(|m| m.is_dir());
            if let Some(mut t) = self.add(item, path.clone(), dst, there, found) {
                // Se a própria pasta escolhida é um pacote, foi de propósito: copia inteira.
                t.filter = classify(&mut c, &path, name, &list.items)?.is_none();
                queue.push(t);
            }
        }
        while let Some(t) = queue.pop() {
            if cancel.load(Relaxed) {
                return Ok(());
            }
            self.read_dir(&mut c, &t, &mut queue, cancel, found)?;
        }
        Ok(())
    }
    /// Acrescenta um item. Se for uma pasta, devolve a leitura dela.
    fn add(
        &mut self,
        i: &Item,
        path: String,
        dst: PathBuf,
        there: Option<bool>,
        found: &Found,
    ) -> Option<Task> {
        if !i.dir {
            found.add(1, i.size);
            let exists = there.is_some();
            self.files.push(RemoteFile { path, dst, size: i.size, modified: i.modified, exists });
            return None;
        }
        if there == Some(false) {
            self.error(&path, "No destino já existe algo com o nome desta pasta que não é uma pasta");
            return None;
        }
        let existed = there.is_some();
        self.dirs.push(RemoteDir { dst: dst.clone(), modified: i.modified, create: !existed, made: false });
        Some(Task { path, dst, existed, filter: true, depth: 0 })
    }
    fn read_dir(
        &mut self,
        c: &mut Connection,
        t: &Task,
        queue: &mut Vec<Task>,
        cancel: &AtomicBool,
        found: &Found,
    ) -> Result<(), NetError> {
        let list = match c.list(&t.path) {
            Ok(l) => l,
            Err(NetError::Refused(r)) => {
                let why = NetError::Refused(r).message();
                self.error(&t.path, format!("Não foi possível ler a pasta: {why}"));
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        if list.omitted > 0 {
            let n = crate::text::plural(list.omitted.into(), "item não copiado", "itens não copiados");
            self.issue(&t.path, format!("{n}: links ou nomes que não podem ser enviados"), Kind::Warning);
        }
        // Nomes que já existem no destino, e se são pastas de verdade.
        let mut have: HashMap<OsString, bool> = HashMap::new();
        if t.existed {
            for e in std::fs::read_dir(&t.dst).into_iter().flatten().flatten() {
                have.insert(name_key(&e.file_name()), e.file_type().is_ok_and(|k| k.is_dir()));
            }
        }
        for i in &list.items {
            let path = format!("{}/{}", t.path, i.name);
            if !safe_name(&i.name) {
                self.error(&path, BAD_NAME);
                continue;
            }
            if t.filter
                && let Some(why) = self.leaves_out(c, &path, i, &list.items, cancel)?
            {
                self.excluded += 1;
                self.issue(&path, why, Kind::Excluded);
                continue;
            }
            let there = have.get(&name_key(OsStr::new(&i.name))).copied();
            let Some(sub) = self.add(i, path, t.dst.join(&i.name), there, found) else { continue };
            if t.depth >= DEPTH_MAX {
                self.error(&sub.path, "Pastas demais, uma dentro da outra");
                continue;
            }
            queue.push(Task { filter: t.filter, depth: t.depth + 1, ..sub });
        }
        Ok(())
    }
    /// Motivo para deixar um item de fora, pelas mesmas regras das cópias locais.
    fn leaves_out(
        &mut self,
        c: &mut Connection,
        path: &str,
        i: &Item,
        beside: &[Item],
        cancel: &AtomicBool,
    ) -> Result<Option<&'static str>, NetError> {
        let name = OsStr::new(&i.name);
        if self.options.exclude.iter().any(|p| paths::matches(name, p)) {
            return Ok(Some("Está na sua lista"));
        }
        if !i.dir {
            let installer = self.options.skip_installers && packages::is_installer(name);
            return Ok(installer.then_some("Instalador"));
        }
        if !self.options.skip_packages && !self.options.skip_builds {
            return Ok(None);
        }
        let why = match classify(c, path, &i.name, beside)? {
            Some(Category::Deps) if self.options.skip_packages => "Pacotes de dependências",
            Some(Category::Build) if self.options.skip_builds => "Saída de compilação",
            _ => return Ok(None),
        };
        let (files, bytes) = measure(c, path, cancel)?;
        self.packages.push(Package { path: path.into(), files, bytes });
        Ok(Some(why))
    }
    fn issue(&mut self, path: &str, msg: impl Into<String>, kind: Kind) {
        self.issues.push(Issue { path: self.source.place(path), msg: msg.into(), kind });
    }
    fn error(&mut self, path: &str, msg: impl Into<String>) {
        self.failed += 1;
        self.issue(path, msg, Kind::Error);
    }

    pub fn file_count(&self) -> u64 {
        self.files.len() as u64
    }
    pub fn byte_count(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
    pub fn conflict_count(&self) -> u64 {
        self.files.iter().filter(|f| f.exists).count() as u64
    }
    /// Bytes que faltam no destino, sem contar os que talvez sejam substituídos.
    pub fn missing_space(&self) -> Option<u64> {
        let need: u64 = self.files.iter().filter(|f| !f.exists).map(|f| f.size).sum();
        let free = platform::free_space(paths::nearest(&self.options.dest))?;
        need.checked_sub(free).filter(|n| *n > 0)
    }
}
const BAD_NAME: &str = "Este nome não é permitido neste computador";

impl Source {
    /// Como um item aparece no relatório: "sala.becopy/Fotos/a.jpg".
    fn place(&self, path: &str) -> PathBuf {
        format!("{}/{path}", self.remote.host.name).into()
    }
}

/// As mesmas regras de `packages::classify`, com o que o outro computador listou.
fn classify(
    c: &mut Connection,
    path: &str,
    name: &str,
    beside: &[Item],
) -> Result<Option<Category>, NetError> {
    let has =
        |items: &[Item], f: &str| items.iter().any(|i| !i.dir && paths::matches(OsStr::new(&i.name), f));
    let mut lost = None;
    let inside = |f: &str| match c.list(path) {
        Ok(l) => has(&l.items, f),
        Err(NetError::Refused(_)) => false,
        Err(e) => {
            lost = Some(e);
            false
        }
    };
    let category = packages::classify_by(OsStr::new(name), |f| has(beside, f), inside);
    lost.map_or(Ok(category), Err)
}
/// Arquivos e bytes de uma pasta, com tudo o que há dentro.
fn measure(c: &mut Connection, path: &str, cancel: &AtomicBool) -> Result<(u64, u64), NetError> {
    let (mut files, mut bytes) = (0, 0u64);
    let mut queue = vec![(path.to_owned(), 0)];
    while let Some((p, depth)) = queue.pop() {
        if cancel.load(Relaxed) || depth > DEPTH_MAX {
            break;
        }
        let list = match c.list(&p) {
            Ok(l) => l,
            Err(NetError::Refused(_)) => continue,
            Err(e) => return Err(e),
        };
        for i in list.items {
            if i.dir {
                queue.push((format!("{p}/{}", i.name), depth + 1));
            } else {
                files += 1;
                bytes = bytes.saturating_add(i.size);
            }
        }
    }
    Ok((files, bytes))
}
fn time(nanos: i64) -> SystemTime {
    let d = Duration::from_nanos(nanos.unsigned_abs());
    let t = if nanos < 0 { UNIX_EPOCH.checked_sub(d) } else { UNIX_EPOCH.checked_add(d) };
    t.unwrap_or(UNIX_EPOCH)
}

// ---------------------------------------------------------------- execução

#[derive(Clone)]
struct Work {
    file: RemoteFile,
    tries: u32,
}
struct State {
    small: VecDeque<Work>,
    big: VecDeque<Work>,
    busy: usize,
    busy_big: usize,
    paused: bool,
    notice: Option<String>,
    current: Option<PathBuf>,
    failed: Vec<RemoteFile>,
    leftover: Option<Plan>,
    issues: Vec<Issue>,
    history: Vec<Sample>,
    speed: f64,
    remaining: Option<f64>,
    seconds: f64,
    cpu: u8,
}
#[derive(Default)]
struct Counters {
    files: AtomicU64,
    total: AtomicU64,
    copied: AtomicU64,
    checked: AtomicU64,
    done: AtomicU64,
    skipped: AtomicU64,
    failed: AtomicU64,
}
struct Inner {
    source: Source,
    options: Options,
    excluded: u64,
    dst_disk: Disk,
    profile: AtomicU8,
    state: Mutex<State>,
    /// Acorda quem espera trabalho, o fim da pausa ou o fim da cópia.
    wake: Condvar,
    n: Counters,
    cancelled: AtomicBool,
    finished: AtomicBool,
}

/// Uma cópia em andamento. Oferece o mesmo que `Job`.
pub(crate) struct Download {
    inner: Arc<Inner>,
    main: Mutex<Option<JoinHandle<()>>>,
}
impl Download {
    pub fn start(plan: Plan) -> Download {
        let inner = Arc::new(Inner::new(&plan));
        let run = inner.clone();
        Download { inner, main: Mutex::new(Some(std::thread::spawn(move || run.run(plan)))) }
    }
    pub fn pause(&self, on: bool) {
        let mut s = self.inner.lock();
        s.paused = on;
        if !on {
            s.notice = None;
        }
        self.inner.wake.notify_all();
    }
    pub fn cancel(&self) {
        self.inner.cancel();
    }
    pub fn wait(&self) {
        let main = self.main.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = main {
            let _ = h.join();
        }
    }
    pub fn set_profile(&self, p: Profile) {
        self.inner.profile.store(p as u8, Relaxed);
    }
    pub fn history(&self) -> Vec<Sample> {
        self.inner.lock().history.clone()
    }
    pub fn issues(&self) -> Vec<Issue> {
        self.inner.lock().issues.clone()
    }
    pub fn can_retry(&self) -> bool {
        let i = &self.inner;
        i.finished.load(Relaxed) && !i.is_cancelled() && i.lock().leftover.is_some()
    }
    pub fn retry_plan(&self) -> Option<Plan> {
        if self.can_retry() { self.inner.lock().leftover.take() } else { None }
    }
    pub fn snapshot(&self) -> Snapshot {
        self.inner.snapshot()
    }
}
impl Drop for Download {
    fn drop(&mut self) {
        self.cancel();
        self.wait();
    }
}

/// Por que um arquivo não ficou pronto.
enum Stop {
    Cancelled,
    /// Tenta de novo do começo, algumas vezes.
    Again(String),
    Failed(String),
    /// Vale para todos os arquivos, como uma senha que mudou.
    Everything(String),
    /// O destino apareceu depois da leitura inicial.
    Exists,
}

/// Como o arquivo pronto recebe o nome definitivo.
#[derive(Clone, Copy, PartialEq)]
enum Placement {
    New,
    Replace,
    Numbered,
}

impl Inner {
    fn new(plan: &Plan) -> Inner {
        let n = Counters::default();
        n.files.store(plan.file_count(), Relaxed);
        n.total.store(plan.byte_count(), Relaxed);
        n.failed.store(plan.failed, Relaxed);
        Inner {
            source: plan.source.clone(),
            options: plan.options.clone(),
            excluded: plan.excluded,
            dst_disk: plan.dst_disk,
            profile: AtomicU8::new(plan.options.profile as u8),
            state: Mutex::new(State {
                small: VecDeque::new(),
                big: VecDeque::new(),
                busy: 0,
                busy_big: 0,
                paused: false,
                notice: None,
                current: None,
                failed: Vec::new(),
                leftover: None,
                issues: plan.issues.clone(),
                history: Vec::new(),
                speed: 0.0,
                remaining: None,
                seconds: 0.0,
                cpu: 0,
            }),
            wake: Condvar::new(),
            n,
            cancelled: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        }
    }
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }
    fn cancel(&self) {
        let _s = self.lock(); // evita que o aviso caia entre a checagem e a espera de outra thread
        self.cancelled.store(true, Relaxed);
        self.wake.notify_all();
    }
    fn profile(&self) -> Profile {
        [Profile::Light, Profile::Auto, Profile::Max][self.profile.load(Relaxed) as usize]
    }
    /// Conexões ao mesmo tempo.
    fn target(&self) -> usize {
        match (self.options.threads, self.profile(), self.dst_disk) {
            (Some(n), ..) => n.clamp(1, 32),
            (_, Profile::Light, _) => 2,
            (_, _, Disk::Hdd) => 4,
            (_, Profile::Auto, _) => 8,
            (_, Profile::Max, _) => 16,
        }
    }
    fn issue(&self, path: PathBuf, msg: String, kind: Kind) {
        self.lock().issues.push(Issue { path, msg, kind });
    }

    fn run(self: Arc<Self>, mut plan: Plan) {
        if self.prepare(&mut plan) {
            self.copy_all(&plan.files);
            // De dentro para fora, para que mexer no filho não altere a data do pai.
            plan.dirs.sort_by_key(|d| std::cmp::Reverse(d.dst.components().count()));
            for d in plan.dirs.iter().filter(|d| d.made) {
                if let Ok(m) = d.dst.symlink_metadata() {
                    let mut a = Attrs::of(&m);
                    a.modified = time(d.modified);
                    a.apply_dir(&d.dst);
                }
            }
        }
        let mut s = self.lock();
        s.speed = 0.0;
        if !s.failed.is_empty() {
            plan.files = std::mem::take(&mut s.failed);
            // Saem do relatório as falhas que serão tentadas; as da leitura continuam lá.
            let mut again: HashSet<PathBuf> = plan.files.iter().map(|f| self.source.place(&f.path)).collect();
            again.insert(self.options.dest.clone());
            again.extend(plan.dirs.iter().filter(|d| !d.made).map(|d| d.dst.clone()));
            plan.issues = s.issues.iter().filter(|i| !again.contains(&i.path)).cloned().collect();
            plan.options.profile = self.profile();
            s.leftover = Some(plan);
        }
        drop(s);
        self.finished.store(true, Relaxed);
    }
    /// Cria as pastas. `false` se o destino não pôde ser aberto ou a cópia foi cancelada.
    fn prepare(&self, plan: &mut Plan) -> bool {
        if plan.files.is_empty() && plan.dirs.is_empty() {
            return false;
        }
        if let Err(e) = std::fs::create_dir_all(&self.options.dest) {
            let msg = Failure::io("Não foi possível abrir o destino")(e).message();
            self.issue(self.options.dest.clone(), msg, Kind::Error);
            self.n.failed.fetch_add(plan.files.len().max(1) as u64, Relaxed);
            self.lock().failed = plan.files.clone();
            return false;
        }
        plan.dirs.sort_by_key(|d| d.dst.components().count());
        for d in plan.dirs.iter_mut().filter(|d| d.create && !d.made) {
            if self.is_cancelled() {
                return false;
            }
            match std::fs::create_dir(&d.dst) {
                Ok(()) => d.made = true,
                Err(e) if e.kind() == ErrorKind::AlreadyExists && is_real_dir(&d.dst) => d.create = false,
                Err(e) => {
                    self.n.failed.fetch_add(1, Relaxed);
                    let msg = Failure::io("Não foi possível criar a pasta")(e).message();
                    self.issue(d.dst.clone(), msg, Kind::Error);
                }
            }
        }
        true
    }

    fn copy_all(self: &Arc<Self>, files: &[RemoteFile]) {
        {
            let mut s = self.lock();
            files.iter().for_each(|f| s.push(Work { file: f.clone(), tries: 0 }));
        }
        let _awake = platform::KeepAwake::new();
        let mut workers = Vec::new();
        let (mut tuner, mut eta) = (Tuner::new(), Eta::default());
        let mut last = Instant::now();
        let work = || self.n.copied.load(Relaxed) + self.n.checked.load(Relaxed);
        let (mut bytes, mut done) = (work(), self.n.done.load(Relaxed));
        loop {
            while workers.len() < self.target().min(files.len()) {
                let (id, me) = (workers.len(), self.clone());
                match std::thread::Builder::new().spawn(move || me.worker(id)) {
                    Ok(h) => workers.push(h),
                    Err(_) if id > 0 => break,
                    Err(e) => panic!("não foi possível criar nenhuma thread de cópia: {e}"),
                }
            }
            let s = self.lock();
            if s.idle() || self.is_cancelled() {
                break;
            }
            let mut s =
                self.wake.wait_timeout(s, Duration::from_millis(250)).unwrap_or_else(|e| e.into_inner()).0;
            let dt = last.elapsed().as_secs_f64();
            if dt < 0.1 {
                continue;
            }
            last = Instant::now();
            let (b, d) = (work(), self.n.done.load(Relaxed));
            let (new_bytes, new_files) = (b.saturating_sub(bytes) as f64, d.saturating_sub(done) as f64);
            (bytes, done) = (b, d);
            if s.paused {
                s.speed = 0.0;
                continue;
            }
            // Mesmas contas de `Inner::supervise`, no motor.
            s.seconds += dt;
            let now = new_bytes / dt;
            s.speed = if s.speed == 0.0 { now } else { s.speed + (now - s.speed) * (dt / 5.0).min(1.0) };
            s.cpu = tuner.cpu();
            eta.record(dt, new_bytes, new_files);
            let total = self.work_total();
            let settled = d + self.n.skipped.load(Relaxed) + self.n.failed.load(Relaxed);
            let files_left = self.n.files.load(Relaxed).saturating_sub(settled);
            s.remaining = eta.update(dt, total.saturating_sub(b) as f64, files_left as f64);
            let at = if total == 0 { 0.0 } else { (b as f64 / total as f64).min(1.0) as f32 };
            let speed = s.speed as f32;
            s.history.push(Sample { at, speed });
            if s.history.len() > HISTORY_MAX {
                let mut keep = false;
                s.history.retain(|_| {
                    keep = !keep;
                    keep
                });
            }
        }
        self.wake.notify_all();
        for w in workers {
            let _ = w.join();
        }
    }
    fn work_total(&self) -> u64 {
        self.n.total.load(Relaxed) * (1 + u64::from(self.options.verify))
    }

    fn worker(&self, id: usize) {
        platform::lower_priority(self.profile());
        let mut connection = None;
        while let Some(w) = self.take(id) {
            let big = w.file.size >= BIG;
            let run = std::panic::AssertUnwindSafe(|| self.perform(w, &mut connection));
            if std::panic::catch_unwind(run).is_err() {
                self.n.failed.fetch_add(1, Relaxed);
                let msg = "Erro interno. A operação foi cancelada".into();
                self.issue(self.options.dest.clone(), msg, Kind::Error);
                self.cancel();
            }
            let mut s = self.lock();
            s.busy -= 1;
            s.busy_big -= usize::from(big);
            drop(s);
            self.wake.notify_all();
        }
    }
    /// Próximo arquivo. `None` = acabou.
    fn take(&self, id: usize) -> Option<Work> {
        let mut s = self.lock();
        loop {
            if self.is_cancelled() || s.idle() {
                return None;
            }
            if id < self.target() && !s.paused {
                let big = if s.busy_big < BIG_AT_ONCE { s.big.pop_front() } else { None };
                let is_big = big.is_some();
                if let Some(w) = big.or_else(|| s.small.pop_front()) {
                    s.busy += 1;
                    s.busy_big += usize::from(is_big);
                    s.current = Some(w.file.dst.clone());
                    return Some(w);
                }
            }
            s = self.wake.wait_timeout(s, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    fn perform(&self, mut w: Work, connection: &mut Option<Connection>) {
        let Some(placement) = self.settle(&w.file) else {
            self.n.skipped.fetch_add(1, Relaxed);
            self.n.total.fetch_sub(w.file.size, Relaxed);
            return;
        };
        let (copied, checked) = (AtomicU64::new(0), AtomicU64::new(0));
        let stop = match self.fetch(&mut w.file, placement, connection, &copied, &checked) {
            Ok(()) => {
                self.n.done.fetch_add(1, Relaxed);
                return;
            }
            Err(s) => s,
        };
        self.n.copied.fetch_sub(copied.into_inner(), Relaxed);
        self.n.checked.fetch_sub(checked.into_inner(), Relaxed);
        let mut s = self.lock();
        let (msg, all) = match stop {
            Stop::Cancelled => return,
            Stop::Exists => {
                w.file.exists = true;
                return s.push(w);
            }
            Stop::Again(_) if w.tries < RETRIES => {
                w.tries += 1;
                return s.push(w);
            }
            Stop::Again(m) | Stop::Failed(m) => (m, false),
            Stop::Everything(m) => (m, true),
        };
        let mut lost = vec![w];
        if all {
            // Insistir com cada arquivo só gastaria as tentativas de senha.
            lost.extend(s.small.drain(..).collect::<Vec<_>>());
            lost.extend(s.big.drain(..).collect::<Vec<_>>());
        }
        for w in lost {
            self.n.failed.fetch_add(1, Relaxed);
            self.n.total.fetch_sub(w.file.size, Relaxed);
            let path = self.source.place(&w.file.path);
            s.issues.push(Issue { path, msg: msg.clone(), kind: Kind::Error });
            s.failed.push(w.file);
        }
    }
    /// Decide sobre um destino que já existe. `None` = o arquivo é pulado.
    fn settle(&self, f: &RemoteFile) -> Option<Placement> {
        if !f.exists {
            return Some(Placement::New);
        }
        let Ok(m) = f.dst.symlink_metadata() else { return Some(Placement::New) };
        if m.is_dir() {
            return Some(Placement::Numbered);
        }
        let (a, b) = (time(f.modified), m.modified().unwrap_or(UNIX_EPOCH));
        let apart = a.duration_since(b).unwrap_or_else(|e| e.duration());
        let keep = match self.options.policy {
            Policy::Skip => true,
            Policy::Different => m.is_file() && m.len() == f.size && apart <= TOLERANCE,
            Policy::Newer => a <= b + TOLERANCE,
            Policy::Overwrite | Policy::KeepBoth => false,
        };
        let both = self.options.policy == Policy::KeepBoth;
        (!keep).then_some(if both { Placement::Numbered } else { Placement::Replace })
    }

    /// Traz um arquivo inteiro. `copied` e `checked` são os bytes já somados aos contadores.
    fn fetch(
        &self,
        f: &mut RemoteFile,
        placement: Placement,
        connection: &mut Option<Connection>,
        copied: &AtomicU64,
        checked: &AtomicU64,
    ) -> Result<(), Stop> {
        let tmp = paths::temp(&f.dst);
        let file = loop {
            match create_new(&tmp) {
                Ok(x) => break x,
                Err(e) => self.disk_trouble("Não foi possível criar no destino", e)?,
            }
        };
        let result = self
            .receive(f, &file, connection, copied)
            .and_then(|hash| {
                file.set_modified(time(f.modified))
                    .map_err(|e| failed("Não foi possível acertar a data", e))?;
                if self.options.verify {
                    self.verify(f, &file, &tmp, hash, checked)?;
                }
                Ok(())
            })
            .and_then(|()| {
                drop(file);
                place(&tmp, &f.dst, placement)
            });
        if result.is_err() {
            let _ = platform::remove_file_if_exists(&tmp);
        }
        result
    }
    /// Recebe o conteúdo, reconectando se for preciso. Devolve o hash do que foi gravado.
    fn receive(
        &self,
        f: &mut RemoteFile,
        file: &File,
        connection: &mut Option<Connection>,
        copied: &AtomicU64,
    ) -> Result<u128, Stop> {
        let mut got = 0u64;
        let mut hash = Xxh3Default::new();
        let mut first: Option<Header> = None;
        let mut lost = 0;
        loop {
            let before = got;
            let e = match self.stream(f, file, connection, &mut got, &mut hash, &mut first, copied) {
                Ok(()) => return Ok(hash.digest128()),
                Err(Trouble::Stop(s)) => {
                    // A resposta ficou pela metade: esta conexão não serve para o próximo.
                    *connection = None;
                    return Err(s);
                }
                Err(Trouble::Net(e)) => e,
            };
            if !matches!(e, NetError::Refused(_)) {
                *connection = None;
            }
            match e {
                NetError::Refused(super::Refusal::Changed) => return Err(Stop::Again(e.message())),
                NetError::Refused(_) => return Err(Stop::Failed(e.message())),
                e if !e.is_connection() => return Err(Stop::Everything(e.message())),
                _ => {}
            }
            lost = if got > before { 1 } else { lost + 1 };
            if lost < RECONNECT {
                self.sleep(Duration::from_secs(1))?;
            } else {
                let name = &self.source.remote.host.name;
                let why = e.message();
                self.hold(&format!("Sem contato com {name}. {why}. Continue quando ele voltar."))?;
                lost = 0;
            }
        }
    }
    /// Uma leitura, do ponto `got` em diante, até o fim ou até algo dar errado.
    #[allow(clippy::too_many_arguments)] // o estado que sobrevive a uma reconexão
    fn stream(
        &self,
        f: &mut RemoteFile,
        file: &File,
        connection: &mut Option<Connection>,
        got: &mut u64,
        hash: &mut Xxh3Default,
        first: &mut Option<Header>,
        copied: &AtomicU64,
    ) -> Result<(), Trouble> {
        self.go_on()?;
        let c = match connection {
            Some(c) => c,
            None => connection.insert(self.source.remote.connect()?),
        };
        let h = c.open(&f.path, *got)?;
        match first {
            Some(x) if *x != h => {
                return Err(Stop::Again("O arquivo mudou durante a cópia".into()).into());
            }
            Some(_) => {}
            None => {
                *first = Some(h);
                self.n.total.fetch_add(h.size, Relaxed);
                self.n.total.fetch_sub(f.size, Relaxed);
                (f.size, f.modified) = (h.size, h.modified);
                // Reserva antes: o arquivo fica contíguo e a falta de espaço aparece logo.
                if h.size >= BIG {
                    while let Err(e) = platform::reserve(file, h.size) {
                        self.disk_trouble("Não foi possível reservar espaço", e)?;
                    }
                }
            }
        }
        while let Some(data) = c.next()? {
            if data.len() as u64 > f.size - *got {
                return Err(NetError::Protocol.into());
            }
            while let Err(e) = write_full(file, data, *got) {
                self.disk_trouble("Erro de gravação", e)?;
            }
            hash.update(data);
            let n = data.len() as u64;
            *got += n;
            copied.fetch_add(n, Relaxed);
            self.n.copied.fetch_add(n, Relaxed);
            self.go_on()?;
        }
        if *got == f.size { Ok(()) } else { Err(NetError::Protocol.into()) }
    }
    /// Relê o destino do disco e compara com o que chegou.
    fn verify(
        &self,
        f: &RemoteFile,
        file: &File,
        tmp: &Path,
        hash: u128,
        checked: &AtomicU64,
    ) -> Result<(), Stop> {
        let trouble = |e| failed("Conferência", e);
        platform::flush_for_verify(file).map_err(trouble)?;
        let written = platform::open_verify(tmp).map_err(trouble)?;
        let mut b = Buffer::new(VERIFY_BUFFER.max(PAGE))
            .ok_or_else(|| failed("Conferência", ErrorKind::OutOfMemory.into()))?;
        let mut again = Xxh3Default::new();
        let mut at = 0;
        loop {
            self.go_on()?;
            let n = read_full(&written, &mut b, at).map_err(trouble)?;
            again.update(&b[..n]);
            at += n as u64;
            checked.fetch_add(n as u64, Relaxed);
            self.n.checked.fetch_add(n as u64, Relaxed);
            if n < b.len() {
                break;
            }
        }
        if at == f.size && again.digest128() == hash {
            Ok(())
        } else {
            Err(Stop::Again(Failure::new("Conferência", Cause::Mismatch).message()))
        }
    }

    /// Espera o fim de uma pausa.
    fn go_on(&self) -> Result<(), Stop> {
        if self.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        let mut s = self.lock();
        while s.paused && !self.is_cancelled() {
            s = self.wake.wait_timeout(s, Duration::from_millis(200)).unwrap_or_else(|e| e.into_inner()).0;
        }
        if self.is_cancelled() { Err(Stop::Cancelled) } else { Ok(()) }
    }
    /// Pausa com um aviso e espera o usuário continuar.
    fn hold(&self, notice: &str) -> Result<(), Stop> {
        {
            let mut s = self.lock();
            s.paused = true;
            s.notice.get_or_insert_with(|| notice.into());
        }
        self.go_on()
    }
    fn sleep(&self, d: Duration) -> Result<(), Stop> {
        let end = Instant::now() + d;
        while Instant::now() < end && !self.is_cancelled() {
            std::thread::sleep(Duration::from_millis(50));
        }
        self.go_on()
    }
    /// Disco cheio ou desconectado: espera o usuário resolver e volta para tentar de novo.
    fn disk_trouble(&self, what: &'static str, e: io::Error) -> Result<(), Stop> {
        let f = Failure::io(what)(e);
        match f.reaction() {
            Reaction::Full => self.hold("O destino está cheio. Libere espaço para continuar."),
            Reaction::Gone => self.hold("O disco de destino parou de responder. Reconecte para continuar."),
            Reaction::Retry => Err(Stop::Again(f.message())),
            Reaction::GiveUp => Err(Stop::Failed(f.message())),
        }
    }

    fn snapshot(&self) -> Snapshot {
        let get = |n: &AtomicU64| n.load(Relaxed);
        let s = self.lock();
        let n = &self.n;
        Snapshot {
            finished: self.finished.load(Relaxed),
            cancelled: self.is_cancelled(),
            paused: s.paused,
            notice: s.notice.clone(),
            bytes_total: get(&n.total),
            bytes_done: get(&n.copied),
            work_total: self.work_total(),
            work_done: get(&n.copied) + get(&n.checked),
            files_total: get(&n.files),
            files_done: get(&n.done),
            files_skipped: get(&n.skipped),
            files_failed: get(&n.failed),
            excluded: self.excluded,
            speed: s.speed,
            remaining: s.remaining,
            seconds: s.seconds,
            threads: s.busy,
            current: s.current.clone(),
            cpu: s.cpu,
            memory: platform::memory().map_or(0, |m| {
                (100 - (m.available.min(m.total) * 100).checked_div(m.total).unwrap_or(100)) as u8
            }),
            ..Default::default()
        }
    }
}
impl State {
    fn push(&mut self, w: Work) {
        if w.file.size >= BIG { self.big.push_back(w) } else { self.small.push_back(w) }
    }
    fn idle(&self) -> bool {
        self.busy == 0 && self.small.is_empty() && self.big.is_empty()
    }
}

/// O que interrompe uma leitura: a rede ou uma decisão.
enum Trouble {
    Net(NetError),
    Stop(Stop),
}
impl From<NetError> for Trouble {
    fn from(e: NetError) -> Trouble {
        Trouble::Net(e)
    }
}
impl From<Stop> for Trouble {
    fn from(s: Stop) -> Trouble {
        Trouble::Stop(s)
    }
}

fn failed(what: &'static str, e: io::Error) -> Stop {
    Stop::Failed(Failure::io(what)(e).message())
}
/// Cria com as permissões comuns do usuário: as da origem não vêm pela rede.
fn create_new(path: &Path) -> io::Result<File> {
    if cfg!(windows) { platform::create_new(path) } else { File::create_new(path) }
}
fn is_real_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}
/// Dá ao temporário o nome definitivo. Só `Replace` substitui algo.
fn place(tmp: &Path, dst: &Path, placement: Placement) -> Result<(), Stop> {
    let what = "Não foi possível concluir";
    match placement {
        Placement::New => platform::rename_new(tmp, dst).map_err(|e| match e.kind() {
            ErrorKind::AlreadyExists => Stop::Exists,
            _ => failed(what, e),
        }),
        Placement::Replace => platform::rename_replace(tmp, dst).map_err(|e| failed(what, e)),
        Placement::Numbered => {
            for n in 2..10_000 {
                match platform::rename_new(tmp, &paths::numbered(dst, n)) {
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                    r => return r.map_err(|e| failed(what, e)),
                }
            }
            Err(failed(what, io::Error::other("há cópias numeradas demais")))
        }
    }
}
