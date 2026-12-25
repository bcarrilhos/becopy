//! `becopy network`: ver, copiar e compartilhar pela rede local.

use crate::cli::{self, Copy, Network, Serve};
use crate::{print_issues, print_summary};
use becopy::net::client::{Connection, Host, Remote, split_address};
use becopy::net::config::{Config, PASSWORD_MIN, Secret};
use becopy::net::server::Service;
use becopy::net::{NetError, Source, computer_name, discovery};
use becopy::operation::{Operation, Request, Stage};
use becopy::platform;
use std::io::{IsTerminal, Write, stdout};
use std::sync::Arc;
use std::time::Duration;

pub fn run(n: Network) -> bool {
    let result = match n {
        Network::Search => search(),
        Network::List(address) => list(&address),
        Network::Get(c) => get(c),
        Network::Serve(s) => serve(s),
    };
    result.unwrap_or_else(|msg| {
        eprintln!("{msg}");
        false
    })
}

/// Texto que veio de outro computador, sem os caracteres que mexeriam no terminal.
fn clean(t: &str) -> String {
    t.replace(char::is_control, "?")
}

fn search() -> Result<bool, String> {
    let found = discovery::search().map_err(|e| format!("Não foi possível procurar na rede: {e}"))?;
    for c in &found {
        let state = match (c.sharing, c.password) {
            (false, _) => "sem compartilhar",
            (_, true) => "com senha",
            _ => "aberto",
        };
        println!("{:<30} {:<22} {state}", c.name, c.address.ip());
    }
    if found.is_empty() {
        println!("Nenhum computador com BeCopy visível nesta rede.");
    }
    Ok(true)
}

fn ask_password(text: &str) -> Result<String, String> {
    if let Ok(p) = std::env::var("BECOPY_PASSWORD") {
        return Ok(p);
    }
    eprint!("{text}: ");
    let line = platform::read_hidden_line().map_err(|e| e.to_string());
    eprintln!();
    line
}
/// Conecta, perguntando a senha se for preciso.
fn open(host: &str) -> Result<(Arc<Remote>, Connection), String> {
    let host: Host = discovery::resolve(host).map_err(|e| e.message())?;
    let mut remote = Remote::new(host.clone(), None);
    let mut c = remote.connect();
    if matches!(c, Err(NetError::PasswordNeeded)) {
        let password = ask_password(&format!("Senha de {}", host.name))?;
        remote = Remote::new(host, Some(password));
        c = remote.connect();
    }
    Ok((Arc::new(remote), c.map_err(|e| e.message())?))
}

fn list(address: &str) -> Result<bool, String> {
    let (host, path) = split_address(address);
    let (_, mut c) = open(&host)?;
    let l = c.list(&path).map_err(|e| e.message())?;
    for i in &l.items {
        let size = if i.dir { "pasta".into() } else { cli::bytes(i.size) };
        println!("{size:>9}  {}", clean(&i.name));
    }
    if l.items.is_empty() {
        println!("Nada aqui.");
    }
    if l.omitted > 0 {
        println!("{} de fora", cli::plural(l.omitted.into(), "item indisponível", "itens indisponíveis"));
    }
    Ok(true)
}

fn get(c: Copy) -> Result<bool, String> {
    let mut hosts = Vec::new();
    let mut paths = Vec::new();
    for s in &c.options.sources {
        let (host, path) = split_address(&s.to_string_lossy());
        if path.is_empty() {
            return Err(format!("Diga o que copiar de {host}, como: {host}/Fotos"));
        }
        hosts.push(host);
        paths.push(path);
    }
    if hosts.iter().any(|h| !h.eq_ignore_ascii_case(&hosts[0])) {
        return Err("Copie de um computador por vez.".into());
    }
    let (remote, _) = open(&hosts[0])?;
    let verify = c.options.verify;
    let policy = c.options.policy;
    let from = Source { remote, paths };
    let o = Operation::start(Request::Fetch { from, options: c.options, ask_packages: false });
    let screen = stdout().is_terminal();
    let (mut notice, mut peak, mut allowed) = (None, 0, !c.ignore_space);
    for tick in 0u32.. {
        if o.finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        let s = o.status();
        peak = peak.max(s.copy.threads);
        if s.stage == Stage::AskConflicts {
            o.answer_conflicts(policy);
        }
        if platform::interrupted() {
            notice = Some("Interrompido.".into());
            o.cancel();
            break;
        }
        if s.copy.notice.is_some() {
            // O primeiro aviso, antes de qualquer byte, é a falta de espaço.
            if !allowed && s.copy.bytes_done == 0 {
                allowed = true;
                o.pause(false);
                continue;
            }
            notice = s.copy.notice;
            o.cancel();
            break;
        }
        if screen && s.stage == Stage::Copying && tick % 10 == 0 {
            print!("\r{}\x1b[K", cli::progress(&s.copy, verify));
            let _ = stdout().flush();
        }
    }
    while !o.finished() {
        std::thread::sleep(Duration::from_millis(20));
    }
    if screen {
        print!("\r\x1b[K");
    }
    let s = o.status().copy;
    print_issues(&o.issues(0), c.details);
    print_summary(&s, false, verify, peak);
    if let Some(n) = &notice {
        eprintln!("{n} O que já foi concluído ficou no destino.");
    }
    Ok(s.files_failed == 0 && !s.cancelled && notice.is_none())
}

/// Compartilha até o Ctrl+C. Não muda o que a janela tem configurado.
fn serve(s: Serve) -> Result<bool, String> {
    let mut config = Config { visible: !s.hidden, serving: true, ..Default::default() };
    for f in s.folders {
        let real = f.canonicalize().ok().filter(|r| r.is_dir());
        config.add_folder(real.ok_or_else(|| format!("Não é uma pasta: {}", f.display()))?);
    }
    if s.password {
        let password = ask_password("Senha para quem for entrar")?;
        if password.chars().count() < PASSWORD_MIN {
            return Err(format!("A senha precisa ter pelo menos {PASSWORD_MIN} caracteres."));
        }
        config.secret = Some(Secret::new(&password).map_err(|e| e.to_string())?);
    }
    let mut service = Service::default();
    service.apply(&config)?;
    println!("Compartilhando como {}, só para leitura. Ctrl+C encerra.", computer_name());
    for (name, folder) in config.shares() {
        println!("  {name}  ({})", folder.display());
    }
    if config.secret.is_none() {
        println!("Sem senha: qualquer computador nesta rede pode copiar destas pastas.");
    }
    while !platform::interrupted() {
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("{} enviados", cli::bytes(service.sent()));
    Ok(true)
}
