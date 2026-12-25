//! Leitura das origens. Monta a lista do que fazer sem tocar no destino.

use crate::disks::Learning;
use crate::error::describe;
use crate::packages::{self, Category};
use crate::paths::{self, name_key};
use crate::platform::{self, Attrs, DiskInfo};
use crate::{Disk, Options, Policy};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};

/// Tipo de uma linha do relatório.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Error,
    Warning,
    /// Ficou de fora pelo filtro.
    Excluded,
    Duplicate,
    /// Só informa, como o lugar em que o checksum foi gravado.
    Info,
}
/// Linha do relatório: um arquivo e o que aconteceu com ele.
#[derive(Clone, Debug)]
pub struct Issue {
    pub path: PathBuf,
    pub msg: String,
    pub kind: Kind,
}

/// Um arquivo a copiar ou mover.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    /// Posição na lista de arquivos da operação (ver `FileList`).
    pub id: usize,
    pub src: PathBuf,
    pub dst: PathBuf,
    pub size: u64,
    pub attrs: Attrs,
    pub link: bool,
    /// Já havia algo com este nome no destino.
    pub exists: bool,
    pub root: usize,
}
/// Uma pasta a criar. As datas são acertadas no fim.
#[derive(Clone, Debug)]
pub(crate) struct Dir {
    pub src: PathBuf,
    pub dst: PathBuf,
    /// `None` em raízes de disco, cujos atributos não fazem sentido em uma pasta.
    pub attrs: Option<Attrs>,
    pub create: bool,
    /// Já foi criada por esta operação.
    pub made: bool,
    pub root: usize,
}
/// Um item escolhido pelo usuário.
#[derive(Clone, Debug)]
pub(crate) struct Root {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub same_volume: bool,
    /// Pode ir inteiro com um só rename: mesmo volume, destino livre e nada deixado de fora.
    pub whole: bool,
    /// Algo deste item não foi lido ou foi tirado da lista. Os pacotes dele ficam na origem.
    pub failed: bool,
}
#[derive(Clone, Debug)]
pub(crate) struct PackageDir {
    pub path: PathBuf,
    pub root: usize,
}

/// O que a leitura já encontrou, para mostrar enquanto ela não termina.
#[derive(Debug, Default)]
pub struct Found {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
}
impl Found {
    pub(crate) fn add(&self, files: u64, bytes: u64) {
        self.files.fetch_add(files, Relaxed);
        self.bytes.fetch_add(bytes, Relaxed);
    }
}

/// O que uma operação vai fazer. Nada foi alterado ainda.
#[derive(Debug)]
pub struct Plan {
    pub(crate) options: Options,
    pub(crate) files: Vec<Entry>,
    pub(crate) dirs: Vec<Dir>,
    pub(crate) roots: Vec<Root>,
    pub(crate) packages: Vec<PackageDir>,
    pub(crate) src_disk: DiskInfo,
    pub(crate) dst_disk: DiskInfo,
    pub(crate) cancelled: bool,
    /// Discos que o BeCopy não conhecia e testou durante esta leitura.
    pub tested: Vec<DiskInfo>,
    pub issues: Vec<Issue>,
    /// Itens que não puderam ser lidos.
    pub failed: u64,
    /// Arquivos e pastas deixados de fora.
    pub excluded: u64,
}

impl Plan {
    /// Lê todas as origens. Erros de leitura entram em `issues`; só um caminho de destino
    /// inválido impede o plano.
    pub fn scan(options: Options, cancel: &AtomicBool) -> io::Result<Plan> {
        Plan::scan_counting(options, cancel, &Found::default())
    }
    /// Como [`Plan::scan`], somando em `found` o que vai encontrando.
    pub fn scan_counting(mut options: Options, cancel: &AtomicBool, found: &Found) -> io::Result<Plan> {
        options.move_files &= !options.folders_only; // mover só as pastas esvaziaria a origem sem copiar
        options.verify |= options.move_files; // nunca apagar a origem sem conferir o destino
        options.dest = paths::full(&options.dest)?;
        let base = paths::nearest(&options.dest).to_path_buf();
        let base = base.as_path();
        let dst_disk = platform::disk_info(base);
        let volume = platform::file_id(base).ok().map(|i| i.volume);
        let first = options.sources.first().and_then(|s| paths::full(s).ok());
        let mut plan = Plan {
            src_disk: first.as_ref().map_or_else(|| dst_disk.clone(), |s| platform::disk_info(s)),
            dst_disk,
            files: Vec::new(),
            dirs: Vec::new(),
            roots: Vec::new(),
            packages: Vec::new(),
            cancelled: false,
            tested: Vec::new(),
            issues: Vec::new(),
            failed: 0,
            excluded: 0,
            options,
        };
        let source = first.as_deref().unwrap_or(base);
        let learning = Learning::start(&plan.options, &[(&plan.src_disk, source), (&plan.dst_disk, base)]);
        let dest_real = paths::planned(&plan.options.dest);
        let mut used = HashSet::new();
        for source in plan.options.sources.clone() {
            plan.add_root(&source, &dest_real, volume, &mut used, cancel, found);
        }
        let wait = plan.worth_waiting();
        plan.tested = learning.finish(wait, cancel, [&mut plan.src_disk, &mut plan.dst_disk]);
        plan.cancelled = cancel.load(Relaxed);
        Ok(plan)
    }

