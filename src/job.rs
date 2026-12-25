//! Execução de um plano.
//!
//! Etapas de `Inner::run`:
//!   prepare       renomeia inteiro o que der e cria as pastas
//!   worker        N threads copiam; o ajuste muda N conforme a velocidade e a folga da máquina
//!   purge         ao mover, exclui da origem os pacotes que ficaram de fora
//!   finish_dirs   acerta as datas das pastas e remove da origem as que ficaram vazias
//!
//! Arquivo pequeno é feito do começo ao fim por uma thread. Arquivo grande é dividido em blocos,
//! lidos em paralelo e gravados em ordem, para o disco não preencher buracos com zeros.

use crate::buffer::{Buffer, PAGE};
use crate::checksum::{self, Hasher};
use crate::error::{Cause, Failure, Reaction, may_be_lost};
use crate::eta::Eta;
use crate::files::{FileList, FileState};
use crate::place::Places;
use crate::plan::{Dir, Entry, Issue, Kind, PackageDir, Plan, Root};
use crate::platform::{self, Attrs, Shadow, read_full, write_full};
use crate::tuner::{self, Shape, Tuner};
use crate::{Dedup, Options, Policy, Profile, packages, paths};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use xxhash_rust::xxh3::xxh3_128;

/// Abaixo disso não vale a pena vincular.
const DEDUP_MIN: u64 = 64 * 1024;
/// Amostra lida do começo e do fim de arquivos grandes, para achar candidatos a repetido.
const PROBE: usize = 64 * 1024;
/// Pontos guardados para o gráfico de velocidade.
const HISTORY_MAX: usize = 1000;
/// Diferença de datas que ainda conta como igual. É a precisão do FAT.
const TOLERANCE: Duration = Duration::from_secs(2);
/// Intervalo entre as consultas a um disco ou rede que sumiu.
const PROBE_EVERY: Duration = Duration::from_secs(2);
/// Tentativas quando o erro é de conexão, mas o disco responde.
const FLAKY_TRIES: u32 = 5;
const LOST: &str = "O disco ou a rede parou de responder. A cópia continua sozinha quando ele voltar.";

/// Retrato de uma operação em um instante.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub finished: bool,
    pub cancelled: bool,
    pub paused: bool,
    /// Motivo de uma pausa feita pelo próprio motor, como disco cheio.
    pub notice: Option<String>,
    /// Está esperando um disco ou a rede voltar. `paused` também fica ligado.
    pub reconnecting: bool,
    /// Arquivos em uso à espera do instantâneo do disco, que pode depender de permissão de
    /// administrador.
    pub unlocking: u64,
    pub bytes_total: u64,
    pub bytes_done: u64,
    /// Cópia mais conferência, para o progresso.
    pub work_total: u64,
    pub work_done: u64,
    pub files_total: u64,
    pub files_done: u64,
    pub files_skipped: u64,
    pub files_failed: u64,
    pub dup_files: u64,
    pub dup_bytes: u64,
    pub excluded: u64,
    pub packages_purged: u64,
    pub packages_kept: u64,
    /// Bytes de trabalho por segundo, na média dos últimos segundos.
    pub speed: f64,
    /// Segundos que faltam. `None` enquanto não há medição suficiente.
    pub remaining: Option<f64>,
    /// Tempo de cópia, sem contar pausas.
    pub seconds: f64,
    pub threads: usize,
    /// Arquivo em que alguma thread está agora.
    pub current: Option<PathBuf>,
    /// Uso da máquina inteira, em porcentagem.
    pub cpu: u8,
    pub memory: u8,
    /// Está excluindo da origem os pacotes que ficaram de fora.
    pub purging: bool,
    /// Arquivos de pacotes já excluídos.
    pub purged_files: u64,
}
/// Um ponto do gráfico de velocidade.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    /// Progresso da operação naquele instante, de 0 a 1.
    pub at: f32,
    /// Bytes de trabalho por segundo.
    pub speed: f32,
}

/// Uma operação em andamento. Todos os métodos podem ser chamados de qualquer thread.
pub struct Job {
    inner: Arc<Inner>,
    main: Mutex<Option<JoinHandle<()>>>,
}
impl Job {
    pub fn start(mut plan: Plan) -> Job {
        plan.files.iter_mut().enumerate().for_each(|(i, f)| f.id = i);
        let inner = Arc::new(Inner::new(&plan));
        let run = inner.clone();
        Job { inner, main: Mutex::new(Some(std::thread::spawn(move || run.run(plan)))) }
    }
    /// Pausa ou continua. Blocos já em andamento terminam antes de parar.
    pub fn pause(&self, on: bool) {
        let mut s = self.inner.lock();
        s.paused = on;
        if !on {
            // Continuar também encerra a espera por um disco: se ele não voltou, ela recomeça.
            s.notice = None;
            s.lost = None;
        }
        self.inner.wake.notify_all();
    }
    /// Cancela. O que já foi concluído fica no destino; temporários são apagados.
    pub fn cancel(&self) {
        self.inner.cancel();
    }
    pub fn finished(&self) -> bool {
        self.inner.finished.load(Relaxed)
    }
    /// Espera terminar. Só uma thread por vez pode esperar; as outras voltam na hora.
    pub fn wait(&self) {
        let main = self.main.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = main {
            let _ = h.join();
        }
    }
    /// Muda quanto da máquina a operação pode usar. Vale a partir da próxima medição.
    pub fn set_profile(&self, profile: Profile) {
        self.inner.profile.store(profile as u8, Relaxed);
    }
    /// Os arquivos da operação e o estado de cada um.
    pub fn files(&self) -> Arc<FileList> {
        self.inner.files.clone()
    }
    /// Pula arquivos, pela posição em [`Job::files`]. Um arquivo pela metade para no próximo bloco e
    /// não deixa nada no destino. Os que já terminaram ficam como estão.
    pub fn skip_files(&self, ids: &[usize]) {
        self.inner.skip_files(ids);
    }
    /// Velocidade ao longo da operação.
    pub fn history(&self) -> Vec<Sample> {
        self.inner.lock().history.clone()
    }
    /// Plano com o que falhou, para tentar de novo sem reler as origens. `None` se não há o que
    /// tentar, se a operação foi cancelada ou se ainda não terminou.
    pub fn retry_plan(&self) -> Option<Plan> {
        if !self.finished() || self.inner.is_cancelled() {
            return None;
        }
        self.inner.lock().leftover.take()
    }
    pub fn can_retry(&self) -> bool {
        self.finished() && !self.inner.is_cancelled() && self.inner.lock().leftover.is_some()
    }
    pub fn snapshot(&self) -> Snapshot {
        self.inner.snapshot()
    }
    pub fn issues(&self) -> Vec<Issue> {
        self.inner.lock().issues.clone()
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
        self.wait();
    }
}

/// Contadores lidos pela interface. `copied` e `checked` guardam bytes.
#[derive(Default)]
struct Counters {
    total: AtomicU64,
    copied: AtomicU64,
    checked: AtomicU64,
    files: AtomicU64,
    done: AtomicU64,
    skipped: AtomicU64,
    failed: AtomicU64,
    dup_files: AtomicU64,
    dup_bytes: AtomicU64,
    purged: AtomicU64,
    kept: AtomicU64,
    /// Arquivos de pacotes excluídos.
    removed: AtomicU64,
}

/// Um arquivo na fila, com o que já se decidiu sobre ele.
#[derive(Clone, Debug)]
struct Item {
    file: Entry,
    /// Move no mesmo volume, sem copiar os dados.
    rename: bool,
    dedup: bool,
    placement: Placement,
    /// Este item é o primeiro com este conteúdo, e outros podem estar esperando por ele.
    lead: Option<Key>,
    tries: u32,
    /// Onde ler o conteúdo, se for de um instantâneo do disco e não da própria origem.
    shadow: Option<PathBuf>,
    /// Hash para o arquivo de checksum, quando pedido.
    sum: Option<String>,
}
impl Item {
    fn source(&self) -> &Path {
        self.shadow.as_deref().unwrap_or(&self.file.src)
    }
}
/// Como o arquivo pronto recebe o nome definitivo.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Placement {
    New,
    Replace,
    /// Ganha um número: "nome (2).ext".
    Numbered,
}

