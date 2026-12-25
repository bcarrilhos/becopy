//! Testes do motor de ponta a ponta, em arquivos de verdade. Rodam em todos os sistemas.

use becopy::disks::Catalog;
use becopy::operation::{Operation, Request, Stage};
use becopy::{Dedup, FileState, Job, Options, Plan, Policy, Snapshot, packages};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, SystemTime};

const MB: usize = 1 << 20;

/// Pasta temporária que some no fim do teste.
struct Temp(PathBuf);
impl Temp {
    fn new() -> Temp {
        static N: AtomicU32 = AtomicU32::new(0);
        let name = format!("becopy-test-{}-{}", std::process::id(), N.fetch_add(1, Relaxed));
        let p = std::env::temp_dir().canonicalize().unwrap().join(name);
        fs::create_dir_all(&p).unwrap();
        Temp(p)
    }
    fn path(&self, p: &str) -> PathBuf {
        self.0.join(p)
    }
    fn write(&self, p: &str, data: impl AsRef<[u8]>) -> PathBuf {
        let p = self.path(p);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, data).unwrap();
        p
    }
    fn options(&self, sources: &[&str], dest: &str) -> Options {
        let sources = sources.iter().map(|s| self.path(s)).collect();
        Options { sources, dest: self.path(dest), ..Default::default() }
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Dados que não se repetem, iguais para a mesma semente.
fn noise(size: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut v = Vec::with_capacity(size + 8);
    while v.len() < size {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.truncate(size);
    v
}
/// Tudo o que há em uma pasta: caminho relativo e conteúdo (`None` = pasta).
fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut all = BTreeMap::new();
    let mut queue = vec![root.to_path_buf()];
    while let Some(d) = queue.pop() {
        for e in fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let data = if p.is_dir() {
                queue.push(p.clone());
                None
            } else {
                Some(fs::read(&p).unwrap())
            };
            all.insert(p.strip_prefix(root).unwrap().to_path_buf(), data);
        }
    }
    all
}
fn assert_same(a: &Path, b: &Path) {
    let (a, b) = (tree(a), tree(b));
    assert!(a.keys().eq(b.keys()), "nomes diferentes:\n{:?}\n{:?}", a.keys(), b.keys());
    for (k, v) in &a {
        assert!(*v == b[k], "conteúdo diferente: {k:?}");
    }
}
fn run_with_issues(o: Options) -> (Snapshot, Vec<becopy::Issue>) {
    let job = Job::start(Plan::scan(o, &AtomicBool::new(false)).unwrap());
    job.wait();
    (job.snapshot(), job.issues())
}
fn run(o: Options) -> Snapshot {
    run_with_issues(o).0
}
fn run_ok(o: Options) -> Snapshot {
    let (s, issues) = run_with_issues(o);
    assert_eq!(s.files_failed, 0, "{issues:?}");
    assert_eq!(s.bytes_done, s.bytes_total);
    assert_eq!(s.work_done, s.work_total);
    s
}

/// Pequenos, vazios, nomes fora do ASCII, pasta vazia, caminho longo e grandes em volta do limite
/// de um bloco (4 MB) e de vários.
fn sample(t: &Temp) {
    for i in 0..600 {
        let size = [0, 1, 900, 4096, 30_000][i % 5];
        t.write(&format!("src/p{}/q{}/f{i}.dat", i % 20, i % 7), noise(size, i as u64));
    }
    for (i, size) in [4 * MB, 4 * MB + 1, 37 * MB + 12_345, 16 * MB].into_iter().enumerate() {
        t.write(&format!("src/grande{i}.bin"), noise(size, 1000 + i as u64));
    }
    t.write("src/ação çãõ 日本.txt", "oi");
    fs::create_dir(t.path("src/vazia")).unwrap();
    let deep = vec!["x".repeat(55); 5].join("/");
    t.write(&format!("src/{deep}/fundo.txt"), "fundo");
}
fn no_temp_files(root: &Path) {
    let left: Vec<_> = tree(root).into_keys().filter(|p| p.to_string_lossy().contains("~becopy")).collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn verified_copy_is_identical() {
    let t = Temp::new();
    sample(&t);
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_100_000_000);
    for f in ["src/grande2.bin", "src/p1/q1/f1.dat"] {
        fs::File::options().write(true).open(t.path(f)).unwrap().set_modified(old).unwrap();
    }
    run_ok(Options { verify: true, ..t.options(&["src"], "out") });
    assert_same(&t.path("src"), &t.path("out/src"));
    for f in ["out/src/grande2.bin", "out/src/p1/q1/f1.dat"] {
        assert_eq!(fs::metadata(t.path(f)).unwrap().modified().unwrap(), old, "{f}");
    }
    no_temp_files(&t.path("out"));

    // Segunda passada: nada mudou, então nada é copiado.
    let s = run_ok(t.options(&["src"], "out"));
    assert_eq!((s.files_done, s.files_skipped), (0, s.files_total));

    // Só o que ficou diferente é copiado.
    t.write("src/p0/q0/f0.dat", "mudou");
    t.write("out/src/grande0.bin", "velho");
    assert_eq!(run_ok(t.options(&["src"], "out")).files_done, 2);
    assert_same(&t.path("src"), &t.path("out/src"));
}