    /// Um plano para cada destino de `options`. Só o primeiro pode mover: os outros são cópias
    /// conferidas, que [`Group`](crate::Group) faz antes de mexer na origem.
    pub fn scan_all(options: Options, cancel: &AtomicBool, found: &Found) -> io::Result<Vec<Plan>> {
        let mut plans = Vec::new();
        let mut seen = Vec::new();
        for (i, d) in std::iter::once(&options.dest).chain(&options.also).enumerate() {
            let real = name_key(paths::planned(&paths::full(d)?).as_os_str());
            if seen.contains(&real) {
                continue; // o mesmo destino escrito duas vezes
            }
            seen.push(real);
            let mut o = Options { dest: d.clone(), also: Vec::new(), ..options.clone() };
            if i > 0 {
                o.verify |= o.move_files;
                o.move_files = false;
                o.purge = false;
            }
            // A mesma origem é lida de novo para cada destino, mas conta uma vez só na tela.
            let ignored = Found::default();
            plans.push(Plan::scan_counting(o, cancel, if i == 0 { found } else { &ignored })?);
        }
        Ok(plans)
    }

    pub fn options(&self) -> &Options {
        &self.options
    }
    /// O que fazer com os arquivos que já existem no destino.
    pub fn set_policy(&mut self, policy: Policy) {
        self.options.policy = policy;
    }
    /// Ao mover, excluir da origem os pacotes deixados de fora?
    pub fn set_purge(&mut self, purge: bool) {
        self.options.purge = purge;
    }
    /// Pastas de pacotes deixadas de fora.
    pub fn packages(&self) -> impl Iterator<Item = &Path> {
        self.packages.iter().map(|p| p.path.as_path())
    }
    pub fn file_count(&self) -> usize {
        self.files.len()
    }
    pub fn byte_count(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
    /// Tipo do disco de origem e do de destino.
    pub fn disks(&self) -> (Disk, Disk) {
        (self.src_disk.kind, self.dst_disk.kind)
    }
    /// Quantos arquivos já existem no destino. O que fazer com eles está em `Options::policy`.
    pub fn conflict_count(&self) -> usize {
        self.files.iter().filter(|f| f.exists).count()
    }
    /// Bytes que faltam no destino, se faltarem. Não conta arquivos que já existem, porque ainda
    /// não se sabe quais serão substituídos, nem o que será apenas renomeado.
    pub fn missing_space(&self) -> Option<u64> {
        Plan::missing_space_for(std::slice::from_ref(self)).map(|m| m.1)
    }
    /// Como [`Plan::missing_space`], somando os planos que gravam no mesmo volume. Devolve também o
    /// destino em que falta.
    pub fn missing_space_for(plans: &[Plan]) -> Option<(&Path, u64)> {
        let mut needs: Vec<(Option<u64>, &Path, u64)> = Vec::new();
        for p in plans {
            let new = p.files.iter().filter(|f| !f.exists && !p.renames(f.root));
            let need: u64 = new.map(|f| f.size).sum();
            let volume = platform::file_id(paths::nearest(&p.options.dest)).ok().map(|i| i.volume);
            match needs.iter_mut().find(|n| volume.is_some() && n.0 == volume) {
                Some(n) => n.2 += need,
                None => needs.push((volume, &p.options.dest, need)),
            }
        }
        needs.into_iter().find_map(|(_, dest, need)| {
            let free = platform::free_space(paths::nearest(dest))?;
            need.checked_sub(free).filter(|n| *n > 0).map(|n| (dest, n))
        })
    }
    /// Mover dentro do mesmo disco só troca nomes, e termina na hora.
    pub(crate) fn only_renames(&self) -> bool {
        (0..self.roots.len()).all(|r| self.renames(r))
    }
    pub(crate) fn renames(&self, root: usize) -> bool {
        self.options.move_files && self.roots[root].same_volume
    }
    /// A cópia é grande o bastante para compensar esperar o fim do teste dos discos?
    fn worth_waiting(&self) -> bool {
        const FILES: usize = 2000;
        const BYTES: u64 = 1 << 30;
        let copied = || self.files.iter().filter(|f| !self.renames(f.root));
        copied().count() >= FILES || copied().map(|f| f.size).sum::<u64>() >= BYTES
    }

    pub(crate) fn remove_paths(&mut self, out: &HashSet<PathBuf>) {
        if !out.is_empty() {
            let unwanted: Vec<bool> = self.files.iter().map(|f| out.contains(&f.src)).collect();
            self.remove(|i| unwanted[i]);
        }
    }
    /// Tira do plano os arquivos que a pessoa não quer, pela posição. As pastas que ficariam vazias
    /// por causa disso também saem; as que já estavam vazias na origem continuam.
    pub(crate) fn remove(&mut self, unwanted: impl Fn(usize) -> bool) {
        let (out, kept): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.files).into_iter().enumerate().partition(|(i, _)| unwanted(*i));
        let mut parents = [HashSet::new(), HashSet::new()];
        for (set, files) in parents.iter_mut().zip([&out, &kept]) {
            for (_, f) in files {
                let inside = f.src.ancestors().skip(1).take_while(|d| d.starts_with(&self.roots[f.root].src));
                // Se uma pasta já está no conjunto, as de cima também estão.
                let _ = inside.map(|d| set.insert((f.root, d))).take_while(|new| *new).count();
            }
        }
        let [mut emptied, used] = parents;
        emptied.retain(|d| !used.contains(d));
        // Sai também o que há dentro delas: sem a pasta de cima, uma subpasta vazia não pode ser criada.
        self.dirs.retain(|d| !d.src.ancestors().any(|a| emptied.contains(&(d.root, a))));
        for (_, f) in &out {
            self.roots[f.root].whole = false;
            self.roots[f.root].failed = true;
        }
        self.files = kept.into_iter().map(|(_, f)| f).collect();
    }