/// Conteúdo já visto nesta operação.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    size: u64,
    /// Hash do conteúdo inteiro ou só da amostra.
    full: bool,
    hash: u128,
    class: u32,
}
enum Known {
    /// O primeiro ainda está sendo copiado. Os iguais esperam aqui e voltam para a fila depois.
    Copying(Vec<Item>),
    Ready(Copied),
}
/// Um arquivo já concluído no destino, ao qual os iguais podem ser vinculados.
#[derive(Clone)]
struct Copied {
    path: PathBuf,
    /// Hash do conteúdo inteiro.
    hash: u128,
    size: u64,
    attrs: Attrs,
    class: u32,
    sum: Option<String>,
}
enum Claim {
    First,
    Wait,
    Twin(Copied),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    /// Só ler, para saber se é repetido.
    Hash,
    Copy,
    Verify,
}
/// Uma fase de um arquivo grande, dividida em blocos que várias threads processam juntas.
struct Big {
    item: Item,
    stage: Stage,
    src: File,
    /// Só nas fases de cópia e conferência.
    out: Option<Output>,
    chunks: u64,
    /// Hash de cada bloco. Na conferência, `expected` guarda os da cópia.
    hashes: Mutex<Vec<u128>>,
    expected: Vec<u128>,
    /// Hash para o arquivo de checksum. Só na cópia, que grava os blocos em ordem.
    hasher: Mutex<Option<Hasher>>,
    /// Bytes já somados aos contadores, para desfazer se o arquivo falhar.
    copied: AtomicU64,
    checked: AtomicU64,
    order: Mutex<Order>,
    turn: Condvar,
}
struct Output {
    tmp: PathBuf,
    file: File,
}
struct Order {
    /// Próximo bloco a gravar.
    next: u64,
    failure: Option<Failure>,
}
struct Active {
    big: Arc<Big>,
    next: u64,
    inflight: usize,
}
enum Task {
    Small(Item),
    Open(Item),
    Chunk(Arc<Big>, u64),
    /// Tira instantâneos dos discos e devolve à fila os arquivos que estavam em uso.
    Unlock(Vec<(Item, Failure)>),
}

struct State {
    small: VecDeque<Item>,
    big: VecDeque<Item>,
    active: Vec<Active>,
    /// Arquivos grandes sendo abertos ou mudando de fase.
    opening: usize,
    known: HashMap<Key, Known>,
    /// Raízes com alguma falha que não é de um arquivo da lista `failed`.
    failed_roots: HashSet<usize>,
    /// Arquivos que falharam de vez.
    failed: Vec<Entry>,
    /// O que sobrou para uma nova tentativa.
    leftover: Option<Plan>,
    /// Último arquivo pequeno entregue a uma thread.
    current: Option<PathBuf>,
    cpu: u8,
    history: Vec<Sample>,
    issues: Vec<Issue>,
    workers: Vec<JoinHandle<()>>,
    /// Threads com trabalho agora, e quantas delas em arquivos grandes.
    busy: usize,
    busy_big: usize,
    target: usize,
    cap: usize,
    stop: bool,
    paused: bool,
    notice: Option<String>,
    /// Raiz em que se percebeu que um disco ou a rede sumiu. Ninguém copia até ele voltar.
    lost: Option<usize>,
    /// Arquivos que outro programa está usando. Ficam para o fim.
    locked: Vec<(Item, Failure)>,
    unlocking: u64,
    /// Caminho no destino e hash de cada arquivo copiado, para o arquivo de checksum.
    sums: Vec<(PathBuf, String)>,
    speed: f64,
    remaining: Option<f64>,
    seconds: f64,
}

struct Inner {
    options: Options,
    /// Um [`Profile`], que pode mudar durante a operação.
    profile: AtomicU8,
    purging: AtomicBool,
    shape: Shape,
    excluded: u64,
    files: Arc<FileList>,
    state: Mutex<State>,
    /// Acorda as threads de cópia.
    wake: Condvar,
    /// Acorda quem espera o fim.
    done: Condvar,
    n: Counters,
    buffers: AtomicU64,
    cancelled: AtomicBool,
    finished: AtomicBool,
    /// O destino aceita hardlinks? Desligado na primeira recusa.
    links: AtomicBool,
    /// O destino guarda permissões? Desligado na primeira recusa.
    secure: AtomicBool,
    places: Arc<Places>,
    /// Arquivos incompletos que não puderam ser apagados, em geral porque o disco sumiu.
    orphans: Mutex<Vec<PathBuf>>,
    /// Instantâneos em uso. Somem quando a cópia termina.
    shadows: Mutex<Vec<Shadow>>,
}

type Outcome<T = ()> = Result<T, Failure>;

