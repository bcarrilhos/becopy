//! BeCopy pela linha de comando.

mod cli;

use becopy::{Issue, Job, Kind, Plan, Snapshot, packages, platform};
use cli::{Clean, Command, Copy};
use std::io::{IsTerminal, Write, stderr, stdout};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

const FAILED: u8 = 1;
const USAGE: u8 = 2;

fn main() -> ExitCode {
    let command = match cli::parse(std::env::args_os().skip(1)) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}\n\nUse becopy --help para ver as opções.");
            return ExitCode::from(USAGE);
        }
    };
    platform::catch_interrupt();
    let ok = match command {
        Command::Help => {
            print!("{}", cli::HELP);
            true
        }
        Command::Version => {
            println!("becopy {}", env!("CARGO_PKG_VERSION"));
            true
        }
        Command::Copy(c) => copy(c),
        Command::Clean(c) => clean(&c),
    };
    if ok { ExitCode::SUCCESS } else { ExitCode::from(FAILED) }
}

/// Repassa o Ctrl+C para `cancel` enquanto `f` roda.
fn cancellable<T>(f: impl FnOnce(&AtomicBool) -> T) -> T {
    let (cancel, over) = (AtomicBool::new(false), AtomicBool::new(false));
    std::thread::scope(|s| {
        s.spawn(|| {
            while !over.load(Relaxed) {
                cancel.fetch_or(platform::interrupted(), Relaxed);
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let r = f(&cancel);
        over.store(true, Relaxed);
        r
    })
}

fn copy(c: Copy) -> bool {
    let moving = c.options.move_files;
    let verify = c.options.verify || moving;
    let plan = match cancellable(|cancel| Plan::scan(c.options, cancel)) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Destino inválido: {e}");
            return false;
        }
    };
    if platform::interrupted() {
        eprintln!("Cancelado. Nada foi alterado.");
        return false;
    }
    if let Some(n) = plan.missing_space().filter(|_| !c.ignore_space) {
        eprintln!(
            "Faltam {} no destino. Nada foi alterado.\nLibere espaço ou use --ignore-space para tentar assim mesmo.",
            cli::bytes(n)
        );
        return false;
    }
    let (from, to) = plan.disks();
    println!(
        "{} {}, {}  ({} para {})",
        if moving { "Movendo" } else { "Copiando" },
        cli::plural(plan.file_count() as u64, "arquivo", "arquivos"),
        cli::bytes(plan.byte_count()),
        cli::disk(from),
        cli::disk(to)
    );
    if plan.conflict_count() > 0 {
        println!("{} no destino", cli::plural(plan.conflict_count() as u64, "já existe", "já existem"));
    }

    let mut job = Job::start(plan);
    let screen = stdout().is_terminal();
    let mut notice = None;
    let mut peak = 0;
    for tick in 0u32.. {
        if job.finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        let s = job.snapshot();
        peak = peak.max(s.threads);
        // Não há a quem perguntar: disco cheio ou desconectado encerra com erro.
        if s.notice.is_some() || platform::interrupted() {
            notice = s.notice.or(Some("Interrompido.".into()));
            job.cancel();
            break;
        }
        if screen && tick % 10 == 0 {
            print!("\r{}\x1b[K", cli::progress(&s, verify));
            let _ = stdout().flush();
        }
    }
    job.wait();
    let s = job.snapshot();
    let idle = s.files_done == 0 && s.files_failed == 0 && !s.cancelled;
    if screen && !idle {
        let last = cli::progress(&s, verify);
        println!("\r{last}\x1b[K");
    } else if screen {
        print!("\r\x1b[K"); // tudo já estava no destino
    }
    print_issues(&job.issues(), c.details);
    print_summary(&s, moving, verify, peak);
    if let Some(n) = &notice {
        let _ = writeln!(stderr(), "{n} O que já foi concluído ficou no destino.");
    }
    s.files_failed == 0 && !s.cancelled && notice.is_none()
}

fn print_issues(issues: &[Issue], details: bool) {
    for i in issues {
        let mark = match i.kind {
            Kind::Error => "falha",
            Kind::Warning => "aviso",
            Kind::Excluded | Kind::Duplicate if !details => continue,
            Kind::Excluded => "de fora",
            Kind::Duplicate => "repetido",
        };
        println!("  [{mark}] {}\n      {}", i.path.display(), i.msg);
    }
}
fn print_summary(s: &Snapshot, moving: bool, verify: bool, peak: usize) {
    let done = if moving { ("movido", "movidos") } else { ("copiado", "copiados") };
    let mut parts = vec![cli::plural(s.files_done, done.0, done.1)];
    let mut add = |n: u64, one: &str, many: &str| {
        if n > 0 {
            parts.push(cli::plural(n, one, many));
        }
    };
    add(s.files_skipped, "pulado", "pulados");
    add(s.files_failed, "falha", "falhas");
    add(s.excluded, "deixado de fora", "deixados de fora");
    add(s.packages_purged, "pacote excluído da origem", "pacotes excluídos da origem");
    println!("{}", parts.join(", "));
    if s.bytes_done == 0 {
        return;
    }
    if s.dup_files > 0 {
        let n = cli::plural(s.dup_files, "repetido", "repetidos");
        println!("{n}, {} poupados", cli::bytes(s.dup_bytes));
    }
    let check = if verify && s.files_failed == 0 && !s.cancelled { ", conferido" } else { "" };
    println!(
        "{} em {}{check}, até {}",
        cli::bytes(s.bytes_done),
        cli::duration(s.seconds),
        cli::plural(peak as u64, "thread", "threads")
    );
}

/// Lista os pacotes de cada pasta. Só exclui com --confirm.
fn clean(c: &Clean) -> bool {
    let mut found = Vec::new();
    for root in &c.roots {
        if !root.is_dir() {
            eprintln!("Não é uma pasta: {}", root.display());
            return false;
        }
        found.extend(cancellable(|cancel| packages::find(root, c.builds, cancel)));
    }
    if platform::interrupted() {
        eprintln!("Interrompido. Nada foi alterado.");
        return false;
    }
    for p in &found {
        println!("{:>9}  {}", cli::bytes(p.bytes), p.path.display());
    }
    let count = cli::plural(found.len() as u64, "pasta de pacotes", "pastas de pacotes");
    let total = cli::bytes(found.iter().map(|p| p.bytes).sum());
    println!("{count}, {total}");
    if found.is_empty() {
        return true;
    }
    if !c.confirmed {
        println!("Nada foi excluído. Para excluir de vez, sem Lixeira, repita com --confirm.");
        return true;
    }
    let removed = AtomicU64::new(0);
    let kept = cancellable(|cancel| {
        found.iter().filter(|p| !packages::remove(&p.path, cancel, &removed)).collect::<Vec<_>>()
    });
    for p in &kept {
        println!("  [aviso] {}\n      Não saiu inteira: arquivo em uso ou sem permissão", p.path.display());
    }
    println!("{}", cli::plural(removed.load(Relaxed), "arquivo excluído", "arquivos excluídos"));
    kept.is_empty()
}