    fn error(&mut self, path: &Path, msg: impl Into<String>) {
        self.failed += 1;
        self.issues.push(Issue { path: path.into(), msg: msg.into(), kind: Kind::Error });
    }
    fn warn(&mut self, path: &Path, msg: &str) {
        self.issues.push(Issue { path: path.into(), msg: msg.into(), kind: Kind::Warning });
    }

    /// Acrescenta um item escolhido pelo usuário, com tudo o que houver dentro.
    fn add_root(
        &mut self,
        source: &Path,
        dest_real: &Path,
        dest_volume: Option<u64>,
        used: &mut HashSet<OsString>,
        cancel: &AtomicBool,
        found: &Found,
    ) {
        let (src, meta) = match paths::full(source).and_then(|p| p.symlink_metadata().map(|m| (p, m))) {
            Ok(x) => x,
            Err(e) => return self.error(source, describe(&e)),
        };
        if meta.is_symlink() && !platform::COPIES_LINKS {
            return self.warn(&src, LINK_SKIPPED);
        }
        let drive = src.file_name().is_none();
        let mut dst = self.options.dest.join(root_name(&src));
        let real = if meta.is_symlink() { src.clone() } else { src.canonicalize().unwrap_or(src.clone()) };
        // Copiar /a para /a/b criaria uma árvore sem fim.
        if meta.is_dir() && dest_real.starts_with(&real) {
            return self.error(&src, "Não dá para copiar uma pasta para dentro dela mesma");
        }
        // Mesma pasta: vira uma cópia numerada.
        let here = src.parent().and_then(|p| p.canonicalize().ok());
        if !drive && here.as_deref() == Some(dest_real) {
            if self.options.move_files {
                return self.warn(&src, "Já está no destino");
            }
            dst = paths::copy_name(&dst);
        }
        // Duas origens com o mesmo nome: a segunda recebe um número.
        let plain = dst.clone();
        let mut n = 2;
        while used.contains(&name_key(dst.as_os_str())) || (n > 2 && paths::exists(&dst)) {
            dst = paths::numbered(&plain, n);
            n += 1;
        }
        used.insert(name_key(dst.as_os_str()));

        let there = dst.symlink_metadata().ok();
        let same_volume =
            dest_volume.is_some() && platform::file_id(&src).ok().map(|i| i.volume) == dest_volume;
        let root = self.roots.len();
        self.roots.push(Root {
            src: src.clone(),
            dst: dst.clone(),
            same_volume,
            whole: self.options.move_files && same_volume && there.is_none() && !drive,
            failed: false,
        });
        if !meta.is_dir() {
            if self.options.folders_only {
                return;
            }
            if !meta.is_file() && !meta.is_symlink() {
                return self.warn(&src, SPECIAL_SKIPPED);
            }
            let file = entry(src, dst, &meta, there.is_some(), root);
            found.add(1, file.size);
            self.files.push(file);
            return;
        }
        if there.as_ref().is_some_and(|m| !m.is_dir()) {
            self.roots[root].failed = true;
            return self.error(&src, NAME_TAKEN);
        }
        let attrs = (!drive).then(|| Attrs::of(&meta));
        self.dirs.push(Dir {
            src: src.clone(),
            dst: dst.clone(),
            attrs,
            create: there.is_none(),
            made: false,
            root,
        });
        // Se a própria pasta escolhida é um pacote, foi de propósito: copia inteira.
        let chosen = packages::classify(&src).is_some();
        let task = Task { src, dst, existed: there.is_some(), filter: !chosen, root };
        self.walk(task, cancel, found);
    }