impl Inner {
    fn new(plan: &Plan) -> Inner {
        let state = State {
            small: VecDeque::new(),
            big: VecDeque::new(),
            active: Vec::new(),
            opening: 0,
            known: HashMap::new(),
            failed_roots: HashSet::new(),
            failed: Vec::new(),
            leftover: None,
            current: None,
            cpu: 0,
            history: Vec::new(),
            issues: plan.issues.clone(),
            workers: Vec::new(),
            busy: 0,
            busy_big: 0,
            target: 1,
            cap: 1,
            stop: false,
            paused: false,
            notice: None,
            lost: None,
            locked: Vec::new(),
            unlocking: 0,
            sums: Vec::new(),
            speed: 0.0,
            remaining: None,
            seconds: 0.0,
        };
        let n = Counters::default();
        n.failed.store(plan.failed, Relaxed);
        n.files.store(plan.files.len() as u64, Relaxed);
        n.total.store(plan.files.iter().map(|f| f.size).sum(), Relaxed);
        Inner {
            options: plan.options.clone(),
            profile: AtomicU8::new(plan.options.profile as u8),
            purging: AtomicBool::new(false),
            shape: Shape::new(&plan.src_disk, &plan.dst_disk),
            excluded: plan.excluded,
            files: Arc::new(FileList::new(plan)),
            state: Mutex::new(state),
            wake: Condvar::new(),
            done: Condvar::new(),
            n,
            buffers: AtomicU64::new(0),
            cancelled: AtomicBool::new(plan.cancelled),
            finished: AtomicBool::new(false),
            links: AtomicBool::new(true),
            secure: AtomicBool::new(plan.options.permissions),
            places: Arc::new(Places::of(&plan.options.dest, plan.roots.iter().map(|r| r.src.as_path()))),
            orphans: Mutex::default(),
            shadows: Mutex::default(),
        }
    }
    /// Um pânico em outra thread cancela a operação (ver `worker`), então o estado continua útil.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn profile(&self) -> Profile {
        [Profile::Light, Profile::Auto, Profile::Max][self.profile.load(Relaxed) as usize]
    }
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }
    fn cancel(&self) {
        let _s = self.lock(); // evita que o aviso caia entre a checagem e a espera de outra thread
        self.cancelled.store(true, Relaxed);
        self.wake.notify_all();
        self.done.notify_all();
    }
    fn issue(&self, path: &Path, msg: impl Into<String>, kind: Kind) {
        self.lock().issues.push(Issue { path: path.into(), msg: msg.into(), kind });
    }

    // ------------------------------------------------------------ roteiro

    fn run(self: Arc<Self>, mut plan: Plan) {
        let ready = !self.is_cancelled() && self.prepare(&mut plan);
        if ready && !self.is_cancelled() {
            self.copy_all(&mut plan);
        }
        if ready && !self.is_cancelled() && self.options.move_files {
            self.purge(&plan.packages, &plan.roots);
        }
        if ready {
            self.finish_dirs(&mut plan.dirs);
            self.write_sums(&plan.roots);
        }
        let mut s = self.lock();
        s.speed = 0.0;
        s.lost = None;
        s.leftover = self.leftover(&mut s, plan);
        drop(s);
        self.finished.store(true, Relaxed);
    }

    /// Transforma o plano já executado em um plano só com o que falhou.
    fn leftover(&self, s: &mut State, mut plan: Plan) -> Option<Plan> {
        if s.failed.is_empty() {
            return None;
        }
        plan.files = std::mem::take(&mut s.failed);
        // Saem do relatório as falhas que serão tentadas; as da leitura continuam lá.
        let mut again: HashSet<&Path> = plan.files.iter().map(|f| f.src.as_path()).collect();
        again.insert(&plan.options.dest);
        again.extend(plan.dirs.iter().filter(|d| !d.made).map(|d| d.dst.as_path()));
        again.extend(plan.packages.iter().map(|p| p.path.as_path()));
        plan.issues = s.issues.iter().filter(|i| !again.contains(i.path.as_path())).cloned().collect();
        plan.packages.retain(|p| paths::exists(&p.path));
        for (i, r) in plan.roots.iter_mut().enumerate() {
            r.whole = false;
            r.failed = s.failed_roots.contains(&i);
        }
        plan.options.profile = self.profile();
        Some(plan)
    }

    /// Última etapa antes de copiar. Até aqui nada foi gravado no destino. `false` se o destino não
    /// pôde ser aberto.
    fn prepare(&self, plan: &mut Plan) -> bool {
        let unread = plan.roots.iter().enumerate().filter(|(_, r)| r.failed).map(|(i, _)| i);
        self.lock().failed_roots.extend(unread);
        if (!plan.files.is_empty() || !plan.dirs.is_empty())
            && let Err(e) = make_dirs(&self.options.dest)
        {
            let msg = Failure::io("Não foi possível abrir o destino")(e).message();
            self.issue(&self.options.dest, msg, Kind::Error);
            self.n.failed.fetch_add(plan.files.len().max(1) as u64, Relaxed);
            plan.files.iter().for_each(|f| self.files.set(f.id, FileState::Failed));
            self.lock().failed = plan.files.clone();
            return false;
        }
        // Mover no mesmo volume, com a pasta inteira indo junto: basta renomear a raiz.
        let moved: Vec<bool> = plan
            .roots
            .iter()
            .map(|r| r.whole && !self.is_cancelled() && platform::rename_new(&r.src, &r.dst).is_ok())
            .collect();
        plan.dirs.retain(|d| !moved[d.root]);
        plan.files.retain(|f| {
            if moved[f.root] {
                self.files.set(f.id, FileState::Done);
                self.count_done(f.size, 0, 0);
            }
            !moved[f.root]
        });
        // O que a leitura avisou que não seria copiado foi junto com a pasta.
        let gone: Vec<&Path> =
            plan.roots.iter().zip(&moved).filter(|x| *x.1).map(|x| x.0.src.as_path()).collect();
        self.lock().issues.retain(|i| i.kind != Kind::Warning || !gone.iter().any(|g| i.path.starts_with(g)));

        // Pais antes dos filhos.
        plan.dirs.sort_by_key(|d| d.dst.components().count());
        for d in plan.dirs.iter_mut().filter(|d| d.create && !d.made) {
            if self.is_cancelled() {
                return true;
            }
            match self.insist(d.root, || platform::create_dir(&d.dst)) {
                Ok(()) => d.made = true,
                // Alguém criou a pasta depois da leitura. Não é nossa, então as datas ficam.
                Err(e) if e.kind() == ErrorKind::AlreadyExists && is_real_dir(&d.dst) => d.create = false,
                Err(e) => {
                    self.n.failed.fetch_add(1, Relaxed);
                    self.lock().failed_roots.insert(d.root);
                    let msg = Failure::io("Não foi possível criar a pasta")(e).message();
                    self.issue(&d.dst, msg, Kind::Error);
                }
            }
        }
        true
    }

    /// Copia os arquivos e só volta quando todos tiverem um resultado ou a operação for cancelada.
    fn copy_all(self: &Arc<Self>, plan: &mut Plan) {
        let files = std::mem::take(&mut plan.files);
        let plan = &*plan;
        let limit = |buffers| match self.options.threads {
            Some(n) => n.clamp(1, tuner::MAX_THREADS),
            None => tuner::limit(self.profile(), &plan.src_disk, &plan.dst_disk, self.shape.chunk, buffers),
        };
        {
            let mut s = self.lock();
            for f in files {
                let rename = plan.renames(f.root);
                let dedup = self.options.dedup != Dedup::Off && !rename && !f.link && f.size >= DEDUP_MIN;
                let item = Item {
                    file: f,
                    rename,
                    dedup,
                    placement: Placement::New,
                    lead: None,
                    tries: 0,
                    shadow: None,
                    sum: None,
                };
                self.enqueue(&mut s, item);
            }
            s.cap = limit(0);
            s.target = if self.options.threads.is_some() {
                s.cap
            } else {
                tuner::initial(s.cap, &plan.src_disk, &plan.dst_disk)
            };
            self.spawn_workers(&mut s);
        }
        self.supervise(limit);
        let workers = {
            let mut s = self.lock();
            s.stop = true;
            self.wake.notify_all();
            std::mem::take(&mut s.workers)
        };
        for w in workers {
            let _ = w.join();
        }
        // Sobrou arquivo pela metade (cancelamento): apaga o temporário.
        let left = std::mem::take(&mut self.lock().active);
        for a in left {
            if let Ok(Big { out: Some(o), .. }) = Arc::try_unwrap(a.big) {
                drop(o.file);
                self.discard(&o.tmp);
            }
        }
        self.shadows.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let lost = self.lock().lost.is_some();
        for p in self.sweep(lost) {
            let msg = "Sobrou um arquivo incompleto, que não pôde ser apagado";
            self.issue(&p, msg, Kind::Error);
        }
    }

    // ------------------------------------------------------------ disco ou rede que some

    /// Marca que um disco sumiu. As threads param de pegar trabalho até ele voltar.
    fn lose(&self, s: &mut State, root: usize) {
        s.lost = Some(root);
        s.notice.get_or_insert_with(|| LOST.into());
        self.wake.notify_all();
    }
    /// Consulta os discos em outra thread, porque a resposta de uma rede caída pode levar um minuto
    /// e o cancelamento não pode esperar por ela.
    fn places_back(&self, root: usize) -> bool {
        let (send, answer) = std::sync::mpsc::channel();
        let places = self.places.clone();
        std::thread::spawn(move || send.send(places.present(root)));
        loop {
            match answer.recv_timeout(Duration::from_millis(50)) {
                Ok(back) => return back,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !self.is_cancelled() => {}
                Err(_) => return false,
            }
        }
    }
    /// O disco voltou: apaga o que ficou pela metade e só então libera as threads.
    fn regain(&self) {
        self.sweep(false);
        let mut s = self.lock();
        s.lost = None;
        if s.notice.as_deref() == Some(LOST) {
            s.notice = None;
        }
        self.wake.notify_all();
    }
    /// Repete `f` enquanto ela falhar porque um disco sumiu, esperando ele voltar.
    fn insist<T>(&self, root: usize, mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
        loop {
            let e = match f() {
                Err(e) if may_be_lost(&e) && !self.places.present(root) => e,
                r => return r,
            };
            let mut s = self.lock();
            self.lose(&mut s, root);
            drop(s);
            loop {
                let start = Instant::now();
                while start.elapsed() < PROBE_EVERY && self.lock().lost.is_some() {
                    if self.is_cancelled() {
                        return Err(e);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                if self.lock().lost.is_none() {
                    break;
                }
                if self.places_back(root) {
                    self.regain();
                    break;
                }
            }
        }
    }
    /// Apaga um arquivo que ficou incompleto. Se não der, guarda para apagar depois.
    fn discard(&self, path: &Path) {
        if platform::remove_file(path).is_err() {
            self.orphans.lock().unwrap_or_else(|e| e.into_inner()).push(path.into());
        }
    }
    /// Tenta de novo apagar os incompletos. Devolve os que sobraram; com o disco fora, todos.
    fn sweep(&self, lost: bool) -> Vec<PathBuf> {
        let mut all = self.orphans.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|p| lost || platform::remove_file_if_exists(p).is_err());
        all.clone()
    }
    fn spawn_workers(self: &Arc<Self>, s: &mut State) {
        while s.workers.len() < s.target {
            let (id, me) = (s.workers.len(), self.clone());
            match std::thread::Builder::new().spawn(move || me.worker(id)) {
                Ok(h) => s.workers.push(h),
                // O sistema recusou mais threads: segue com as que há.
                Err(_) if id > 0 => {
                    s.target = id;
                    s.cap = id;
                }
                Err(e) => panic!("não foi possível criar nenhuma thread de cópia: {e}"),
            }
        }
    }
    /// Mede a velocidade e ajusta o número de threads até a cópia terminar.
    fn supervise(self: &Arc<Self>, limit: impl Fn(u64) -> usize) {
        let _awake = platform::KeepAwake::new();
        let mut tuner = Tuner::new();
        let mut eta = Eta::default();
        let mut last = Instant::now();
        let mut probed = Instant::now();
        let work = || self.n.copied.load(Relaxed) + self.n.checked.load(Relaxed);
        let (mut bytes, mut files) = (work(), self.n.done.load(Relaxed));
        let mut s = self.lock();
        while !s.stop && !self.is_cancelled() {
            s = self.done.wait_timeout(s, Duration::from_millis(250)).unwrap_or_else(|e| e.into_inner()).0;
            let dt = last.elapsed().as_secs_f64();
            let ending = s.stop || self.is_cancelled();
            match s.lost {
                None => probed = Instant::now(),
                Some(root) if probed.elapsed() >= PROBE_EVERY && !ending => {
                    drop(s);
                    if self.places_back(root) {
                        self.regain();
                    }
                    probed = Instant::now();
                    s = self.lock();
                    continue;
                }
                _ => {}
            }
            if dt < 0.1 && !ending {
                continue;
            }
            last = Instant::now();
            let (b, f) = (work(), self.n.done.load(Relaxed));
            // Uma falha desconta o que o arquivo tinha somado, então a diferença pode ser negativa.
            let bps = b.saturating_sub(bytes) as f64 / dt.max(0.001);
            let fps = f.saturating_sub(files) as f64 / dt.max(0.001);
            (bytes, files) = (b, f);
            if s.paused || s.lost.is_some() {
                s.speed = 0.0;
                continue;
            }
            s.seconds += dt;
            // Média de uns 5 segundos. O ajuste de threads usa a medida crua, em `bps`.
            let weight = (dt / 5.0).min(1.0);
            s.speed = if s.speed == 0.0 { bps } else { s.speed + (bps - s.speed) * weight };
            eta.record(dt, bps * dt, fps * dt);
            s.cpu = tuner.cpu();
            let left = self.left();
            s.remaining = eta.update(dt, left.0 as f64, left.1 as f64);
            let total = self.n.total.load(Relaxed) * (1 + u64::from(self.options.verify));
            let at = if total == 0 { 0.0 } else { (b as f64 / total as f64).min(1.0) as f32 };
            let speed = s.speed as f32;
            s.history.push(Sample { at, speed });
            if s.history.len() > HISTORY_MAX {
                // Joga fora um ponto sim, um não: a curva continua a mesma, com menos detalhe.
                let mut keep = false;
                s.history.retain(|_| {
                    keep = !keep;
                    keep
                });
            }
            if self.options.threads.is_none() && !ending {
                s.cap = limit(self.buffers.load(Relaxed));
                s.target = tuner.tick(s.target, s.cap, self.profile(), bps, fps);
                self.spawn_workers(&mut s);
                self.wake.notify_all();
            }
        }
    }

    /// Exclui da origem os pacotes que ficaram de fora. Só no fim, e só dos itens sem nenhuma falha.
    fn purge(&self, found: &[PackageDir], roots: &[Root]) {
        if !self.options.purge {
            self.n.kept.store(found.len() as u64, Relaxed);
            return;
        }
        self.purging.store(!found.is_empty(), Relaxed);
        let mut failed = self.lock().failed_roots.clone();
        failed.extend(self.lock().failed.iter().map(|f| f.root));
        for p in found {
            if self.is_cancelled() {
                return;
            }
            let (msg, kind) = if failed.contains(&p.root) || !p.path.starts_with(&roots[p.root].src) {
                ("Mantida na origem porque nem tudo desta pasta foi movido", Kind::Warning)
            } else if packages::remove(&p.path, &self.cancelled, &self.n.removed) {
                ("Excluída da origem", Kind::Excluded)
            } else {
                ("Não foi possível excluir tudo. Algum arquivo está em uso ou sem permissão", Kind::Warning)
            };
            let n = if kind == Kind::Excluded { &self.n.purged } else { &self.n.kept };
            n.fetch_add(1, Relaxed);
            self.issue(&p.path, msg, kind);
        }
    }

    /// Acerta datas e permissões das pastas criadas e, ao mover, remove da origem as vazias.
    fn finish_dirs(&self, dirs: &mut [Dir]) {
        // De dentro para fora, para que mexer no filho não altere a data do pai.
        dirs.sort_by_key(|d| std::cmp::Reverse(d.dst.components().count()));
        for d in dirs {
            if let (true, Some(a)) = (d.made, &d.attrs) {
                a.apply_dir(&d.dst);
                self.copy_security(&d.src, &d.dst);
            }
            if self.options.move_files && !self.is_cancelled() {
                let _ = platform::remove_dir(&d.src); // falha se não estiver vazia, e é o que se quer
            }
        }
    }

    /// Permissões, se pedidas. Perdê-las não invalida a cópia, mas precisa aparecer no relatório.
    fn copy_security(&self, from: &Path, to: &Path) {
        if !self.secure.load(Relaxed) {
            return;
        }
        match platform::copy_security(from, to) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::Unsupported => {
                if self.secure.swap(false, Relaxed) {
                    let msg = "Este destino não guarda permissões; os arquivos foram copiados sem elas";
                    self.issue(&self.options.dest, msg, Kind::Warning);
                }
            }
            Err(e) => {
                let msg = format!("Copiado, mas sem as permissões: {}", crate::error::describe(&e));
                self.issue(from, msg, Kind::Warning);
            }
        }
    }
    /// Distingue arquivos de mesmo conteúdo que não podem ser vinculados entre si.
    fn link_class(&self, item: &Item) -> u32 {
        let own = item.file.attrs.link_class();
        if self.options.permissions { own ^ platform::security_class(item.source()) } else { own }
    }

    /// Grava no destino o arquivo de checksum do que foi copiado.
    fn write_sums(&self, roots: &[Root]) {
        let sums = std::mem::take(&mut self.lock().sums);
        let Some(algorithm) = self.options.checksum.filter(|_| !sums.is_empty() && !self.is_cancelled())
        else {
            return;
        };
        let dest = &self.options.dest;
        let named = if let [one] = roots { &one.dst } else { dest };
        match checksum::write(&dest.join(checksum::file_name(named, algorithm)), sums) {
            Ok(path) => self.issue(&path, "Checksums dos arquivos copiados", Kind::Info),
            Err(e) => {
                self.n.failed.fetch_add(1, Relaxed);
                let msg = Failure::io("Não foi possível gravar os checksums")(e).message();
                self.issue(dest, msg, Kind::Error);
            }
        }
    }

    // ------------------------------------------------------------ filas

    fn enqueue(&self, s: &mut State, item: Item) {
        self.files.set(item.file.id, FileState::Waiting);
        let whole = item.rename || item.file.link || item.file.size <= self.shape.small_max;
        if whole {
            s.small.push_back(item)
        } else {
            s.big.push_back(item)
        }
        self.wake.notify_one();
    }

    /// Próximo trabalho desta thread. `None` = pode encerrar. É aqui que se percebe que tudo acabou.
    fn take(&self, id: usize, buffer: &mut Option<Buffer>) -> Option<Task> {
        let mut s = self.lock();
        loop {
            if s.stop || self.is_cancelled() {
                self.done.notify_all();
                return None;
            }
            if s.busy == 0 && s.small.is_empty() && s.big.is_empty() && s.active.is_empty() {
                if !s.locked.is_empty() {
                    // Só agora, para a pergunta de administrador aparecer uma vez e não segurar o resto.
                    s.busy += 1;
                    s.unlocking = s.locked.len() as u64;
                    return Some(Task::Unlock(std::mem::take(&mut s.locked)));
                }
                s.stop = true;
                self.wake.notify_all();
                self.done.notify_all();
                return None;
            }
            if id < s.target && !s.paused && s.lost.is_none() {
                let task = self.pick(&mut s);
                if task.is_some() {
                    s.busy += 1;
                    return task;
                }
            }
            if id >= s.target && buffer.take().is_some() {
                self.buffers.fetch_sub(self.shape.chunk as u64, Relaxed);
            }
            s = self.wake.wait_timeout(s, Duration::from_millis(60)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    fn pick(&self, s: &mut State) -> Option<Task> {
        // Metade das threads fica nos arquivos grandes enquanto houver pequenos.
        let half = (s.target / 2).max(1);
        if s.small.is_empty() || s.busy_big < half {
            let depth = self.shape.depth;
            if let Some(a) = s.active.iter_mut().find(|a| a.next < a.big.chunks && a.inflight < depth) {
                a.next += 1;
                a.inflight += 1;
                s.busy_big += 1;
                return Some(Task::Chunk(a.big.clone(), a.next - 1));
            }
            if s.active.len() + s.opening < self.shape.big_max.min(half)
                && let Some(item) = s.big.pop_front()
            {
                s.opening += 1;
                s.busy_big += 1;
                return Some(Task::Open(item));
            }
        }
        let item = s.small.pop_front()?;
        s.current = Some(item.file.src.clone());
        Some(Task::Small(item))
    }

    fn worker(self: Arc<Self>, id: usize) {
        platform::lower_priority(self.profile());
        let mut buffer = None;
        while let Some(task) = self.take(id, &mut buffer) {
            if buffer.is_none() {
                buffer = Buffer::new(self.shape.chunk);
                if buffer.is_some() {
                    self.buffers.fetch_add(self.shape.chunk as u64, Relaxed);
                }
            }
            let big = !matches!(task, Task::Small(_) | Task::Unlock(_));
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &mut buffer {
                Some(b) => self.perform(task, b),
                None => self.give_back(task),
            }));
            if result.is_err() {
                // Um defeito do programa não pode deixar a operação esperando para sempre, nem
                // seguir adiante e apagar origens.
                self.n.failed.fetch_add(1, Relaxed);
                self.issue(&self.options.dest, "Erro interno. A operação foi cancelada", Kind::Error);
                self.cancel();
            }
            let mut s = self.lock();
            s.busy -= 1;
            s.busy_big -= usize::from(big);
            drop(s);
            self.wake.notify_one();
        }
        if buffer.is_some() {
            self.buffers.fetch_sub(self.shape.chunk as u64, Relaxed);
        }
    }
    fn perform(&self, task: Task, buf: &mut Buffer) {
        match task {
            Task::Small(item) => self.do_small(item, buf),
            Task::Open(item) => {
                self.open_big(item, buf);
                self.lock().opening -= 1;
            }
            Task::Chunk(big, i) => self.do_chunk(&big, i, buf),
            Task::Unlock(items) => self.unlock(items),
        }
    }
    /// Sem memória para o buffer: devolve o trabalho e usa menos threads.
    fn give_back(&self, task: Task) {
        {
            let mut s = self.lock();
            s.target = (s.target / 2).max(1);
            match task {
                Task::Small(i) => s.small.push_front(i),
                Task::Unlock(items) => s.locked = items,
                Task::Open(i) => {
                    s.opening -= 1;
                    s.big.push_front(i);
                }
                Task::Chunk(big, i) => {
                    drop(s);
                    let e = io::Error::from(ErrorKind::OutOfMemory);
                    self.end_chunk(&big, i, Err(Failure::io("Falta de memória")(e)));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    // ------------------------------------------------------------ resultado de cada arquivo

    /// Soma um arquivo pronto. `copied` e `checked` são os bytes dele que já tinham sido somados.
    fn count_done(&self, size: u64, copied: u64, checked: u64) {
        self.n.copied.fetch_add(size - copied, Relaxed);
        if self.options.verify {
            self.n.checked.fetch_add(size - checked, Relaxed);
        }
        self.n.done.fetch_add(1, Relaxed);
    }

    /// Marca os arquivos e já tira da fila os que não começaram, mesmo com a operação pausada.
    fn skip_files(&self, ids: &[usize]) {
        let mut out = Vec::new();
        let mut s = self.lock();
        ids.iter().filter(|i| **i < self.files.len()).for_each(|i| self.files.set_unwanted(*i, true));
        let State { small, big, .. } = &mut *s;
        for queue in [small, big] {
            for item in std::mem::take(queue) {
                if self.unwanted(&item) { out.push(item) } else { queue.push_back(item) }
            }
        }
        // Conta como ocupado até `skip` terminar, para a operação não acabar no meio.
        s.busy += 1;
        drop(s);
        out.into_iter().for_each(|i| self.skip_unwanted(i));
        self.lock().busy -= 1;
        self.wake.notify_all();
    }
    fn unwanted(&self, item: &Item) -> bool {
        self.files.unwanted(item.file.id)
    }
    /// Pula um arquivo a pedido. A pasta não foi inteira, então os pacotes dela ficam na origem.
    fn skip_unwanted(&self, item: Item) {
        self.lock().failed_roots.insert(item.file.root);
        self.skip(item);
    }

    /// Conclui um arquivo. É o único lugar que apaga a origem ao mover entre discos.
    fn done(&self, item: Item, dst: &Path, hash: u128, copied: u64, checked: u64) {
        let f = &item.file;
        if self.options.move_files && !item.rename {
            // Última checagem: se a origem mudou depois de conferida, a versão nova só existe nela.
            let removed = self.insist(f.root, || {
                let m = f.src.symlink_metadata()?;
                if item.shadow.is_some() || !(f.link || unchanged(&m, f)) {
                    return Ok(false);
                }
                platform::remove_file(&f.src).map(|()| true)
            });
            let why = match removed {
                Ok(true) => None,
                Ok(false) if item.shadow.is_some() => Some("ela estava em uso".into()),
                Ok(false) => Some("ela mudou durante a cópia".into()),
                Err(e) => Some(crate::error::describe(&e)),
            };
            if let Some(why) = why {
                self.lock().failed_roots.insert(f.root);
                self.issue(&f.src, format!("Copiado, mas a origem não foi apagada: {why}"), Kind::Warning);
            }
        }
        self.files.set(f.id, FileState::Done);
        self.count_done(f.size, copied, checked);
        if let Some(sum) = &item.sum {
            self.lock().sums.push((dst.into(), sum.clone()));
        }
        if let Some(key) = item.lead {
            let ready = Copied {
                path: dst.into(),
                hash,
                size: f.size,
                attrs: f.attrs,
                class: key.class,
                sum: item.sum.clone(),
            };
            let mut s = self.lock();
            if let Some(Known::Copying(waiting)) = s.known.insert(key, Known::Ready(ready)) {
                waiting.into_iter().for_each(|i| self.enqueue(&mut s, i));
            }
        }
    }
    /// O item era o primeiro de um conteúdo e não ficou pronto: o próximo da espera assume.
    fn release_lead(&self, s: &mut State, item: &mut Item) {
        if let Some(key) = item.lead.take()
            && let Some(Known::Copying(waiting)) = s.known.remove(&key)
        {
            waiting.into_iter().for_each(|i| self.enqueue(s, i));
        }
    }
    fn skip(&self, mut item: Item) {
        self.files.set(item.file.id, FileState::Skipped);
        self.n.skipped.fetch_add(1, Relaxed);
        self.n.total.fetch_sub(item.file.size, Relaxed);
        let mut s = self.lock();
        self.release_lead(&mut s, &mut item);
    }
    /// Trata uma falha: pausa se o disco encheu ou sumiu, tenta de novo se fizer sentido, ou registra.
    fn fail(&self, mut item: Item, f: Failure) {
        if self.is_cancelled() {
            return;
        }
        if self.unwanted(&item) {
            return self.skip_unwanted(item);
        }
        if f.already_exists() {
            // O destino apareceu depois da leitura inicial: vira um conflito como os outros.
            item.file.exists = true;
            let mut s = self.lock();
            return self.enqueue(&mut s, item);
        }
        let (reaction, root) = (f.reaction(), item.file.root);
        if f.may_be_lost() {
            let present = self.places.present(root);
            // Uma conexão instável derruba operações sem que o disco chegue a sumir: espera um pouco,
            // mas não para sempre.
            let flaky = reaction == Reaction::Gone && item.tries < FLAKY_TRIES;
            if !present || flaky {
                item.tries += u32::from(present);
                let mut s = self.lock();
                self.lose(&mut s, root);
                return self.enqueue(&mut s, item);
            }
        }
        let mut s = self.lock();
        if reaction == Reaction::Full {
            s.paused = true;
            s.notice.get_or_insert_with(|| "O destino está cheio. Libere espaço para continuar.".into());
            return self.enqueue(&mut s, item);
        }
        if reaction == Reaction::Retry && item.tries < 2 {
            item.tries += 1;
            return self.enqueue(&mut s, item);
        }
        let can_unlock = self.options.locked_files && item.shadow.is_none() && !item.rename;
        if can_unlock && f.in_use() && platform::local_root(&item.file.src).is_some() {
            self.release_lead(&mut s, &mut item);
            self.files.set(item.file.id, FileState::Waiting);
            s.locked.push((item, f));
            return;
        }
        drop(s);
        self.give_up(item, f.message());
    }
    /// Registra que o arquivo falhou de vez.
    fn give_up(&self, mut item: Item, msg: String) {
        self.files.set(item.file.id, FileState::Failed);
        self.n.failed.fetch_add(1, Relaxed);
        self.n.total.fetch_sub(item.file.size, Relaxed);
        let mut s = self.lock();
        s.failed.push(item.file.clone());
        s.issues.push(Issue { path: item.file.src.clone(), msg, kind: Kind::Error });
        self.release_lead(&mut s, &mut item);
    }
    /// Lê os arquivos em uso de um instantâneo do disco deles, um por disco.
    fn unlock(&self, items: Vec<(Item, Failure)>) {
        let mut made: HashMap<PathBuf, Result<Shadow, String>> = HashMap::new();
        for (mut item, f) in items {
            if self.is_cancelled() {
                return;
            }
            let Some(root) = platform::local_root(&item.file.src) else {
                self.give_up(item, f.message());
                continue;
            };
            let shadow = made.entry(root).or_insert_with_key(|root| {
                Shadow::create(root, &|| self.is_cancelled()).map_err(|e| crate::error::describe(&e))
            });
            match shadow {
                Ok(s) => item.shadow = s.path(&item.file.src),
                Err(why) => {
                    self.give_up(item, format!("{}. Não deu para copiar assim mesmo: {why}", f.message()));
                    continue;
                }
            }
            item.tries = 0;
            self.enqueue(&mut self.lock(), item);
        }
        self.shadows.lock().unwrap_or_else(|e| e.into_inner()).extend(made.into_values().flatten());
        self.lock().unlocking = 0;
    }

    /// Primeiro passo de todo arquivo. `None` = foi pulado.
    fn accept(&self, item: Item) -> Option<Item> {
        if self.unwanted(&item) {
            self.skip_unwanted(item);
            return None;
        }
        self.files.set(item.file.id, FileState::Copying);
        self.settle(item)
    }
    /// Decide sobre um destino que já existe. `None` = o arquivo foi pulado.
    fn settle(&self, mut item: Item) -> Option<Item> {
        {
            // Uma tentativa anterior pode ter deixado aqui um arquivo pela metade.
            let mut orphans = self.orphans.lock().unwrap_or_else(|e| e.into_inner());
            orphans.retain(|p| *p != item.file.dst || platform::remove_file_if_exists(p).is_err());
        }
        if !item.file.exists {
            return Some(item);
        }
        item.placement = match item.file.dst.symlink_metadata() {
            Err(_) => Placement::New, // sumiu nesse meio-tempo
            Ok(m) if m.is_dir() => Placement::Numbered,
            Ok(m) => {
                let f = &item.file;
                let (a, b) = (f.attrs.modified, m.modified().unwrap_or(std::time::UNIX_EPOCH));
                let apart = a.duration_since(b).unwrap_or_else(|e| e.duration());
                let same = if f.link {
                    m.is_symlink() && fs::read_link(&f.src).ok() == fs::read_link(&f.dst).ok()
                } else {
                    m.is_file() && m.len() == f.size && apart <= TOLERANCE
                };
                let keep = match self.options.policy {
                    Policy::Skip => true,
                    Policy::Different => same,
                    Policy::Newer => a <= b + TOLERANCE,
                    Policy::Overwrite | Policy::KeepBoth => false,
                };
                if keep {
                    self.skip(item);
                    return None;
                }
                if self.options.policy == Policy::KeepBoth { Placement::Numbered } else { Placement::Replace }
            }
        };
        Some(item)
    }

    // ------------------------------------------------------------ repetidos

    /// Registra um conteúdo. Se outro item com ele estiver em andamento, `item` fica na espera.
    fn claim(&self, item: &mut Option<Item>, key: Key) -> Claim {
        let mut s = self.lock();
        match s.known.get_mut(&key) {
            None => {
                s.known.insert(key, Known::Copying(Vec::new()));
                if let Some(i) = item {
                    i.lead = Some(key);
                }
                Claim::First
            }
            Some(Known::Copying(waiting)) => {
                if let Some(i) = item.take() {
                    self.files.set(i.file.id, FileState::Waiting);
                    waiting.push(i);
                }
                Claim::Wait
            }
            Some(Known::Ready(c)) => Claim::Twin(c.clone()),
        }
    }
    /// Resolve um repetido, criando o vínculo ou pulando. Devolve o item se for para copiar normalmente.
    fn link_to(&self, mut item: Item, twin: &Copied) -> Option<Item> {
        item.sum = twin.sum.clone();
        let f = &item.file;
        let report = |msg: &str| {
            self.issue(&f.src, format!("{msg} {}", twin.path.display()), Kind::Duplicate);
            self.n.dup_files.fetch_add(1, Relaxed);
            self.n.dup_bytes.fetch_add(f.size, Relaxed);
        };
        // Alguém pode ter mexido no arquivo já copiado.
        let intact = twin.path.symlink_metadata().is_ok_and(|m| {
            m.is_file() && m.len() == twin.size && m.modified().is_ok_and(|t| t == twin.attrs.modified)
        });
        if !intact {
            return Some(item);
        }
        if self.options.dedup == Dedup::Skip {
            report("Repetido, não copiado. Igual a");
            self.skip(item);
            return None;
        }
        if !self.links.load(Relaxed) {
            return Some(item);
        }
        let tmp = paths::temp(&f.dst);
        if let Err(e) = fs::hard_link(&twin.path, &tmp) {
            let passing = matches!(e.kind(), ErrorKind::TooManyLinks | ErrorKind::NotFound);
            if !passing && self.links.swap(false, Relaxed) {
                let msg = "Este destino não aceita vínculos; os repetidos foram copiados normalmente";
                self.issue(&self.options.dest, msg, Kind::Warning);
            }
            return Some(item);
        }
        let dst = commit(&tmp, &item);
        // Se o destino já era este mesmo arquivo, o rename do Unix não faz nada e deixa o temporário.
        let _ = platform::remove_file_if_exists(&tmp);
        match dst {
            Ok(dst) => {
                report("Repetido, vinculado a");
                let id = f.id;
                self.done(item, &dst, twin.hash, 0, 0);
                self.files.set(id, FileState::Linked);
                None
            }
            Err(_) => Some(item),
        }
    }

    // ------------------------------------------------------------ arquivos pequenos

    fn do_small(&self, item: Item, buf: &mut Buffer) {
        let Some(item) = self.accept(item) else { return };
        if item.rename {
            return self.do_rename(item);
        }
        if item.file.link {
            return self.do_link(item);
        }
        self.copy_small(item, buf);
    }
    fn do_rename(&self, mut item: Item) {
        match commit(&item.file.src, &item) {
            Ok(dst) => self.done(item, &dst, 0, 0, 0),
            Err(Failure { cause: Cause::Io(e), .. }) if e.kind() == ErrorKind::CrossesDevices => {
                item.rename = false;
                let mut s = self.lock();
                self.enqueue(&mut s, item);
            }
            Err(f) => self.fail(item, f),
        }
    }
    /// Recria um link simbólico com o mesmo alvo.
    fn do_link(&self, item: Item) {
        let tmp = paths::temp(&item.file.dst);
        let result = fs::read_link(&item.file.src)
            .and_then(|target| platform::symlink(&target, &tmp))
            .map_err(Failure::io("Não foi possível copiar o link"))
            .and_then(|()| commit(&tmp, &item));
        match result {
            Ok(dst) => self.done(item, &dst, 0, 0, 0),
            Err(f) => {
                self.discard(&tmp);
                self.fail(item, f);
            }
        }
    }

    /// Abre a origem e atualiza tamanho e datas com o que está de fato no arquivo.
    fn open_source(&self, item: &mut Item) -> Outcome<File> {
        let file = platform::open_read(item.source()).map_err(Failure::read("Não foi possível abrir"))?;
        let m = file.metadata().map_err(Failure::read("Não foi possível ler"))?;
        let f = &mut item.file;
        if !m.is_file() {
            return Err(Failure::new("Não foi possível ler", Cause::Changed));
        }
        self.n.total.fetch_add(m.len(), Relaxed);
        self.n.total.fetch_sub(f.size, Relaxed);
        f.size = m.len();
        f.attrs = Attrs::of(&m);
        Ok(file)
    }

    /// Ordem: ler, procurar repetido, gravar, conferir, dar o nome definitivo, concluir.
    fn copy_small(&self, mut item: Item, buf: &mut Buffer) {
        let src = match self.open_source(&mut item) {
            Ok(f) => f,
            Err(e) => return self.fail(item, e),
        };
        let size = item.file.size;
        if size > self.shape.small_max {
            let mut s = self.lock(); // cresceu desde a leitura inicial
            return self.enqueue(&mut s, item);
        }
        let len = size as usize;
        match read_full(&src, &mut buf[..len], 0) {
            Ok(n) if n == len => {}
            Ok(_) => return self.fail(item, Failure::new("Leitura incompleta", Cause::Changed)),
            Err(e) => return self.fail(item, Failure::read("Erro de leitura")(e)),
        }
        // Sai quase de graça: os dados já estão na memória.
        let hash = if self.options.verify || item.dedup { xxh3_128(&buf[..len]) } else { 0 };
        item.sum = self.options.checksum.map(|a| Hasher::of(a, &buf[..len]));
        if item.dedup && item.lead.is_none() {
            let key = Key { size, full: true, hash, class: self.link_class(&item) };
            let mut slot = Some(item);
            let twin = match self.claim(&mut slot, key) {
                Claim::Twin(t) => Some(t),
                _ => None,
            };
            let Some(i) = slot else { return };
            item = i;
            if let Some(t) = twin {
                match self.link_to(item, &t) {
                    Some(i) => item = Item { dedup: false, ..i },
                    None => return,
                }
            }
        }
        // Nome definitivo já na criação quando ele está livre; senão, um temporário ao lado.
        let direct = item.placement == Placement::New;
        let out = if direct { item.file.dst.clone() } else { paths::temp(&item.file.dst) };
        let file = match platform::create_new(&out) {
            Ok(f) => f,
            Err(e) => return self.fail(item, Failure::io("Não foi possível criar no destino")(e)),
        };
        let written = self.write_small(&item, &src, file, &out, buf, hash);
        let result = written.and_then(|()| if direct { Ok(out.clone()) } else { commit(&out, &item) });
        match result {
            Ok(dst) => self.done(item, &dst, hash, 0, 0),
            Err(f) => {
                self.discard(&out);
                self.fail(item, f);
            }
        }
    }
    fn write_small(
        &self,
        item: &Item,
        src: &File,
        file: File,
        out: &Path,
        buf: &mut Buffer,
        hash: u128,
    ) -> Outcome {
        let f = &item.file;
        let len = f.size as usize;
        write_full(&file, &buf[..len], 0).map_err(Failure::io("Erro de gravação"))?;
        self.finish_output(item, src, file, out)?;
        if self.options.verify {
            let check = Failure::io("Conferência");
            // Sem cache, o tamanho pedido precisa ser múltiplo do setor.
            let want = len.next_multiple_of(PAGE).min(buf.len());
            let n =
                platform::open_verify(out).and_then(|v| read_full(&v, &mut buf[..want], 0)).map_err(check)?;
            if n != len || xxh3_128(&buf[..len]) != hash {
                return Err(Failure::new("Conferência", Cause::Mismatch));
            }
        }
        still_same(src, f)?;
        f.attrs.apply_mode(out);
        self.copy_security(item.source(), out);
        Ok(())
    }
    /// Fluxos extras, datas e, se for conferir, gravação efetiva no disco.
    fn finish_output(&self, item: &Item, src: &File, file: File, out: &Path) -> Outcome {
        let f = &item.file;
        if !platform::copy_streams(src, item.source(), out) {
            self.issue(&f.src, "Dados extras do NTFS não puderam ser copiados", Kind::Warning);
        }
        f.attrs.apply_times(&file).map_err(Failure::io("Não foi possível acertar a data"))?;
        if self.options.verify {
            platform::flush_for_verify(&file).map_err(Failure::io("Erro de gravação"))?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ arquivos grandes

    /// Abre um arquivo grande e escolhe a primeira fase: copiar ou, se parecer repetido, só ler.
    fn open_big(&self, item: Item, buf: &mut Buffer) {
        let Some(mut item) = self.accept(item) else { return };
        let src = match self.open_source(&mut item) {
            Ok(f) => f,
            Err(e) => return self.fail(item, e),
        };
        let size = item.file.size;
        if size <= self.shape.small_max {
            let mut s = self.lock(); // encolheu desde a leitura inicial
            return self.enqueue(&mut s, item);
        }
        if item.dedup && item.lead.is_none() {
            // Só lê o arquivo inteiro se a amostra bater com outro do mesmo tamanho.
            let sample = &mut buf[..2 * PROBE];
            let (a, b) = sample.split_at_mut(PROBE);
            let read = read_full(&src, a, 0).and_then(|_| read_full(&src, b, size - PROBE as u64));
            if let Err(e) = read {
                return self.fail(item, Failure::read("Erro de leitura")(e));
            }
            let key = Key { size, full: false, hash: xxh3_128(sample), class: self.link_class(&item) };
            let mut slot = Some(item);
            let twin = matches!(self.claim(&mut slot, key), Claim::Twin(_));
            let Some(i) = slot else { return };
            if twin {
                return self.activate(self.stage(i, Stage::Hash, src, None, Vec::new()));
            }
            item = i;
        }
        self.begin_copy(item, src);
    }
    fn stage(&self, item: Item, stage: Stage, src: File, out: Option<Output>, expected: Vec<u128>) -> Big {
        let chunks = item.file.size.div_ceil(self.shape.chunk as u64);
        let hasher = self.options.checksum.filter(|_| stage == Stage::Copy).map(Hasher::new);
        Big {
            item,
            stage,
            src,
            out,
            chunks,
            hashes: Mutex::new(vec![0; chunks as usize]),
            expected,
            hasher: Mutex::new(hasher),
            copied: AtomicU64::new(0),
            checked: AtomicU64::new(0),
            order: Mutex::new(Order { next: 0, failure: None }),
            turn: Condvar::new(),
        }
    }
    fn activate(&self, big: Big) {
        self.lock().active.push(Active { big: Arc::new(big), next: 0, inflight: 0 });
        self.wake.notify_all();
    }
    fn begin_copy(&self, item: Item, src: File) {
        let tmp = paths::temp(&item.file.dst);
        let file = match platform::create_new(&tmp) {
            Ok(f) => f,
            Err(e) => return self.fail(item, Failure::io("Não foi possível criar no destino")(e)),
        };
        if let Err(e) = platform::reserve(&file, item.file.size) {
            drop(file);
            self.discard(&tmp);
            return self.fail(item, Failure::io("Não foi possível reservar espaço")(e));
        }
        self.activate(self.stage(item, Stage::Copy, src, Some(Output { tmp, file }), Vec::new()));
    }

    fn do_chunk(&self, b: &Arc<Big>, i: u64, buf: &mut Buffer) {
        self.files.follow(b.item.file.id);
        let result = self.run_chunk(b, i, buf);
        self.end_chunk(b, i, result);
    }
    /// Lê em paralelo com as outras threads. Na cópia, espera a vez para gravar.
    fn run_chunk(&self, b: &Big, i: u64, buf: &mut Buffer) -> Outcome {
        let order = || b.order.lock().unwrap_or_else(|e| e.into_inner());
        if order().failure.is_some() {
            return Ok(()); // o arquivo já falhou; este bloco não importa mais
        }
        if self.is_cancelled() {
            // Tem que contar como falha: pular um bloco em silêncio deixaria os outros esperando a
            // vez para sempre.
            return Err(Failure::new("Cancelado", Cause::Changed));
        }
        if self.unwanted(&b.item) {
            // Encerra o arquivo pelo caminho das falhas, que apaga o temporário. `fail` o conta como pulado.
            return Err(Failure::new("Pulado", Cause::Changed));
        }
        let chunk = self.shape.chunk as u64;
        let offset = i * chunk;
        let len = chunk.min(b.item.file.size - offset) as usize;
        let verifying = b.stage == Stage::Verify;
        let (what, short) =
            if verifying { ("Conferência", Cause::Mismatch) } else { ("Erro de leitura", Cause::Changed) };
        let n = if verifying {
            let tmp = &b.out.as_ref().expect("a conferência sempre tem saída").tmp;
            let want = len.next_multiple_of(PAGE).min(buf.len());
            platform::open_verify(tmp).and_then(|v| read_full(&v, &mut buf[..want], offset))
        } else {
            let own = platform::reopen(&b.src);
            read_full(own.as_ref().unwrap_or(&b.src), &mut buf[..len], offset)
        };
        let failed = |e| if verifying { Failure::io(what)(e) } else { Failure::read(what)(e) };
        if n.map_err(failed)? < len {
            return Err(Failure::new(what, short));
        }
        let data = &buf[..len];
        if self.options.verify || self.options.dedup != Dedup::Off {
            let hash = xxh3_128(data);
            if verifying && hash != b.expected[i as usize] {
                return Err(Failure::new(what, Cause::Mismatch));
            }
            b.hashes.lock().unwrap_or_else(|e| e.into_inner())[i as usize] = hash;
        }
        if b.stage == Stage::Copy {
            let mut o = order();
            while o.next != i && o.failure.is_none() {
                o = b.turn.wait(o).unwrap_or_else(|e| e.into_inner());
            }
            if o.failure.is_some() {
                return Ok(());
            }
            drop(o); // só a thread da vez chega aqui, então não precisa segurar a trava
            let out = &b.out.as_ref().expect("a cópia sempre tem saída").file;
            if let Some(h) = b.hasher.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                h.update(data);
            }
            write_full(out, data, offset).map_err(Failure::io("Erro de gravação"))?;
        }
        let (all, own) = match b.stage {
            Stage::Copy => (&self.n.copied, &b.copied),
            Stage::Verify => (&self.n.checked, &b.checked),
            Stage::Hash => return Ok(()),
        };
        all.fetch_add(len as u64, Relaxed);
        own.fetch_add(len as u64, Relaxed);
        Ok(())
    }
    /// Passa a vez. A última thread de cada fase chama `finish_stage`.
    fn end_chunk(&self, b: &Arc<Big>, i: u64, result: Outcome) {
        let failed = {
            let mut o = b.order.lock().unwrap_or_else(|e| e.into_inner());
            match result {
                Ok(()) if b.stage == Stage::Copy && o.failure.is_none() => o.next = i + 1,
                Ok(()) => {}
                Err(f) => {
                    o.failure.get_or_insert(f);
                }
            }
            o.failure.is_some()
        };
        b.turn.notify_all();
        let last = {
            let mut s = self.lock();
            let at = s.active.iter().position(|a| Arc::ptr_eq(&a.big, b)).expect("arquivo fora da lista");
            let a = &mut s.active[at];
            a.inflight -= 1;
            if failed {
                a.next = b.chunks; // não entrega mais blocos
            }
            let last = a.inflight == 0 && a.next == b.chunks && !self.is_cancelled();
            if last {
                s.active.remove(at);
                s.opening += 1; // continua ocupando a vaga enquanto muda de fase
            }
            last
        };
        if last {
            self.finish_stage(b);
            self.lock().opening -= 1;
        } else {
            self.wake.notify_one();
        }
    }

    /// Passa para a fase seguinte (Hash, Copy, Verify) ou conclui o arquivo.
    fn finish_stage(&self, b: &Big) {
        let failure = b.order.lock().unwrap_or_else(|e| e.into_inner()).failure.take();
        let result = match failure {
            Some(f) => Err(f),
            None => self.advance(b),
        };
        if let Err(f) = result {
            if let Some(o) = &b.out {
                self.discard(&o.tmp);
            }
            self.n.copied.fetch_sub(b.copied.load(Relaxed), Relaxed);
            self.n.checked.fetch_sub(b.checked.load(Relaxed), Relaxed);
            self.fail(b.item.clone(), f);
        }
    }
    fn advance(&self, b: &Big) -> Outcome {
        let f = &b.item.file;
        let hashes = b.hashes.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // O hash do arquivo é o hash dos hashes dos blocos, o que dispensa calcular em ordem.
        let full = xxh3_128(&hashes.iter().flat_map(|h| h.to_le_bytes()).collect::<Vec<u8>>());
        let mut item = b.item.clone();
        if let Some(h) = b.hasher.lock().unwrap_or_else(|e| e.into_inner()).take() {
            item.sum = Some(h.finish());
        }
        let reuse = || b.src.try_clone().map_err(Failure::io("Não foi possível abrir"));
        match (b.stage, &b.out) {
            (Stage::Hash, _) => {
                still_same(&b.src, f)?;
                let src = reuse()?;
                self.after_hash(item, src, full);
                return Ok(());
            }
            (Stage::Copy, Some(o)) => {
                let file = o.file.try_clone().map_err(Failure::io("Erro de gravação"))?;
                self.finish_output(&item, &b.src, file, &o.tmp)?;
                if self.options.verify {
                    let src = reuse()?;
                    let file = o.file.try_clone().map_err(Failure::io("Erro de gravação"))?;
                    let out = Output { tmp: o.tmp.clone(), file };
                    let next = self.stage(item, Stage::Verify, src, Some(out), hashes);
                    next.copied.store(b.copied.load(Relaxed), Relaxed);
                    self.files.set(f.id, FileState::Verifying);
                    self.activate(next);
                    return Ok(());
                }
            }
            _ => {}
        }
        let o = b.out.as_ref().expect("só a fase Hash não tem saída");
        still_same(&b.src, f)?;
        f.attrs.apply_mode(&o.tmp);
        self.copy_security(item.source(), &o.tmp);
        let dst = commit(&o.tmp, &item)?;
        self.done(item, &dst, full, b.copied.load(Relaxed), b.checked.load(Relaxed));
        Ok(())
    }
    /// A amostra bateu, mas quem decide é o conteúdo inteiro.
    fn after_hash(&self, item: Item, src: File, hash: u128) {
        let key = Key { size: item.file.size, full: true, hash, class: self.link_class(&item) };
        let mut slot = Some(item);
        // Os arquivos grandes prontos ficam registrados pela amostra; os que só têm a amostra igual,
        // pelo conteúdo inteiro.
        let by_sample = self.lock().known.values().find_map(|k| match k {
            Known::Ready(c) if c.hash == hash && c.size == key.size => Some(c.clone()),
            _ => None,
        });
        let twin = match by_sample {
            Some(c) if c.class == key.class => Some(c),
            _ => match self.claim(&mut slot, key) {
                Claim::Twin(t) => Some(t),
                _ => None,
            },
        };
        let Some(mut item) = slot else { return };
        if let Some(t) = twin {
            match self.link_to(item, &t) {
                Some(i) => item = Item { dedup: false, ..i },
                None => return,
            }
        }
        self.begin_copy(item, src);
    }

    /// Bytes de trabalho e arquivos que faltam.
    fn left(&self) -> (u64, u64) {
        let get = |c: &AtomicU64| c.load(Relaxed);
        let n = &self.n;
        let work = get(&n.total) * (1 + u64::from(self.options.verify));
        let settled = get(&n.done) + get(&n.skipped) + get(&n.failed);
        let files = get(&n.files).saturating_sub(settled);
        (work.saturating_sub(get(&n.copied) + get(&n.checked)), files)
    }
    fn snapshot(&self) -> Snapshot {
        let get = |c: &AtomicU64| c.load(Relaxed);
        let n = &self.n;
        let total = get(&n.total);
        let work_total = total * (1 + u64::from(self.options.verify));
        let memory = platform::memory().filter(|m| m.total > 0);
        let s = self.lock();
        let big = s.active.first().map(|a| a.big.item.file.src.clone());
        Snapshot {
            finished: self.finished.load(Relaxed),
            cancelled: self.is_cancelled(),
            paused: s.paused || s.lost.is_some(),
            reconnecting: s.lost.is_some(),
            unlocking: s.unlocking,
            notice: s.notice.clone(),
            bytes_total: total,
            bytes_done: get(&n.copied).min(total),
            work_total,
            work_done: (get(&n.copied) + get(&n.checked)).min(work_total),
            files_total: get(&n.files),
            files_done: get(&n.done),
            files_skipped: get(&n.skipped),
            files_failed: get(&n.failed),
            dup_files: get(&n.dup_files),
            dup_bytes: get(&n.dup_bytes),
            excluded: self.excluded,
            packages_purged: get(&n.purged),
            packages_kept: get(&n.kept),
            speed: s.speed,
            remaining: s.remaining,
            seconds: s.seconds,
            threads: s.target,
            current: big.or_else(|| s.current.clone()),
            cpu: s.cpu,
            memory: memory.map_or(0, |m| (100 - 100 * m.available.min(m.total) / m.total) as u8),
            purging: self.purging.load(Relaxed) && !self.finished.load(Relaxed),
            purged_files: get(&n.removed),
        }
    }
}

/// Dá o nome definitivo a `from`. O arquivo antigo só some aqui, com o novo já pronto.
fn commit(from: &Path, item: &Item) -> Outcome<PathBuf> {
    let f = &item.file;
    let what = if item.rename { "Não foi possível mover" } else { "Não foi possível concluir" };
    match item.placement {
        Placement::New => {
            platform::rename_new(from, &f.dst).map_err(Failure::io(what))?;
            Ok(f.dst.clone())
        }
        Placement::Replace => {
            // Mover por um caminho que leva ao próprio arquivo apagaria o original. Links são
            // comparados pelo alvo em `settle`, então aqui só importam arquivos.
            if !f.link && platform::file_id(&f.src).ok() == platform::file_id(&f.dst).ok() {
                return Err(Failure::new(what, Cause::SameFile));
            }
            platform::rename_replace(from, &f.dst).map_err(Failure::io(what))?;
            Ok(f.dst.clone())
        }
        Placement::Numbered => {
            for n in 2..10_000 {
                let to = paths::numbered(&f.dst, n);
                match platform::rename_new(from, &to) {
                    Ok(()) => return Ok(to),
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(Failure::io(what)(e)),
                }
            }
            Err(Failure::io(what)(io::Error::other("há cópias numeradas demais")))
        }
    }
}
fn unchanged(m: &fs::Metadata, f: &Entry) -> bool {
    m.len() == f.size && m.modified().is_ok_and(|t| t == f.attrs.modified)
}
/// A origem mudou desde que foi aberta? Se sim, a cópia não é confiável.
fn still_same(src: &File, f: &Entry) -> Outcome {
    match src.metadata() {
        Ok(m) if unchanged(&m, f) => Ok(()),
        Ok(_) => Err(Failure::new("Origem em uso", Cause::Changed)),
        Err(e) => Err(Failure::read("Não foi possível ler")(e)),
    }
}
fn is_real_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}
/// Cria a pasta de destino e os pais que faltarem. Ela pode ser um link para uma pasta.
fn make_dirs(path: &Path) -> io::Result<()> {
    if path.is_dir() { Ok(()) } else { fs::create_dir_all(path) }
}