#[test]
fn many_threads_do_not_corrupt() {
    let t = Temp::new();
    sample(&t);
    run_ok(Options { threads: Some(64), verify: true, ..t.options(&["src"], "out") });
    run_ok(Options { threads: Some(1), ..t.options(&["src"], "um") });
    assert_same(&t.path("src"), &t.path("out/src"));
    assert_same(&t.path("src"), &t.path("um/src"));
}

#[test]
fn each_policy_for_existing_files() {
    let t = Temp::new();
    let old = SystemTime::now() - Duration::from_secs(1000);
    let reset = |src_is_newer: bool| {
        let a = t.write("a.txt", "novo");
        let b = t.write("out/a.txt", "antigo");
        let _ = fs::remove_file(t.path("out/a (2).txt"));
        let f = fs::File::options().write(true).open(if src_is_newer { b } else { a }).unwrap();
        f.set_modified(old).unwrap();
    };
    let get = |policy, src_is_newer| {
        reset(src_is_newer);
        run_ok(Options { policy, ..t.options(&["a.txt"], "out") });
        assert_eq!(fs::read(t.path("a.txt")).unwrap(), b"novo");
        String::from_utf8(fs::read(t.path("out/a.txt")).unwrap()).unwrap()
    };
    assert_eq!(get(Policy::Skip, true), "antigo");
    assert_eq!(get(Policy::Overwrite, false), "novo");
    assert_eq!(get(Policy::Different, true), "novo");
    assert_eq!(get(Policy::Newer, true), "novo");
    assert_eq!(get(Policy::Newer, false), "antigo");
    assert_eq!(get(Policy::KeepBoth, true), "antigo");
    assert_eq!(fs::read(t.path("out/a (2).txt")).unwrap(), b"novo");
    no_temp_files(&t.path("out"));
}

#[test]
fn refuses_to_copy_into_itself() {
    let t = Temp::new();
    t.write("a/b/x", "x");
    let s = run(t.options(&["a"], "a/b"));
    assert_eq!(s.files_failed, 1);
    assert!(!t.path("a/b/a").exists());
}

#[test]
fn same_folder_makes_a_copy_and_moving_does_nothing() {
    let t = Temp::new();
    t.write("a/x.txt", "x");
    run_ok(t.options(&["a/x.txt"], "a"));
    run_ok(t.options(&["a/x.txt"], "a"));
    assert_eq!(fs::read(t.path("a/x - Copia.txt")).unwrap(), b"x");
    assert_eq!(fs::read(t.path("a/x - Copia (2).txt")).unwrap(), b"x");
    run(Options { move_files: true, policy: Policy::Overwrite, ..t.options(&["a/x.txt"], "a") });
    assert_eq!(fs::read(t.path("a/x.txt")).unwrap(), b"x");
}

#[test]
fn sources_with_the_same_name_do_not_mix() {
    let t = Temp::new();
    t.write("a/fotos/x", "1");
    t.write("b/fotos/x", "2");
    run_ok(t.options(&["a/fotos", "b/fotos"], "out"));
    assert_eq!(fs::read(t.path("out/fotos/x")).unwrap(), b"1");
    assert_eq!(fs::read(t.path("out/fotos (2)/x")).unwrap(), b"2");
}

