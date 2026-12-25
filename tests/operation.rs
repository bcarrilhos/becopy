//! Testes da operação com perguntas, que a janela usa.

use becopy::operation::{Operation, PackageChoice, Request, Stage, Status};
use becopy::queue::Queue;
use becopy::{Kind, Options, Policy};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Temp {
        static N: AtomicU32 = AtomicU32::new(0);
        let name = format!("becopy-operation-{}-{}", std::process::id(), N.fetch_add(1, Relaxed));
        let p = std::env::temp_dir().canonicalize().unwrap().join(name);
        fs::create_dir_all(&p).unwrap();
        Temp(p)
    }
    fn path(&self, p: &str) -> PathBuf {
        self.0.join(p)
    }
    fn write(&self, p: &str, data: &str) -> PathBuf {
        let p = self.path(p);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, data).unwrap();
        p
    }
    fn copy(&self, move_files: bool) -> Operation {
        let options = Options {
            sources: vec![self.path("src")],
            dest: self.path("out"),
            move_files,
            skip_packages: true,
            ..Default::default()
        };
        Operation::start(Request::Copy { options, ask_packages: true, review: false })
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn wait_for(o: &Operation, stage: Stage) -> Status {
    let start = Instant::now();
    loop {
        let s = o.status();
        if s.stage == stage && (stage != Stage::Done || o.finished()) {
            return s;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "parou em {s:?}, esperando {stage:?}");
        std::thread::sleep(Duration::from_millis(2));
    }
}
fn project(t: &Temp) -> (PathBuf, PathBuf) {
    t.write("src/a.txt", "a");
    let package = t.write("src/node_modules/x/i.js", "12345");
    (package, t.path("out/src/node_modules/x/i.js"))
}

#[test]
fn asks_about_packages() {
    for (choice, copied, kept) in [
        (PackageChoice::Skip, false, true),
        (PackageChoice::Purge, false, false),
        (PackageChoice::Include, true, false),
    ] {
        let t = Temp::new();
        let (from, to) = project(&t);
        let o = t.copy(true);
        let s = wait_for(&o, Stage::AskPackages);
        assert_eq!((s.packages.count, s.packages.files, s.packages.bytes), (1, 1, 5));
        assert_eq!((s.packages.names.as_str(), s.copy.bytes_total), ("node_modules", 6));
        assert!(!t.path("out").exists());
        o.answer_packages(choice);
        let s = wait_for(&o, Stage::Done);
        assert_eq!((to.exists(), from.exists()), (copied, kept), "{choice:?}");
        assert_eq!(s.copy.files_failed, 0);
        assert!(t.path("out/src/a.txt").exists() && !t.path("src/a.txt").exists());
    }
}

#[test]
fn asks_about_conflicts() {
    let t = Temp::new();
    t.write("src/a.txt", "novo");
    t.write("src/b.txt", "b");
    let old = t.write("out/src/a.txt", "antigo");
    let read = |p: &Path| fs::read_to_string(p).unwrap();
    for (policy, content) in [(Policy::Skip, "antigo"), (Policy::Overwrite, "novo")] {
        let o = t.copy(false);
        assert!(wait_for(&o, Stage::AskConflicts).conflicts >= 1);
        // A resposta de outra pergunta não vale.
        o.answer_packages(PackageChoice::Skip);
        o.answer_conflicts(policy);
        wait_for(&o, Stage::Done);
        assert_eq!(read(&old), content);
    }
}

#[test]
fn cancel_while_asking_changes_nothing() {
    let t = Temp::new();
    project(&t);
    let o = t.copy(true);
    wait_for(&o, Stage::AskPackages);
    o.cancel();
    assert!(wait_for(&o, Stage::Done).copy.cancelled);
    assert!(!t.path("out").exists() && t.path("src/a.txt").exists() && !o.can_retry());
}

#[test]
fn retry_finishes_what_failed() {
    let t = Temp::new();
    let (package, _) = project(&t);
    t.write("src/sub/b.txt", "b");
    t.write("out/src/x", "faz a pasta não ir inteira com um rename");
    let mut o = t.copy(true);
    wait_for(&o, Stage::AskPackages);
    // Some depois da leitura, então a cópia falha.
    fs::rename(t.path("src/sub/b.txt"), t.path("b.txt")).unwrap();
    o.answer_packages(PackageChoice::Purge);
    let s = wait_for(&o, Stage::Done);
    assert_eq!((s.copy.files_failed, s.copy.files_done), (1, 1));
    assert!(package.exists());
    assert!(o.issues(0).iter().any(|i| i.kind == Kind::Error));
    assert!(o.can_retry());

    fs::create_dir_all(t.path("src/sub")).unwrap();
    fs::rename(t.path("b.txt"), t.path("src/sub/b.txt")).unwrap();
    assert!(o.retry());
    let s = wait_for(&o, Stage::Done);
    assert_eq!((s.copy.files_failed, s.copy.files_done), (0, 1));
    assert!(t.path("out/src/sub/b.txt").exists() && !t.path("src").exists(), "{:?}", o.issues(0));
    assert!(!o.can_retry() && !o.retry());
    assert!(o.issues(0).iter().all(|i| i.kind == Kind::Excluded), "{:?}", o.issues(0));
}

#[test]
fn clean_only_after_the_answer() {
    let t = Temp::new();
    let (package, _) = project(&t);
    let clean = || Operation::start(Request::Clean { roots: vec![t.path("src")], builds: false });
    let o = clean();
    let s = wait_for(&o, Stage::AskPackages);
    assert_eq!((s.packages.count, o.issues(0).len()), (1, 1));
    o.answer_packages(PackageChoice::Skip);
    wait_for(&o, Stage::Done);
    assert!(package.exists());
    let o = clean();
    wait_for(&o, Stage::AskPackages);
    o.answer_packages(PackageChoice::Purge);
    let s = wait_for(&o, Stage::Done);
    assert_eq!((s.copy.packages_purged, s.copy.purged_files), (1, 1));
    assert!(!t.path("src/node_modules").exists() && t.path("src/a.txt").exists());
}

#[test]
fn queued_copies_wait_their_turn() {
    let t = Temp::new();
    let queue = Arc::new(Queue::default());
    let copy = |name: &str, move_files| {
        let options = Options {
            sources: vec![t.write(&format!("{name}/{name}.txt"), name)],
            dest: t.path("out"),
            move_files,
            ..Default::default()
        };
        Operation::start_in(&queue, Request::Copy { options, ask_packages: false, review: false }, true)
    };
    // Uma cópia grande e pausada segura a vez.
    let big = t.path("big.bin");
    fs::File::create(&big).unwrap().set_len(1 << 30).unwrap();
    let options = Options { sources: vec![big], dest: t.path("held"), ..Default::default() };
    let first =
        Operation::start_in(&queue, Request::Copy { options, ask_packages: false, review: false }, true);
    wait_for(&first, Stage::Copying);
    first.pause(true);

    let second = copy("b", false);
    assert_eq!(wait_for(&second, Stage::Waiting).ahead, 1);
    let third = copy("c", false);
    assert_eq!(wait_for(&third, Stage::Waiting).ahead, 2);
    // Mover no mesmo disco é instantâneo e não espera.
    wait_for(&copy("d", true), Stage::Done);
    assert!(t.path("out/d.txt").exists() && !t.path("out/b.txt").exists());

    third.start_now();
    wait_for(&third, Stage::Done);
    assert!(t.path("out/c.txt").exists() && !t.path("out/b.txt").exists());
    // Sair da fila não segura quem vem depois.
    let fourth = copy("e", false);
    wait_for(&fourth, Stage::Waiting);
    second.cancel();
    wait_for(&second, Stage::Done);
    first.cancel();
    wait_for(&fourth, Stage::Done);
    assert!(t.path("out/e.txt").exists() && !t.path("out/b.txt").exists());
}

#[test]
fn several_destinations_share_the_list() {
    let t = Temp::new();
    for name in ["a.txt", "b.txt", "c.txt"] {
        t.write(&format!("src/{name}"), name);
    }
    fs::File::create(t.path("src/big.bin")).unwrap().set_len(1 << 30).unwrap();
    let options = Options {
        sources: vec![t.path("src")],
        dest: t.path("one"),
        also: vec![t.path("two")],
        move_files: true,
        ..Default::default()
    };
    let o = Operation::start(Request::Copy { options, ask_packages: false, review: true });
    wait_for(&o, Stage::Review);
    let at = |name: &str| {
        let files = o.files().unwrap();
        let i = (0..files.len()).find(|i| files.path(*i).ends_with(name)).unwrap();
        (files, i)
    };
    // Tirado na revisão: não vai para nenhum destino e continua na origem.
    o.set_removed(&[at("a.txt").1], true);
    o.answer_review();
    wait_for(&o, Stage::Copying);
    // Pulado durante a cópia: a origem também não pode ser movida depois.
    let (files, big) = at("big.bin");
    o.skip_files(&files, &[big]);
    let s = wait_for(&o, Stage::Done);
    assert_eq!(s.copy.files_failed, 0, "{:?}", o.issues(0));
    for name in ["one", "two"] {
        assert!(!t.path(name).join("src/a.txt").exists() && !t.path(name).join("src/big.bin").exists());
        assert_eq!(fs::read(t.path(name).join("src/c.txt")).unwrap(), b"c.txt");
    }
    assert!(t.path("src/a.txt").exists() && t.path("src/big.bin").exists());
    assert!(!t.path("src/b.txt").exists() && !t.path("src/c.txt").exists());
}