    /// Percorre uma árvore com algumas threads. Em HD, com uma só.
    fn walk(&mut self, first: Task, cancel: &AtomicBool, count: &Found) {
        struct Shared {
            queue: Vec<Task>,
            walking: usize,
        }
        let threads = if self.src_disk.behavior() == Disk::Hdd { 1 } else { 4 };
        let shared = Mutex::new(Shared { queue: vec![first], walking: 0 });
        let wake = Condvar::new();
        let options = &self.options;
        let work = || {
            let mut all = Part::default();
            let mut s = shared.lock().unwrap();
            loop {
                if let Some(task) = s.queue.pop() {
                    s.walking += 1;
                    drop(s);
                    let from = all.files.len();
                    let sub = read_dir(&task, options, cancel, &mut all);
                    let new = &all.files[from..];
                    count.add(new.len() as u64, new.iter().map(|f| f.size).sum());
                    s = shared.lock().unwrap();
                    s.walking -= 1;
                    s.queue.extend(sub);
                    wake.notify_all();
                } else if s.walking == 0 {
                    return all;
                } else {
                    s = wake.wait(s).unwrap();
                }
            }
        };
        let found: Vec<Part> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
            handles.into_iter().map(|h| h.join().expect("a leitura das pastas falhou")).collect()
        });
        for f in found {
            self.files.extend(f.files);
            self.dirs.extend(f.dirs);
            self.packages.extend(f.packages);
            self.issues.extend(f.issues);
            self.failed += f.failed;
            self.excluded += f.excluded;
            for r in f.incomplete {
                self.roots[r].whole = false;
            }
            for r in f.broken {
                self.roots[r].whole = false;
                self.roots[r].failed = true;
            }
        }
    }
}

const LINK_SKIPPED: &str = "Link simbólico ou junção não copiado";
const SPECIAL_SKIPPED: &str = "Não é um arquivo comum (dispositivo, soquete ou FIFO), não copiado";
const NAME_TAKEN: &str = "No destino já existe algo com o nome desta pasta que não é uma pasta";

/// Nome que um item recebe no destino. A raiz de um disco não tem nome próprio.
fn root_name(src: &Path) -> OsString {
    if let Some(n) = src.file_name() {
        return n.to_os_string();
    }
    let letter = src.to_string_lossy().chars().find(char::is_ascii_alphabetic);
    letter.map_or("raiz".into(), |c| format!("Disco {c}").into())
}
fn entry(src: PathBuf, dst: PathBuf, m: &Metadata, exists: bool, root: usize) -> Entry {
    let link = m.is_symlink();
    Entry { id: 0, src, dst, size: if link { 0 } else { m.len() }, attrs: Attrs::of(m), link, exists, root }
}