#[test]
fn missing_source_is_a_failure() {
    let t = Temp::new();
    t.write("a", "a");
    let s = run(t.options(&["nada", "a"], "out"));
    assert_eq!((s.files_failed, s.files_done), (1, 1));
}

/// Três grandes iguais, um grande que só difere no meio, 30 médios iguais e pequenos iguais.
fn duplicates(t: &Temp) {
    let big = noise(20 * MB + 3, 7);
    for p in ["dup/x1.bin", "dup/a/x2.bin", "dup/a/b/x3.bin"] {
        t.write(p, &big);
    }
    let mut other = big.clone();
    other[10 * MB] ^= 1;
    t.write("dup/quase1.bin", &other);
    t.write("dup/quase2.bin", &other);
    for i in 0..30 {
        t.write(&format!("dup/m/m{i}.bin"), noise(300_000, 8));
    }
    t.write("dup/i1.py", "igual");
    t.write("dup/i2.py", "igual");
}

#[test]
fn duplicates_are_linked() {
    let t = Temp::new();
    duplicates(&t);
    let o = Options { dedup: Dedup::Link, verify: true, ..t.options(&["dup"], "out") };
    let s = run_ok(o.clone());
    assert_same(&t.path("dup"), &t.path("out/dup"));
    assert_eq!(s.dup_files, 2 + 1 + 29);
    // Escrever em um vinculado muda os outros; o quase igual tem que ficar de fora.
    fs::write(t.path("out/dup/x1.bin"), "x").unwrap();
    assert_eq!(fs::read(t.path("out/dup/a/b/x3.bin")).unwrap(), b"x");
    assert!(fs::read(t.path("out/dup/quase1.bin")).unwrap().len() > MB);
    assert_eq!(fs::read(t.path("dup/x1.bin")).unwrap().len(), 20 * MB + 3);
    // Repetir por cima de arquivos já vinculados não pode deixar temporários.
    run_ok(Options { policy: Policy::Overwrite, ..o });
    assert_same(&t.path("dup"), &t.path("out/dup"));
}

#[test]
fn duplicates_are_skipped() {
    let t = Temp::new();
    duplicates(&t);
    let s = run_ok(Options { dedup: Dedup::Skip, ..t.options(&["dup"], "out") });
    let names: Vec<_> = tree(&t.path("out/dup")).into_keys().collect();
    let count = |ext: &str| names.iter().filter(|p| p.extension().is_some_and(|e| e == ext)).count();
    assert_eq!((count("bin"), count("py"), s.dup_files), (3, 2, 32));
}

const PROJECT: &[&str] = &[
    "web/node_modules/x/i.js",
    "web/package.json",
    "web/src/a.js",
    "web/dist/o.js",
    "rs/Cargo.toml",
    "rs/target/o",
    "foto/target/ferias.jpg",
    "foto/vendor/nota.txt",
    "php/composer.json",
    "php/vendor/l.php",
    "py/venv/pyvenv.cfg",
    "py/venv/lib.py",
    "py/env/config.txt",
    "app/setup.exe",
    "app/x.msi",
    "app/leia.txt",
    "app/disco.iso",
];
const DEPS: &[&str] = &["web/node_modules", "php/vendor", "py/venv"];
const BUILDS: &[&str] = &["web/dist", "rs/target"];
fn project(t: &Temp) {
    for p in PROJECT {
        t.write(&format!("proj/{p}"), p);
    }
}

#[test]
fn filter_drops_packages_and_keeps_common_folders() {
    let t = Temp::new();
    project(&t);
    run_ok(Options {
        skip_packages: true,
        skip_builds: true,
        skip_installers: true,
        exclude: vec!["*.ISO".into()],
        ..t.options(&["proj"], "out")
    });
    let out = t.path("out/proj");
    for p in DEPS.iter().chain(BUILDS).chain(&["app/setup.exe", "app/x.msi", "app/disco.iso"]) {
        assert!(!out.join(p).exists(), "{p}");
    }
    for p in ["foto/target/ferias.jpg", "foto/vendor/nota.txt", "py/env/config.txt", "app/leia.txt"] {
        assert!(out.join(p).exists(), "{p}");
    }
    // Escolhido diretamente, o pacote é copiado inteiro.
    run_ok(Options { skip_packages: true, ..t.options(&["proj/web/node_modules"], "nm") });
    assert!(t.path("nm/node_modules/x/i.js").exists());
}

