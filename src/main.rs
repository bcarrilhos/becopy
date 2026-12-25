//! BeCopy pela linha de comando.

mod cli;
mod network;

use becopy::disks::{self, Catalog, Connected};
use becopy::{
    Found, Group, Issue, Kind, Plan, Progress, Snapshot, after, checksum, erase, packages, platform,
};
use cli::{Checksum, Clean, Command, Copy, Disks, Erase};
use std::io::{IsTerminal, Write, stderr, stdout};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

const FAILED: u8 = 1;
const USAGE: u8 = 2;

fn main() -> ExitCode {
    if platform::run_helper() {
        return ExitCode::SUCCESS;
    }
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
        Command::Disks(d) => show_disks(&d),
        Command::Network(n) => network::run(n),
        Command::Checksum(c) => make_checksums(&c),
        Command::Check(files) => check(&files),
        Command::Erase(e) => erase_all(&e),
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

fn copy(mut c: Copy) -> bool {
    if let Some(path) = Catalog::default_path() {
        c.options.test_disks = Catalog::load(&path).is_ok_and(|k| k.auto_test);
        c.options.known_disks = Some(path);
    }
    let moving = c.options.move_files;
    let verify = c.options.verify || moving;
    let options = c.options.clone();
    let plans = match cancellable(|cancel| Plan::scan_all(c.options, cancel, &Found::default())) {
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
    if let Some((dest, n)) = Plan::missing_space_for(&plans).filter(|_| !c.ignore_space) {
        let place = if plans.len() > 1 { format!("em {}", dest.display()) } else { "no destino".into() };
        eprintln!(
            "Faltam {} {place}. Nada foi alterado.\nLibere espaço ou use --ignore-space para tentar assim mesmo.",
            cli::bytes(n)
        );
        return false;
    }
    let plan = &plans[0];
    let (from, to) = plan.disks();
    println!(
        "{} {}, {}  ({} para {})",
        if moving { "Movendo" } else { "Copiando" },
        cli::plural(plan.file_count() as u64, "arquivo", "arquivos"),
        cli::bytes(plan.byte_count()),
        cli::disk(from),
        cli::disk(to)
    );
    for d in &plan.tested {
        if let (Some(i), Some(s)) = (&d.identity, &d.speed) {
            println!("Disco testado: {}, {}", i.name, cli::speed(s));
        }
    }
    if plans.len() > 1 {
        println!("{} destinos ao mesmo tempo", plans.len());
    }
    let conflicts: usize = plans.iter().map(|p| p.conflict_count()).sum();
    if conflicts > 0 {
        println!("{} no destino", cli::plural(conflicts as u64, "já existe", "já existem"));
    }

    let job = Group::start(plans);
    let screen = stdout().is_terminal();
    let mut notice = None;
    let mut peak = 0;
    let (mut waiting, mut unlocking) = (false, false);
    for tick in 0u32.. {
        if job.finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        let s = job.snapshot();
        peak = peak.max(s.threads);
        let tell = |now: bool, before: &mut bool, msg: &str| {
            if now && !*before {
                eprintln!("{}{msg}", if screen { "\r\x1b[K" } else { "" });
            }
            *before = now;
        };
        let wait = s.reconnecting && !c.no_wait;
        tell(wait, &mut waiting, "O disco ou a rede parou de responder. Esperando voltar (Ctrl+C cancela).");
        let msg = "Há arquivos em uso. O Windows pode pedir permissão de administrador para copiá-los.";
        tell(s.unlocking > 0, &mut unlocking, msg);
        // Não há a quem perguntar: disco cheio encerra com erro.
        if (s.notice.is_some() && !wait) || platform::interrupted() {
            notice = s.notice.or(Some("Interrompido.".into()));
            if s.reconnecting {
                notice = Some("O disco ou a rede parou de responder.".into());
            }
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
    let script = notice.is_some() || run_after(&options, &s);
    s.files_failed == 0 && !s.cancelled && notice.is_none() && script
}
/// Roda o comando do fim e espera. `false` se ele falhou.
fn run_after(options: &becopy::Options, s: &Snapshot) -> bool {
    let why = match after::start(options, s, false) {
        None => return true,
        Some(r) => match r.and_then(|mut c| c.wait()) {
            Ok(status) if status.success() => return true,
            Ok(status) => format!("terminou com erro ({status})"),
            Err(e) => format!("não pôde ser iniciado: {e}"),
        },
    };
    eprintln!("O comando do fim {why}");
    false
}

/// Acompanha um trabalho que não é cópia, com a barra de andamento, até `f` voltar.
fn follow<T: Send>(f: impl FnOnce(&Progress) -> T + Send) -> (T, Progress) {
    let p = Progress::default();
    let screen = stdout().is_terminal();
    let result = std::thread::scope(|s| {
        let work = s.spawn(|| f(&p));
        while !work.is_finished() {
            std::thread::sleep(Duration::from_millis(20));
            if platform::interrupted() {
                p.cancel();
            }
            if screen {
                let (done, total) = (p.bytes_done.load(Relaxed), p.bytes_total.load(Relaxed));
                let s = Snapshot {
                    bytes_done: done,
                    bytes_total: total,
                    work_done: done,
                    work_total: total,
                    ..Default::default()
                };
                print!("\r{}\x1b[K", cli::progress(&s, false));
                let _ = stdout().flush();
            }
        }
        work.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
    });
    if screen {
        print!("\r\x1b[K");
    }
    print_issues(&p.issues(), true);
    (result, p)
}
/// Encerra um trabalho: resumo e se deu certo.
fn conclude(p: &Progress, one: &str, many: &str) -> bool {
    let failed = p.files_failed.load(Relaxed);
    let mut line = cli::plural(p.files_done.load(Relaxed), one, many);
    if failed > 0 {
        line += &format!(", {}", cli::plural(failed, "falha", "falhas"));
    }
    println!("{line}, {}", cli::bytes(p.bytes_done.load(Relaxed)));
    if p.cancelled() {
        eprintln!("Interrompido.");
    }
    failed == 0 && !p.cancelled()
}
fn make_checksums(c: &Checksum) -> bool {
    let (made, p) = follow(|p| checksum::create(&c.roots, c.output.as_deref(), c.algorithm, p));
    match made {
        Ok(Some(path)) => println!("Gravado em {}", path.display()),
        Ok(None) if p.cancelled() => {}
        Ok(None) => println!("Não há arquivos para ler."),
        Err(e) => {
            eprintln!("Não foi possível gravar os checksums: {e}");
            return false;
        }
    }
    conclude(&p, "arquivo lido", "arquivos lidos")
}
fn check(files: &[std::path::PathBuf]) -> bool {
    let mut ok = true;
    for f in files {
        let (result, p) = follow(|p| checksum::check(f, p));
        if let Err(e) = result {
            eprintln!("Não foi possível conferir {}: {e}", f.display());
            ok = false;
            continue;
        }
        ok &= conclude(&p, "arquivo confere", "arquivos conferem");
        if p.cancelled() {
            return false;
        }
    }
    ok
}
/// Exclusão segura. Só exclui com --confirm.
fn erase_all(e: &Erase) -> bool {
    let (found, p) = follow(|p| erase::list(&e.roots, p));
    if p.cancelled() || p.files_failed.load(Relaxed) > 0 {
        eprintln!("Nada foi excluído.");
        return false;
    }
    for f in &found {
        println!("  {}", f.display());
    }
    let files = cli::plural(p.files_total.load(Relaxed), "arquivo", "arquivos");
    println!("{files}, {}", cli::bytes(p.bytes_total.load(Relaxed)));
    if !e.confirmed {
        println!("Nada foi excluído. Para sobrescrever e excluir, sem volta, repita com --confirm.");
        return true;
    }
    let (_, p) = follow(|p| {
        let roots = erase::list(&found, p);
        erase::run(&roots, e.passes, p);
    });
    conclude(&p, "arquivo excluído", "arquivos excluídos")
}

fn print_issues(issues: &[Issue], details: bool) {
    for i in issues {
        let mark = match i.kind {
            Kind::Error => "falha",
            Kind::Warning => "aviso",
            Kind::Excluded | Kind::Duplicate if !details => continue,
            Kind::Excluded => "de fora",
            Kind::Duplicate => "repetido",
            Kind::Info => "nota",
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

/// Mostra os discos e, se pedido, testa agora, esquece as medidas ou muda o teste automático.
fn show_disks(d: &Disks) -> bool {
    let Some(path) = Catalog::default_path() else {
        eprintln!("Não achei a pasta do usuário para guardar as medidas.");
        return false;
    };
    let mut found: Vec<Connected> = Vec::new();
    if d.paths.is_empty() {
        found = disks::connected();
    }
    for p in &d.paths {
        let info = match p.canonicalize() {
            Ok(p) => platform::disk_info(&p),
            Err(e) => {
                eprintln!("Não foi possível abrir {}: {e}", p.display());
                return false;
            }
        };
        let Some(i) = &info.identity else {
            eprintln!("Não dá para reconhecer o disco de {}. Rede não é testada.", p.display());
            return false;
        };
        let volumes = vec![i.root.clone()];
        found.push(Connected { info, volumes });
    }
    let key = |f: &Connected| f.info.identity.as_ref().map(|i| i.key.clone());
    let chosen: Vec<String> = found.iter().filter_map(key).collect();
    let mut ok = true;
    let change = |c: &mut Catalog| {
        c.auto_test = d.auto_test.unwrap_or(c.auto_test);
        if d.forget {
            c.disks.retain(|k| !d.paths.is_empty() && !chosen.contains(&k.key));
        }
    };
    let mut saved = Ok(());
    if d.forget || d.auto_test.is_some() {
        saved = Catalog::update(&path, change);
    }
    if d.test {
        saved = saved.and_then(|()| test_disks(&found, &path, &mut ok));
    }
    if let Err(e) = saved {
        eprintln!("Não foi possível guardar em {}: {e}", path.display());
        return false;
    }
    if platform::interrupted() {
        eprintln!("Interrompido.");
        return false;
    }
    let catalog = Catalog::load(&path).unwrap_or_default();
    for f in &found {
        let name = f.info.identity.as_ref().map_or("", |i| &i.name);
        let volumes: Vec<String> = f.volumes.iter().map(|v| v.display().to_string()).collect();
        println!("{name} ({})  {}", cli::disk(f.info.kind), volumes.join(" "));
        match catalog.get(&f.info) {
            Some(k) => println!("    {}, testado {}", cli::speed(&k.speed), cli::age(k.tested)),
            None => println!("    ainda não testado"),
        }
    }
    if found.is_empty() {
        println!("Nenhum disco que possa ser testado.");
    }
    println!("Teste automático de discos novos: {}", if catalog.auto_test { "ligado" } else { "desligado" });
    ok
}
/// Testa um disco por vez, para um não atrapalhar a medida do outro.
fn test_disks(found: &[Connected], path: &std::path::Path, ok: &mut bool) -> std::io::Result<()> {
    for f in found {
        let name = f.info.identity.as_ref().map_or("", |i| &i.name);
        eprintln!("Testando {name}...");
        match cancellable(|cancel| becopy::measure(&f.volumes, cancel)) {
            Some(speed) => Catalog::update(path, |c| c.put(&f.info, speed))?,
            None if platform::interrupted() => return Ok(()),
            None => {
                *ok = false;
                eprintln!(
                    "  Não deu para testar: é preciso achar uns 256 MB em arquivos legíveis neste disco."
                );
            }
        }
    }
    Ok(())
}