/// Pasta a ler.
struct Task {
    src: PathBuf,
    dst: PathBuf,
    /// A pasta já existia no destino, então pode haver conflitos.
    existed: bool,
    filter: bool,
    root: usize,
}
/// O que uma thread de leitura encontrou.
#[derive(Default)]
struct Part {
    files: Vec<Entry>,
    dirs: Vec<Dir>,
    packages: Vec<PackageDir>,
    issues: Vec<Issue>,
    failed: u64,
    excluded: u64,
    /// Raízes das quais algo ficou de fora.
    incomplete: HashSet<usize>,
    /// Raízes em que algo não pôde ser lido.
    broken: HashSet<usize>,
}
impl Part {
    fn error(&mut self, path: &Path, msg: String, root: usize) {
        self.failed += 1;
        self.broken.insert(root);
        self.issues.push(Issue { path: path.into(), msg, kind: Kind::Error });
    }
    fn exclude(&mut self, path: &Path, why: &str, root: usize) {
        self.excluded += 1;
        self.incomplete.insert(root);
        self.issues.push(Issue { path: path.into(), msg: why.into(), kind: Kind::Excluded });
    }
}

/// Lê uma pasta e devolve as subpastas a ler.
fn read_dir(t: &Task, o: &Options, cancel: &AtomicBool, out: &mut Part) -> Vec<Task> {
    let mut sub = Vec::new();
    if cancel.load(Relaxed) {
        return sub;
    }
    let entries = match fs::read_dir(&t.src) {
        Ok(e) => e,
        Err(e) => {
            out.error(&t.src, format!("Não foi possível ler a pasta: {}", describe(&e)), t.root);
            return sub;
        }
    };
    // Nomes que já existem no destino, e se são pastas de verdade.
    let mut have: HashMap<OsString, bool> = HashMap::new();
    if t.existed {
        for e in fs::read_dir(&t.dst).into_iter().flatten().flatten() {
            have.insert(name_key(&e.file_name()), e.file_type().is_ok_and(|k| k.is_dir()));
        }
    }
    for e in entries {
        if cancel.load(Relaxed) {
            return sub;
        }
        let (e, meta) = match e.and_then(|e| e.metadata().map(|m| (e, m))) {
            Ok(x) => x,
            Err(e) => {
                out.error(&t.src, format!("Não foi possível ler um item: {}", describe(&e)), t.root);
                continue;
            }
        };
        if o.folders_only && !meta.is_dir() {
            continue;
        }
        let name = e.file_name();
        let (src, dst) = (t.src.join(&name), t.dst.join(&name));
        if t.filter {
            if o.exclude.iter().any(|p| paths::matches(&name, p)) {
                out.exclude(&src, "Está na sua lista", t.root);
                continue;
            }
            if meta.is_dir() && (o.skip_packages || o.skip_builds) {
                let why = match packages::classify(&src) {
                    Some(Category::Deps) if o.skip_packages => Some("Pacotes de dependências"),
                    Some(Category::Build) if o.skip_builds => Some("Saída de compilação"),
                    _ => None,
                };
                if let Some(why) = why {
                    out.exclude(&src, why, t.root);
                    out.packages.push(PackageDir { path: src, root: t.root });
                    continue;
                }
            }
            if meta.is_file() && o.skip_installers && packages::is_installer(&name) {
                out.exclude(&src, "Instalador", t.root);
                continue;
            }
        }
        let there = have.get(&name_key(&name)).copied();
        if meta.is_dir() {
            if there == Some(false) {
                out.error(&src, NAME_TAKEN.into(), t.root);
                continue;
            }
            let create = there.is_none();
            let attrs = Some(Attrs::of(&meta));
            out.dirs.push(Dir {
                src: src.clone(),
                dst: dst.clone(),
                attrs,
                create,
                made: false,
                root: t.root,
            });
            sub.push(Task { src, dst, existed: !create, filter: t.filter, root: t.root });
        } else if meta.is_file() || (meta.is_symlink() && platform::COPIES_LINKS) {
            out.files.push(entry(src, dst, &meta, there.is_some(), t.root));
        } else {
            // Não marca a raiz como incompleta: um rename da pasta inteira leva estes itens junto.
            let msg = if meta.is_symlink() { LINK_SKIPPED } else { SPECIAL_SKIPPED };
            out.issues.push(Issue { path: src, msg: msg.into(), kind: Kind::Warning });
        }
    }
    sub
}