#[test]
fn move_on_the_same_disk() {
    let t = Temp::new();
    project(&t);
    let before = tree(&t.path("proj"));
    let s = run_ok(Options { move_files: true, ..t.options(&["proj"], "out/nova") });
    assert_eq!(s.files_done as usize, PROJECT.len());
    assert!(!t.path("proj").exists());
    assert!(tree(&t.path("out/nova/proj")) == before);
}

#[test]
fn move_merges_into_existing_folder() {
    let t = Temp::new();
    t.write("a/x", "1");
    t.write("a/y", "2");
    t.write("out/a/x", "antigo");
    t.write("out/a/z", "fica");
    run_ok(Options { move_files: true, policy: Policy::Skip, ..t.options(&["a"], "out") });
    assert_eq!(fs::read(t.path("a/x")).unwrap(), b"1", "o pulado continua na origem");
    assert!(!t.path("a/y").exists());
    let got: Vec<_> = tree(&t.path("out/a")).into_values().flatten().collect();
    assert_eq!(got, [&b"antigo"[..], b"2", b"fica"]);
}

#[test]
fn move_keeps_or_purges_packages() {
    for purge in [false, true] {
        let t = Temp::new();
        project(&t);
        let o = Options {
            move_files: true,
            skip_packages: true,
            skip_builds: true,
            purge,
            ..t.options(&["proj"], "out")
        };
        let s = run_ok(o);
        assert_eq!(t.path("proj/web/node_modules/x/i.js").exists(), !purge);
        assert_eq!(t.path("proj").exists(), !purge);
        assert_eq!((s.packages_purged, s.packages_kept), if purge { (5, 0) } else { (0, 5) });
        assert!(!t.path("proj/web/src").exists() && t.path("out/proj/web/src/a.js").exists());
        assert!(!t.path("out/proj/web/node_modules").exists());
        assert!(t.path("out/proj/foto/vendor/nota.txt").exists());
    }
}

#[test]
fn failed_move_keeps_packages() {
    let t = Temp::new();
    project(&t);
    t.write("out/proj/web/src", "um arquivo no lugar da pasta");
    let s =
        run(Options { move_files: true, skip_packages: true, purge: true, ..t.options(&["proj"], "out") });
    assert_eq!(s.files_failed, 1);
    assert!(t.path("proj/web/src/a.js").exists() && t.path("proj/web/node_modules/x/i.js").exists());
}

#[test]
fn clean_finds_and_removes_only_packages() {
    let t = Temp::new();
    project(&t);
    let no = AtomicBool::new(false);
    let found = packages::find(&t.path("proj"), true, &no);
    assert_eq!(found.len(), DEPS.len() + BUILDS.len());
    let n = AtomicU64::new(0);
    assert!(found.iter().all(|p| packages::remove(&p.path, &no, &n)));
    assert_eq!(n.load(Relaxed), 6);
    let left = tree(&t.path("proj")).values().flatten().count();
    assert_eq!(left, PROJECT.len() - 6);
}

#[test]
fn pause_and_resume() {
    let t = Temp::new();
    sample(&t);
    let job = Job::start(Plan::scan(t.options(&["src"], "out"), &AtomicBool::new(false)).unwrap());
    job.pause(true);
    std::thread::sleep(Duration::from_millis(400));
    let a = job.snapshot();
    std::thread::sleep(Duration::from_millis(300));
    let b = job.snapshot();
    assert_eq!(a.bytes_done, b.bytes_done);
    job.pause(false);
    job.wait();
    assert_same(&t.path("src"), &t.path("out/src"));
}

#[test]
fn cancel_leaves_nothing_behind() {
    let t = Temp::new();
    for i in 0..6 {
        t.write(&format!("src/g{i}.bin"), noise(40 * MB, i));
    }
    let job = Job::start(Plan::scan(t.options(&["src"], "out"), &AtomicBool::new(false)).unwrap());
    while job.snapshot().bytes_done == 0 && !job.finished() {
        std::thread::sleep(Duration::from_micros(200));
    }
    drop(job); // cancela e espera
    no_temp_files(&t.path("out"));
    for (p, data) in tree(&t.path("out/src")) {
        assert!(data == Some(fs::read(t.path("src").join(p)).unwrap()));
    }
}

