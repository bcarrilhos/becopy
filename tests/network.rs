//! Um servidor e um cliente de verdade, na própria máquina.

use becopy::net::client::{Host, Remote};
use becopy::net::config::{Config, Secret};
use becopy::net::server::Service;
use becopy::net::{NetError, Refusal, Source};
use becopy::operation::{Operation, PackageChoice, Request, Stage, Status};
use becopy::{Kind, Options, Policy};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

struct Scene {
    root: PathBuf,
    service: Service,
    config: Config,
}
impl Scene {
    fn new(name: &str, password: Option<&str>) -> Scene {
        let root = std::env::temp_dir().join(format!("becopy-net-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Fotos/viagem/vazia")).unwrap();
        fs::create_dir_all(root.join("dest")).unwrap();
        fs::write(root.join("secret.txt"), "x").unwrap();
        let config = Config {
            serving: true,
            secret: password.map(|p| Secret::new(p).unwrap()),
            folders: vec![root.join("Fotos")],
            ..Default::default()
        };
        let mut service = Service::on_port(0);
        service.apply(&config).unwrap();
        Scene { root, service, config }
    }
    fn write(&self, path: &str, data: impl AsRef<[u8]>) {
        let p = self.root.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
    fn host(&self) -> Host {
        let address = ([127, 0, 0, 1], self.service.port().unwrap()).into();
        Host { name: "sala.becopy".into(), address }
    }
    fn remote(&self, password: Option<&str>) -> Remote {
        Remote::new(self.host(), password.map(Into::into))
    }
    fn options(&self) -> Options {
        Options { dest: self.root.join("dest"), ..Default::default() }
    }
    fn fetch(&self, paths: &[&str], options: Options) -> Operation {
        let from = Source {
            remote: Arc::new(self.remote(None)),
            paths: paths.iter().map(|p| p.to_string()).collect(),
        };
        Operation::start(Request::Fetch { from, options, ask_packages: true })
    }
}
impl Drop for Scene {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn until(o: &Operation, what: &str, done: impl Fn(&Status) -> bool) -> Status {
    let start = Instant::now();
    loop {
        let s = o.status();
        if done(&s) {
            return s;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "não aconteceu: {what}\n{s:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn finish(o: &Operation) -> Status {
    until(o, "terminar", |_| o.finished())
}
fn noise(n: usize) -> Vec<u8> {
    let mut x = 88172645463325252u64;
    let next = |_| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as u8
    };
    (0..n).map(next).collect()
}
fn no_temporaries(dir: &Path) {
    for e in fs::read_dir(dir).unwrap().flatten() {
        assert!(!e.file_name().to_string_lossy().starts_with("~becopy"), "{:?}", e.path());
    }
}

#[test]
fn starts_with_everything_closed() {
    let mut s = Service::on_port(0);
    s.apply(&Config::default()).unwrap();
    assert!(s.port().is_none() && !s.visible());
}

#[test]
fn copies_a_tree() {
    let s = Scene::new("tree", None);
    let big = noise(20 << 20);
    s.write("Fotos/big.bin", &big);
    s.write("Fotos/ação.txt", "olá");
    s.write("Fotos/zero", "");
    for i in 0..300 {
        s.write(&format!("Fotos/viagem/{i}.txt"), format!("arquivo {i}"));
    }
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let f = fs::File::options().write(true).open(s.root.join("Fotos/zero")).unwrap();
    f.set_modified(old).unwrap();
    drop(f);

    let o = s.fetch(&["Fotos"], Options { verify: true, ..s.options() });
    let end = finish(&o);
    assert_eq!((end.copy.files_done, end.copy.files_failed), (303, 0), "{:?}", o.issues(0));
    assert_eq!(end.copy.work_done, end.copy.work_total);
    let to = s.root.join("dest/Fotos");
    assert!(fs::read(to.join("big.bin")).unwrap() == big);
    assert_eq!(fs::read_to_string(to.join("ação.txt")).unwrap(), "olá");
    assert_eq!(fs::read_to_string(to.join("viagem/299.txt")).unwrap(), "arquivo 299");
    assert!(to.join("viagem/vazia").is_dir());
    assert_eq!(to.join("zero").metadata().unwrap().modified().unwrap(), old);
    no_temporaries(&to);

    // De novo: tudo já está lá.
    let o = s.fetch(&["Fotos"], s.options());
    until(&o, "perguntar", |s| s.stage == Stage::AskConflicts);
    o.answer_conflicts(Policy::Different);
    assert_eq!(finish(&o).copy.files_skipped, 303);
    // Manter os dois não toca no que já estava.
    let o = s.fetch(&["Fotos/ação.txt"], Options { dest: to.clone(), ..Default::default() });
    until(&o, "perguntar", |s| s.stage == Stage::AskConflicts);
    o.answer_conflicts(Policy::KeepBoth);
    finish(&o);
    assert_eq!(fs::read_to_string(to.join("ação (2).txt")).unwrap(), "olá");
}

#[test]
fn password_is_required() {
    let s = Scene::new("password", Some("abre-te"));
    assert!(matches!(s.remote(None).connect(), Err(NetError::PasswordNeeded)));
    assert!(matches!(s.remote(Some("errada")).connect(), Err(NetError::WrongPassword)));
    let list = s.remote(Some("abre-te")).connect().unwrap().list("").unwrap();
    assert_eq!(list.items[0].name, "Fotos");
    for _ in 0..16 {
        let _ = s.remote(Some("errada")).connect();
    }
    assert!(matches!(s.remote(Some("abre-te")).connect(), Err(NetError::Blocked)));
}

#[test]
fn only_shared_folders_and_only_while_shared() {
    let mut s = Scene::new("shared", None);
    s.write("Fotos/a.txt", "a");
    let mut c = s.remote(None).connect().unwrap();
    let names = |l: becopy::net::client::Listing| l.items.into_iter().map(|i| i.name).collect::<Vec<_>>();
    assert_eq!(names(c.list("").unwrap()), ["Fotos"]);
    assert_eq!(names(c.list("Fotos").unwrap()), ["viagem", "a.txt"]);
    for path in ["Fotos/..", "Fotos/../dest", "dest", "/", "..", "Fotos/a.txt/.."] {
        assert!(matches!(c.list(path), Err(NetError::Refused(Refusal::NotFound))), "{path}");
    }
    // Parar de compartilhar vale na hora, até para quem já estava conectado.
    s.config.folders.clear();
    s.service.apply(&s.config).unwrap();
    assert!(c.list("Fotos").is_err());
    assert!(names(s.remote(None).connect().unwrap().list("").unwrap()).is_empty());
    let remote = s.remote(None);
    s.config.serving = false;
    s.service.apply(&s.config).unwrap();
    assert!(remote.connect().is_err());
}

#[test]
fn packages_are_asked_about() {
    let s = Scene::new("packages", None);
    s.write("Fotos/site/index.js", "1");
    s.write("Fotos/site/node_modules/x/y.js", "12345");
    s.write("Fotos/site/.venv/pyvenv.cfg", "1");
    s.write("Fotos/outra/venv/nota.txt", "1");
    let o = s.fetch(&["Fotos"], Options { skip_packages: true, ..s.options() });
    let asked = until(&o, "perguntar", |s| s.stage == Stage::AskPackages);
    assert_eq!((asked.packages.count, asked.packages.files, asked.packages.bytes), (2, 2, 6));
    o.answer_packages(PackageChoice::Skip);
    finish(&o);
    let to = s.root.join("dest/Fotos");
    assert!(to.join("site/index.js").exists() && to.join("outra/venv/nota.txt").exists());
    assert!(!to.join("site/node_modules").exists() && !to.join("site/.venv").exists());
}

#[test]
fn a_lost_connection_pauses_and_continues() {
    let mut s = Scene::new("lost", None);
    let big = noise(120 << 20);
    s.write("Fotos/big.bin", &big);
    let port = s.service.port().unwrap();
    // O servidor volta na mesma porta.
    s.service = Service::on_port(port);
    s.service.apply(&s.config).unwrap();
    let o = s.fetch(&["Fotos/big.bin"], s.options());
    until(&o, "começar", |s| s.copy.bytes_done > 1 << 20);
    o.pause(true);
    s.service.apply(&Config::default()).unwrap();
    let before = o.status().copy.bytes_done;
    assert!(before < big.len() as u64, "terminou antes de cair");
    o.pause(false);
    let stopped = until(&o, "avisar", |s| s.copy.notice.is_some());
    assert!(stopped.copy.notice.unwrap().contains("sala.becopy"));
    s.service.apply(&s.config).unwrap();
    o.pause(false);
    let end = finish(&o);
    assert_eq!((end.copy.files_done, end.copy.files_failed), (1, 0), "{:?}", o.issues(0));
    assert!(fs::read(s.root.join("dest/big.bin")).unwrap() == big);
    no_temporaries(&s.root.join("dest"));
}

#[test]
fn cancelling_leaves_nothing_half_done() {
    let s = Scene::new("cancel", None);
    s.write("Fotos/big.bin", noise(120 << 20));
    let o = s.fetch(&["Fotos/big.bin"], s.options());
    until(&o, "começar", |s| s.copy.bytes_done > 1 << 20);
    o.cancel();
    assert!(finish(&o).copy.cancelled);
    assert_eq!(fs::read_dir(s.root.join("dest")).unwrap().count(), 0);
}

#[test]
fn missing_items_can_be_retried() {
    let s = Scene::new("retry", None);
    let mut o = s.fetch(&["Fotos/ausente.txt"], s.options());
    assert_eq!(finish(&o).copy.files_failed, 1);
    assert!(!o.can_retry());
    assert_eq!(o.issues(0)[0].kind, Kind::Error);
    // Some entre a leitura e a cópia: a pergunta segura a operação no meio.
    s.write("Fotos/a.txt", "a");
    s.write("dest/a.txt", "antigo");
    o = s.fetch(&["Fotos/a.txt"], s.options());
    until(&o, "perguntar", |s| s.stage == Stage::AskConflicts);
    fs::remove_file(s.root.join("Fotos/a.txt")).unwrap();
    o.answer_conflicts(Policy::Overwrite);
    assert_eq!(finish(&o).copy.files_failed, 1);
    assert_eq!(fs::read_to_string(s.root.join("dest/a.txt")).unwrap(), "antigo");
    s.write("Fotos/a.txt", "novo");
    assert!(o.retry());
    assert_eq!(finish(&o).copy.files_done, 1);
    assert_eq!(fs::read_to_string(s.root.join("dest/a.txt")).unwrap(), "novo");
}
