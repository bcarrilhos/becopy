//! Recursos além da cópia simples: vários destinos, reconexão, checksums, permissões, arquivos em
//! uso e exclusão segura.

use becopy::checksum::{self, Algorithm};
use becopy::operation::{Operation, Request, Stage};
use becopy::{Found, Group, Kind, Options, Plan, Policy, Progress, Snapshot, erase};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Temp {
        static N: AtomicU32 = AtomicU32::new(0);
        let name = format!("becopy-features-{}-{}", std::process::id(), N.fetch_add(1, Relaxed));
        let p = std::env::temp_dir().canonicalize().unwrap().join(name);
        // Sem o prefixo `\\?\`, como os caminhos chegam no uso de verdade.
        let p = PathBuf::from(p.to_str().unwrap().trim_start_matches(r"\\?\"));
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
    fn read(&self, p: &str) -> Vec<u8> {
        fs::read(self.path(p)).unwrap_or_else(|e| panic!("{p}: {e}"))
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
fn start(o: Options) -> Group {
    Group::start(Plan::scan_all(o, &AtomicBool::new(false), &Found::default()).unwrap())
}
fn finish(g: &Group) -> Snapshot {
    g.wait();
    g.snapshot()
}
fn ok(o: Options) -> Group {
    let g = start(o);
    let s = finish(&g);
    assert_eq!(s.files_failed, 0, "{:?}", g.issues());
    assert_eq!((s.bytes_done, s.work_done), (s.bytes_total, s.work_total));
    g
}
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(60), "não aconteceu: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}
/// Nomes que sobraram de uma cópia interrompida.
fn leftovers(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut queue = vec![dir.to_path_buf()];
    while let Some(d) = queue.pop() {
        for e in fs::read_dir(d).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                queue.push(e.path());
            } else if e.file_name().to_string_lossy().starts_with("~becopy") {
                found.push(e.path());
            }
        }
    }
    found
}
fn sample(t: &Temp) {
    t.write("src/sub/a.txt", "a");
    t.write("src/b.bin", noise(300_000, 1));
    t.write("src/big.bin", noise(21_000_000, 2));
    fs::create_dir_all(t.path("src/vazia/dentro")).unwrap();
}
const FILES: [&str; 3] = ["src/sub/a.txt", "src/b.bin", "src/big.bin"];

// ---------------------------------------------------------------- vários destinos

#[test]
fn copies_to_several_destinations() {
    let t = Temp::new();
    sample(&t);
    let also = vec![t.path("two"), t.path("three"), t.path("one/../one")];
    let g = ok(Options { also, verify: true, ..t.options(&["src"], "one") });
    // O destino repetido conta uma vez só.
    assert_eq!(g.snapshot().files_done, 9);
    for d in ["one", "two", "three"] {
        for f in FILES {
            assert!(t.read(&format!("{d}/{f}")) == t.read(f), "{d}/{f}");
        }
        assert!(t.path(d).join("src/vazia/dentro").is_dir());
    }
}

#[test]
fn moves_only_after_every_copy() {
    let t = Temp::new();
    sample(&t);
    let before: Vec<_> = FILES.iter().map(|f| t.read(f)).collect();
    ok(Options { move_files: true, also: vec![t.path("two")], ..t.options(&["src"], "one") });
    for (f, data) in FILES.iter().zip(&before) {
        assert!(t.read(&format!("one/{f}")) == *data && t.read(&format!("two/{f}")) == *data);
    }
    assert!(!t.path("src").exists());
}

#[test]
fn a_failed_copy_blocks_the_move() {
    let t = Temp::new();
    sample(&t);
    let stone = t.write("two/src/sub", "um arquivo no lugar da pasta");
    let o = Options { move_files: true, also: vec![t.path("two")], ..t.options(&["src"], "one") };
    let g = start(o);
    assert!(finish(&g).files_failed > 0);
    assert!(FILES.iter().all(|f| t.path(f).exists()) && !t.path("one/src").exists());
    // A leitura já não tinha como copiar a pasta, então repetir só a parte que falhou não basta.
    assert!(!g.can_retry());
    fs::remove_file(stone).unwrap();
}

#[test]
fn retry_after_a_blocked_move() {
    let t = Temp::new();
    sample(&t);
    let o = Options { move_files: true, also: vec![t.path("two")], ..t.options(&["src"], "one") };
    let plans = Plan::scan_all(o, &AtomicBool::new(false), &Found::default()).unwrap();
    // Some depois da leitura: falha no destino extra.
    fs::rename(t.path("src/b.bin"), t.path("b.bin")).unwrap();
    let g = Group::start(plans);
    finish(&g);
    assert!(g.can_retry() && t.path("src/big.bin").exists() && !t.path("one/src").exists());
    fs::rename(t.path("b.bin"), t.path("src/b.bin")).unwrap();
    let again = Group::start(g.retry_plans());
    assert_eq!(finish(&again).files_failed, 0, "{:?}", again.issues());
    assert!(!t.path("src").exists());
    assert!(FILES.iter().all(|f| t.read(&format!("one/{f}")) == t.read(&format!("two/{f}"))));
}

// ---------------------------------------------------------------- só pastas

#[test]
fn folders_only() {
    let t = Temp::new();
    sample(&t);
    let g = ok(Options { folders_only: true, move_files: true, ..t.options(&["src", "src/b.bin"], "out") });
    assert_eq!(g.snapshot().files_total, 0);
    assert!(t.path("out/src/sub").is_dir() && t.path("out/src/vazia/dentro").is_dir());
    assert!(!t.path("out/src/b.bin").exists() && !t.path("out/b.bin").exists());
    assert!(FILES.iter().all(|f| t.path(f).exists()), "a origem não pode mudar");
}

// ---------------------------------------------------------------- checksums

fn check(file: &Path) -> (u64, Vec<PathBuf>) {
    let p = Progress::default();
    checksum::check(file, &p).unwrap();
    let bad = p.issues().into_iter().filter(|i| i.kind == Kind::Error).map(|i| i.path).collect();
    (p.files_done.load(Relaxed), bad)
}

#[test]
fn checksums_of_a_copy() {
    let t = Temp::new();
    sample(&t);
    t.write("src/copia.bin", noise(300_000, 1)); // repetido, que vira vínculo
    for (algorithm, verify) in [(Algorithm::Sha256, true), (Algorithm::Md5, false)] {
        let out = algorithm.name();
        let dedup = becopy::Dedup::Link;
        let o = Options { checksum: Some(algorithm), verify, dedup, ..t.options(&["src"], out) };
        ok(o);
        let list = t.path(&format!("{out}/src.{out}"));
        assert_eq!(check(&list), (4, vec![]));
        // O mesmo que o hash calculado direto da origem.
        let p = Progress::default();
        let own = checksum::create(&[t.path("src")], None, algorithm, &p).unwrap().unwrap();
        assert_eq!(fs::read_to_string(own).unwrap(), fs::read_to_string(&list).unwrap());
        let ours = Command::new(format!("{out}sum")).arg("-c").arg(&list).current_dir(t.path(out)).output();
        if cfg!(target_os = "linux") {
            assert!(ours.unwrap().status.success(), "o {out}sum do sistema não aceitou");
        }
    }
    // Uma mudança de um byte e um arquivo que sumiu aparecem; o resto confere.
    let mut data = t.read("md5/src/big.bin");
    data[10_000_000] ^= 1;
    t.write("md5/src/big.bin", data);
    fs::remove_file(t.path("md5/src/sub/a.txt")).unwrap();
    let (good, mut bad) = check(&t.path("md5/src.md5"));
    bad.sort();
    assert_eq!((good, bad), (2, vec![t.path("md5/src/big.bin"), t.path("md5/src/sub/a.txt")]));
    assert!(checksum::check(&t.path("src/b.bin"), &Progress::default()).is_err());
}

// ---------------------------------------------------------------- exclusão segura

fn erase_all(roots: &[PathBuf]) -> Progress {
    let p = Progress::default();
    let found = erase::list(roots, &p);
    erase::run(&found, 2, &p);
    p
}

#[test]
fn erases_files_and_folders() {
    let t = Temp::new();
    sample(&t);
    t.write("fica.txt", "fica");
    let locked = t.path("src/sub/a.txt");
    let mut m = fs::metadata(&locked).unwrap().permissions();
    m.set_readonly(true);
    fs::set_permissions(&locked, m).unwrap();
    let p = erase_all(&[t.path("src"), t.path("src/sub")]);
    assert_eq!((p.files_done.load(Relaxed), p.files_failed.load(Relaxed)), (3, 0), "{:?}", p.issues());
    assert_eq!(p.bytes_done.load(Relaxed), p.bytes_total.load(Relaxed));
    assert!(!t.path("src").exists() && t.path("fica.txt").exists());
}

#[test]
fn erasing_keeps_what_other_names_still_use() {
    let t = Temp::new();
    let a = t.write("a.bin", noise(100_000, 5));
    fs::hard_link(&a, t.path("b.bin")).unwrap();
    let p = erase_all(std::slice::from_ref(&a));
    assert!(!a.exists() && t.read("b.bin") == noise(100_000, 5));
    assert!(p.issues().iter().any(|i| i.kind == Kind::Warning));
}

#[test]
fn erasing_overwrites_the_content() {
    // Um segundo nome criado depois da checagem não existe na prática; aqui, um arquivo aberto antes
    // mostra o que ficou no lugar do conteúdo.
    let t = Temp::new();
    let path = t.write("segredo.txt", "x".repeat(50_000));
    let open = fs::File::open(&path).unwrap();
    erase_all(std::slice::from_ref(&path));
    let left = std::io::read_to_string(open).unwrap_or_default();
    assert!(!path.exists() && !left.contains("xxxx"));
}

#[test]
fn refuses_to_erase_the_home_folder() {
    let home = std::env::home_dir().unwrap();
    let mut roots: Vec<PathBuf> = home.ancestors().map(Into::into).collect();
    let count = roots.len() as u64;
    roots.dedup();
    let p = Progress::default();
    assert!(erase::list(&roots, &p).is_empty());
    assert_eq!(p.files_failed.load(Relaxed), count);
}

#[cfg(unix)]
#[test]
fn erasing_does_not_follow_links() {
    let t = Temp::new();
    t.write("fora/a.txt", "intocado");
    fs::create_dir(t.path("dir")).unwrap();
    std::os::unix::fs::symlink(t.path("fora"), t.path("dir/pasta")).unwrap();
    std::os::unix::fs::symlink(t.path("fora/a.txt"), t.path("dir/arquivo")).unwrap();
    let p = erase_all(&[t.path("dir")]);
    assert!(!t.path("dir").exists() && t.read("fora/a.txt") == b"intocado", "{:?}", p.issues());
}

#[test]
fn erase_asks_first() {
    let t = Temp::new();
    sample(&t);
    for yes in [false, true] {
        let o = Operation::start(Request::Erase { roots: vec![t.path("src")], passes: 1 });
        wait_until("perguntar", || o.status().stage == Stage::AskErase);
        assert_eq!(o.status().copy.files_total, 3);
        assert!(t.path("src/b.bin").exists());
        o.answer_erase(yes);
        wait_until("terminar", || o.finished());
        assert_eq!(t.path("src").exists(), !yes);
    }
}

// ---------------------------------------------------------------- comando do fim

#[test]
fn runs_a_command_at_the_end() {
    let t = Temp::new();
    sample(&t);
    let out = t.path("result.txt");
    let command = if cfg!(windows) {
        // O desvio vem antes: em "3> arquivo", o cmd leria o 3 como o número da saída.
        format!("> \"{}\" echo %BECOPY_STATUS% %BECOPY_COPIED%", out.display())
    } else {
        format!("echo $BECOPY_STATUS $BECOPY_COPIED > '{}'", out.display())
    };
    let options = Options { after: Some(command), ..t.options(&["src"], "out") };
    let o = Operation::start(Request::Copy { options, ask_packages: false, review: false });
    wait_until("rodar o comando", || fs::read_to_string(&out).is_ok_and(|s| s.contains('\n')));
    assert_eq!(fs::read_to_string(&out).unwrap().trim(), "ok 3");
    wait_until("terminar", || o.finished());
}

// ---------------------------------------------------------------- reconexão

/// Um "disco" que dá para tirar e pôr de volta: no Linux, um link para outro volume; no Windows,
/// uma letra criada com `subst`.
struct Drive {
    root: PathBuf,
    target: PathBuf,
    /// As letras são da máquina toda: um teste por vez, para um não tirar o disco do outro.
    _turn: MutexGuard<'static, ()>,
}
impl Drive {
    /// `None` se esta máquina não tem como simular.
    fn new(t: &Temp) -> Option<Drive> {
        static TURN: Mutex<()> = Mutex::new(());
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let drive = if cfg!(windows) {
            let letter = ('P'..='Y').rev().find(|c| !Path::new(&format!("{c}:\\")).exists())?;
            // Se `target` estiver em outro volume que a pasta temporária, mover também copia.
            let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join(t.0.file_name()?);
            Drive { root: format!("{letter}:\\").into(), target, _turn }
        } else {
            let target = PathBuf::from(format!("/dev/shm/{}", t.0.file_name()?.to_str()?));
            Drive { root: t.path("disk"), target, _turn }
        };
        fs::create_dir_all(&drive.target).ok()?;
        drive.plug();
        Some(drive)
    }
    fn plug(&self) {
        #[cfg(windows)]
        assert!(Command::new("subst").arg(self.letter()).arg(&self.target).status().unwrap().success());
        #[cfg(unix)]
        std::os::unix::fs::symlink(&self.target, &self.root).unwrap();
    }
    fn unplug(&self) {
        #[cfg(windows)]
        let _ = Command::new("subst").arg(self.letter()).arg("/D").status();
        #[cfg(unix)]
        let _ = fs::remove_file(&self.root);
    }
    #[cfg(windows)]
    fn letter(&self) -> String {
        self.root.to_str().unwrap()[..2].into()
    }
}
impl Drop for Drive {
    fn drop(&mut self) {
        self.unplug();
        let _ = fs::remove_dir_all(&self.target);
    }
}

fn unplugged_in_the_middle(from_drive: bool, move_files: bool) {
    let t = Temp::new();
    let Some(d) = Drive::new(&t) else { return };
    let src = if from_drive { d.root.join("src") } else { t.path("src") };
    let data = |i: u64| noise(if i < 6 { 9_000_000 } else { 20_000 }, i);
    for i in 0..600 {
        let p = src.join(format!("p{}/f{i}.bin", i % 40));
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data(i)).unwrap();
    }
    let dest = if from_drive { t.path("out") } else { d.root.join("out") };
    if move_files && fs::hard_link(src.join("p0/f0.bin"), d.root.join("probe")).is_ok() {
        // No mesmo volume, mover só renomeia e acaba antes da queda: não haveria o que testar.
        assert!(std::env::var_os("CI").is_none(), "o teste precisa de dois volumes");
        return;
    }
    let g = start(Options {
        sources: vec![src.clone()],
        dest: dest.clone(),
        move_files,
        policy: Policy::Skip,
        threads: Some(4),
        ..Default::default()
    });
    wait_until("começar", || g.snapshot().files_done > 20);
    d.unplug();
    wait_until("perceber a queda", || g.snapshot().reconnecting || g.finished());
    assert!(!g.finished(), "{:?}", g.issues());
    let s = g.snapshot();
    assert!(s.paused && s.notice.is_some() && s.files_failed == 0);
    std::thread::sleep(Duration::from_millis(300));
    d.plug();
    let s = finish(&g);
    assert_eq!((s.files_failed, s.files_done), (0, 600), "{:?}", g.issues());
    assert!(!s.reconnecting && s.notice.is_none());
    for i in 0..600 {
        let p = format!("p{}/f{i}.bin", i % 40);
        assert!(fs::read(dest.join("src").join(&p)).unwrap() == data(i), "{p}");
    }
    assert_eq!(leftovers(&dest), Vec::<PathBuf>::new());
    assert_eq!(src.exists(), !move_files);
}
#[test]
fn waits_for_the_destination_to_come_back() {
    unplugged_in_the_middle(false, false);
}
#[test]
fn waits_for_the_source_to_come_back() {
    unplugged_in_the_middle(true, false);
}
#[test]
fn moving_waits_too() {
    unplugged_in_the_middle(false, true);
}
#[test]
fn cancel_while_disconnected() {
    let t = Temp::new();
    let Some(d) = Drive::new(&t) else { return };
    for i in 0..2000 {
        t.write(&format!("src/f{i}"), noise(20_000, i));
    }
    let g = start(Options { sources: vec![t.path("src")], dest: d.root.join("out"), ..Default::default() });
    wait_until("começar", || g.snapshot().files_done > 5);
    d.unplug();
    wait_until("perceber a queda", || g.snapshot().reconnecting);
    g.cancel();
    let start = Instant::now();
    assert!(finish(&g).cancelled && start.elapsed() < Duration::from_secs(5));
}

/// Um arquivo que sumiu de verdade continua sendo uma falha, sem esperar.
#[test]
fn a_missing_file_is_not_a_missing_disk() {
    let t = Temp::new();
    sample(&t);
    let plans =
        Plan::scan_all(t.options(&["src"], "out"), &AtomicBool::new(false), &Found::default()).unwrap();
    fs::remove_file(t.path("src/b.bin")).unwrap();
    let s = finish(&Group::start(plans));
    assert_eq!((s.files_failed, s.files_done), (1, 2));
}

// ---------------------------------------------------------------- permissões

#[cfg(target_os = "linux")]
#[test]
fn copies_acls() {
    let t = Temp::new();
    sample(&t);
    let set = |args: &[&str]| Command::new("setfacl").args(args).current_dir(&t.0).status();
    if !set(&["-m", "u:12345:r", "src/b.bin"]).is_ok_and(|s| s.success()) {
        return; // sem o programa ou sem ACL neste disco
    }
    assert!(set(&["-m", "d:u:12345:rwx", "src/sub"]).unwrap().success());
    let get = |p: &str| {
        let o = Command::new("getfacl").args(["-cn", p]).current_dir(&t.0).output().unwrap();
        String::from_utf8(o.stdout).unwrap()
    };
    ok(Options { permissions: true, ..t.options(&["src"], "out") });
    ok(t.options(&["src"], "plain"));
    for p in ["src/b.bin", "src/sub"] {
        assert!(get(p).contains("12345"));
        assert_eq!(get(p), get(&format!("out/{p}")));
        assert!(!get(&format!("plain/{p}")).contains("12345"));
    }
}

#[cfg(windows)]
#[test]
fn copies_acls() {
    let t = Temp::new();
    sample(&t);
    let icacls = |p: &str, args: &[&str]| {
        let o = Command::new("icacls").arg(t.path(p)).args(args).output().unwrap();
        assert!(o.status.success(), "{o:?}");
        // A primeira linha traz o caminho antes da primeira regra.
        String::from_utf8_lossy(&o.stdout).replace(t.path(p).to_str().unwrap(), "").replace(' ', "")
    };
    // S-1-5-32-546 é o grupo Convidados. A pasta também perde a herança.
    icacls("src/b.bin", &["/grant", "*S-1-5-32-546:(R)"]);
    icacls("src/big.bin", &["/grant", "*S-1-5-32-546:(R)"]);
    icacls("src/sub", &["/inheritance:d", "/grant", "*S-1-5-32-546:(OI)(CI)(RX)"]);
    ok(Options { permissions: true, verify: true, ..t.options(&["src"], "out") });
    ok(t.options(&["src"], "plain"));
    for p in ["src/b.bin", "src/big.bin", "src/sub", "src/sub/a.txt"] {
        assert_eq!(icacls(p, &[]), icacls(&format!("out/{p}"), &[]), "{p}");
        assert_ne!(icacls(p, &[]), icacls(&format!("plain/{p}"), &[]), "{p}");
    }
}

// ---------------------------------------------------------------- arquivos em uso

/// Copia pelo programa de terminal, que é quem serve de auxiliar para o instantâneo.
#[cfg(windows)]
#[test]
fn copies_files_in_use() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = Temp::new();
    sample(&t);
    let hold = |p: &str| fs::File::options().read(true).write(true).share_mode(0).open(t.path(p)).unwrap();
    let (_a, _b) = (hold("src/b.bin"), hold("src/big.bin"));
    let run = |dest: &str, args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_becopy"));
        let o = c.env("LOCALAPPDATA", &t.0).arg(t.path("src")).arg(t.path(dest)).args(args).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).into_owned())
    };
    let (good, text) = run("plain", &[]);
    assert!(!good && text.contains("outro programa está usando"), "{text}");
    // Só administradores tiram instantâneos sem responder a uma pergunta na tela.
    if !Command::new("net").arg("session").output().is_ok_and(|o| o.status.success()) {
        return;
    }
    let shadows = || {
        let o = Command::new("vssadmin").args(["list", "shadows"]).output().unwrap();
        String::from_utf8_lossy(&o.stdout).matches("HarddiskVolumeShadowCopy").count()
    };
    let before = shadows();
    let (good, text) = run("out", &["--locked-files", "--verify", "--checksum"]);
    assert!(good, "{text}");
    drop((_a, _b));
    for f in FILES {
        assert!(t.read(&format!("out/{f}")) == t.read(f), "{f}");
    }
    assert_eq!(check(&t.path("out/src.sha256")), (3, vec![]));
    wait_until("excluir o instantâneo", || shadows() == before);
}