#[test]
fn several_jobs_at_once() {
    let t = Temp::new();
    sample(&t);
    std::thread::scope(|s| {
        for i in 0..3 {
            let t = &t;
            s.spawn(move || run_ok(t.options(&["src"], &format!("out{i}"))));
        }
    });
    for i in 0..3 {
        assert_same(&t.path("src"), &t.path(&format!("out{i}/src")));
    }
}

#[test]
fn read_only_files() {
    let t = Temp::new();
    let lock = |p: &Path| {
        let mut m = fs::metadata(p).unwrap().permissions();
        m.set_readonly(true);
        fs::set_permissions(p, m).unwrap();
    };
    lock(&t.write("a/x", "novo!"));
    lock(&t.write("out/a/x", "antigo"));
    run_ok(Options { move_files: true, ..t.options(&["a"], "out") });
    assert_eq!(fs::read(t.path("out/a/x")).unwrap(), b"novo!");
    assert!(fs::metadata(t.path("out/a/x")).unwrap().permissions().readonly());
    assert!(!t.path("a").exists());
}

#[cfg(unix)]
mod unix {
    use super::*;
    use becopy::Kind;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    #[test]
    fn links_are_recreated_and_permissions_kept() {
        let t = Temp::new();
        let x = t.write("a/x.sh", "x");
        fs::set_permissions(&x, fs::Permissions::from_mode(0o751)).unwrap();
        fs::create_dir(t.path("a/fechada")).unwrap();
        fs::set_permissions(t.path("a/fechada"), fs::Permissions::from_mode(0o500)).unwrap();
        symlink("x.sh", t.path("a/bom")).unwrap();
        symlink("não existe", t.path("a/quebrado")).unwrap();
        run_ok(t.options(&["a"], "out"));
        assert_eq!(fs::read_link(t.path("out/a/bom")).unwrap(), Path::new("x.sh"));
        assert_eq!(fs::read_link(t.path("out/a/quebrado")).unwrap(), Path::new("não existe"));
        assert_eq!(fs::metadata(t.path("out/a/x.sh")).unwrap().mode() & 0o777, 0o751);
        assert_eq!(fs::metadata(t.path("out/a/fechada")).unwrap().mode() & 0o777, 0o500);
        let s = run_ok(t.options(&["a"], "out"));
        assert_eq!((s.files_done, s.files_skipped), (0, 3));
    }

    #[test]
    fn purge_does_not_follow_links() {
        let t = Temp::new();
        project(&t);
        t.write("fora/alvo", "x");
        symlink(t.path("fora"), t.path("proj/web/node_modules/link")).unwrap();
        run_ok(Options { move_files: true, skip_packages: true, purge: true, ..t.options(&["proj"], "out") });
        assert!(t.path("fora/alvo").exists() && !t.path("proj/web").exists());
    }

    #[test]
    fn does_not_write_through_a_destination_link() {
        let t = Temp::new();
        t.write("a/x", "novo");
        t.write("fora/x", "intocado");
        fs::create_dir_all(t.path("out/a")).unwrap();
        symlink(t.path("fora/x"), t.path("out/a/x")).unwrap();
        run_ok(Options { policy: Policy::Overwrite, ..t.options(&["a"], "out") });
        assert_eq!(fs::read(t.path("fora/x")).unwrap(), b"intocado");
        assert_eq!(fs::read(t.path("out/a/x")).unwrap(), b"novo");
    }

    #[test]
    fn move_through_a_link_keeps_the_original() {
        let t = Temp::new();
        t.write("real/a/x", "x");
        symlink(t.path("real"), t.path("atalho")).unwrap();
        let o = Options { policy: Policy::Overwrite, move_files: true, ..t.options(&["atalho/a"], "real") };
        run(o);
        assert_eq!(fs::read(t.path("real/a/x")).unwrap(), b"x");
    }

    #[test]
    fn fifo_does_not_hang() {
        let t = Temp::new();
        t.write("a/x", "x");
        let ok = std::process::Command::new("mkfifo").arg(t.path("a/fifo")).status();
        if !ok.is_ok_and(|s| s.success()) {
            return;
        }
        let (s, issues) = run_with_issues(t.options(&["a"], "out"));
        assert_eq!((s.files_done, s.files_failed), (1, 0));
        assert!(issues.iter().any(|i| i.kind == Kind::Warning));
    }

