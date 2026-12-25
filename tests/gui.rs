//! Abre a janela de verdade e copia por ela. Só no Windows.
#![cfg(windows)]

use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, IsWindowVisible};

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(30), "não aconteceu: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}
fn visible(class: &str) -> bool {
    let class: Vec<u16> = class.encode_utf16().chain([0]).collect();
    // SAFETY: texto terminado em zero.
    unsafe {
        let h = FindWindowW(class.as_ptr(), std::ptr::null());
        !h.is_null() && IsWindowVisible(h) != 0
    }
}

#[test]
fn opens_copies_asks_and_quits() {
    let root = std::env::temp_dir().join(format!("becopy-gui-{}", std::process::id()));
    let gui = |args: &[&str], paths: &[&Path]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_becopy-gui"));
        c.env("LOCALAPPDATA", &root).args(args).args(paths);
        c
    };
    let (src, out) = (root.join("src"), root.join("out"));
    std::fs::create_dir_all(src.join("node_modules")).unwrap();
    std::fs::write(src.join("a.txt"), "a").unwrap();
    std::fs::write(src.join("node_modules/b.js"), "b").unwrap();

    let mut first = gui(&[], &[]).spawn().unwrap();
    wait_for("abrir a janela principal", || visible("becopy-main"));

    // A segunda instância só repassa o pedido.
    assert!(gui(&["--copy"], &[&out, &src.join("a.txt")]).status().unwrap().success());
    wait_for("copiar", || out.join("a.txt").exists());
    wait_for("guardar no histórico", || {
        let text = std::fs::read_to_string(root.join("becopy/history.tsv")).unwrap_or_default();
        text.contains("\tcopy\tdone\t1\t")
    });
    // Com pacotes, a janela pergunta antes de tocar no destino.
    assert!(gui(&["--copy"], &[&out, &src]).status().unwrap().success());
    wait_for("perguntar sobre os pacotes", || visible("becopy-copy"));
    assert!(!out.join("src").exists());
    // Com uma operação aberta, `--quit` recusa.
    assert_eq!(gui(&["--quit"], &[]).status().unwrap().code(), Some(2));

    // Sem a pessoa ligar, nada fica aberto para a rede. A configuração só vale na próxima vez.
    let network = || TcpStream::connect(("127.0.0.1", becopy::net::PORT)).is_ok();
    assert!(!network());
    let config = format!("serving\ton\nfolder\t{}\n", src.display());
    std::fs::write(root.join("becopy/network.tsv"), config).unwrap();

    first.kill().unwrap();
    first.wait().unwrap();
    let mut second = gui(&["--startup"], &[]).spawn().unwrap();
    wait_for("compartilhar o que foi ligado", network);
    wait_for("encerrar", || {
        let _ = gui(&["--quit"], &[]).status();
        second.try_wait().unwrap().is_some_and(|s| s.success())
    });
    let _ = std::fs::remove_dir_all(&root);
}