    /// /dev/shm costuma ser outro volume. Sem ele, o teste não tem o que verificar.
    #[cfg(target_os = "linux")]
    #[test]
    fn move_between_volumes() {
        let t = Temp::new();
        let shm = PathBuf::from(format!("/dev/shm/becopy-test-{}", std::process::id()));
        if fs::create_dir(&shm).is_err() {
            return;
        }
        let shm = Temp(shm);
        assert_ne!(fs::metadata(&shm.0).unwrap().dev(), fs::metadata(&t.0).unwrap().dev());
        duplicates(&shm);
        sample(&shm);
        symlink("x1.bin", shm.path("dup/link")).unwrap();
        let (dup, src) = (tree(&shm.path("dup")), tree(&shm.path("src")));
        run_ok(
            Options { move_files: true, dedup: Dedup::Link, ..t.options(&[], "out") }
                .with(&shm, &["dup", "src"]),
        );
        assert!(tree(&t.path("out/dup")) == dup && tree(&t.path("out/src")) == src);
        assert!(!shm.path("dup").exists() && !shm.path("src").exists());
    }

    trait With {
        fn with(self, t: &Temp, sources: &[&str]) -> Self;
    }
    impl With for Options {
        fn with(mut self, t: &Temp, sources: &[&str]) -> Options {
            self.sources = sources.iter().map(|s| t.path(s)).collect();
            self
        }
    }
}

/// A marca "baixado da internet" acompanha o arquivo.
#[cfg(windows)]
#[test]
fn ntfs_streams() {
    let t = Temp::new();
    let big = noise(9 * MB, 3);
    for (name, data) in [("a/p.exe", &b"x"[..]), ("a/g.exe", &big)] {
        let p = t.write(name, data);
        let mark = format!("{}:Zone.Identifier", p.display());
        if fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n").is_err() {
            return; // o disco não tem fluxos
        }
    }
    run_ok(Options { verify: true, ..t.options(&["a"], "out") });
    for name in ["out/a/p.exe", "out/a/g.exe"] {
        let mark = format!("{}:Zone.Identifier", t.path(name).display());
        assert_eq!(fs::read(mark).unwrap(), b"[ZoneTransfer]\r\nZoneId=3\r\n");
    }
}

/// Um disco desconhecido é medido durante a leitura das origens e reconhecido na cópia seguinte.
#[test]
fn unknown_disks_are_learned() {
    let t = Temp::new();
    for i in 0..2000 {
        t.write(&format!("src/p{}/f{i}", i % 50), noise(500, i));
    }
    for i in 0..5 {
        t.write(&format!("src/g{i}.bin"), noise(60 * MB, 5000 + i));
    }
    let file = t.path("state/disks.tsv");
    let options =
        |dest| Options { known_disks: Some(file.clone()), test_disks: true, ..t.options(&["src"], dest) };
    let identified = cfg!(windows) || becopy::platform::disk_info(&t.0).identity.is_some();
    let mut plan = Plan::scan(options("a"), &AtomicBool::new(false)).unwrap();
    // A cópia espera o teste só até um limite, e um disco ocupado pode passar dele. Nesse caso, o
    // disco continua desconhecido e a leitura seguinte testa de novo.
    for _ in 0..4 {
        if !identified || !plan.tested.is_empty() {
            break;
        }
        plan = Plan::scan(options("a"), &AtomicBool::new(false)).unwrap();
    }
    println!("medido: {:?}", plan.tested);
    // Sem identificação do disco (tmpfs, por exemplo) não há o que guardar. O Windows sempre informa.
    if identified {
        assert_eq!(plan.tested.len(), 1);
        assert_eq!(Catalog::load(&file).unwrap().disks.len(), 1);
    }
    let job = Job::start(plan);
    job.wait();
    assert_eq!(job.snapshot().files_failed, 0);
    assert_same(&t.path("src"), &t.path("a/src"));

    let again = Plan::scan(options("b"), &AtomicBool::new(false)).unwrap();
    assert!(again.tested.is_empty(), "o disco já era conhecido");
}

#[test]
fn skipped_files_leave_nothing_behind() {
    let t = Temp::new();
    fs::create_dir_all(t.path("src")).unwrap();
    fs::File::create(t.path("src/big.bin")).unwrap().set_len(400 * MB as u64).unwrap();
    for i in 0..40 {
        t.write(&format!("src/{i:02}.txt"), noise(1000, i));
    }
    let options = Options { threads: Some(2), verify: true, ..t.options(&["src"], "out") };
    let job = Job::start(Plan::scan(options, &AtomicBool::new(false)).unwrap());
    let files = job.files();
    let big = (0..files.len()).find(|i| files.name(*i) == Path::new("src/big.bin")).unwrap();
    while files.state(big) == FileState::Waiting {
        std::thread::sleep(Duration::from_millis(1));
    }
    let last = files.len() - 1;
    // Posições repetidas ou que não existem não atrapalham.
    job.skip_files(&[big, last, last, 9999]);
    job.wait();
    let s = job.snapshot();
    assert!(!s.cancelled && s.files_failed == 0, "{s:?}");
    assert_eq!(s.files_done + s.files_skipped, files.len() as u64);
    assert_eq!((s.work_done, s.bytes_done), (s.work_total, s.bytes_total));
    for i in 0..files.len() {
        let copied = t.path("out").join(files.name(i)).exists();
        assert_eq!(copied, files.state(i) == FileState::Done, "{:?} {:?}", files.name(i), files.state(i));
    }
    assert_eq!(files.state(big), FileState::Skipped);
    let names = tree(&t.path("out"));
    assert_eq!(names.len() as u64, s.files_done + 1, "sobrou um temporário: {:?}", names.keys());
}

#[test]
fn skipping_while_moving_keeps_source_and_packages() {
    let t = Temp::new();
    let a = t.write("src/a.txt", "a");
    let b = t.write("src/b.txt", "b");
    let package = t.write("src/node_modules/x.js", "x");
    let o = Options { move_files: true, skip_packages: true, purge: true, ..t.options(&["src"], "out") };
    let request = Request::Copy { options: o, ask_packages: false, review: true };
    let o = Operation::start(request);
    while o.status().stage != Stage::Review {
        std::thread::sleep(Duration::from_millis(1));
    }
    let files = o.files().unwrap();
    let at = |p: &Path| (0..files.len()).find(|i| files.path(*i) == p).unwrap();
    assert!(!t.path("out").exists());
    o.set_removed(&[at(&a), at(&b)], true);
    o.set_removed(&[at(&b)], false);
    assert_eq!(files.wanted(), (1, 1));
    o.answer_review();
    while !o.finished() {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(a.exists() && !b.exists() && package.exists());
    assert!(t.path("out/src/b.txt").exists() && !t.path("out/src/a.txt").exists());
    assert_eq!(o.status().copy.packages_kept, 1);
}

#[test]
fn removed_files_take_their_folders_along() {
    let t = Temp::new();
    t.write("src/keep/a.txt", "a");
    t.write("src/gone/deep/b.txt", "b");
    fs::create_dir_all(t.path("src/gone/empty")).unwrap();
    fs::create_dir_all(t.path("src/empty")).unwrap();
    // Outra origem, vazia, na mesma pasta: não pode sumir por causa da primeira.
    fs::create_dir_all(t.path("other")).unwrap();
    for all in [false, true] {
        let options = t.options(&["src", "other"], if all { "none" } else { "out" });
        let o = Operation::start(Request::Copy { options, ask_packages: false, review: true });
        while o.status().stage != Stage::Review {
            std::thread::sleep(Duration::from_millis(1));
        }
        let files = o.files().unwrap();
        let out = (0..files.len()).filter(|i| all || files.name(*i).ends_with("b.txt"));
        o.set_removed(&out.collect::<Vec<_>>(), true);
        o.answer_review();
        while !o.finished() {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(o.issues(0).is_empty(), "{:?}", o.issues(0));
    }
    let names = |p: &str| tree(&t.path(p)).into_keys().collect::<Vec<_>>();
    let expected = ["other", "src", "src/empty", "src/keep", "src/keep/a.txt"].map(PathBuf::from);
    assert_eq!(names("out"), expected);
    assert_eq!(names("none"), [PathBuf::from("other")]);
}
