//! Opções da linha de comando e formatação dos textos.

use becopy::checksum::Algorithm;
pub use becopy::text::{bytes, disk, plural};
use becopy::{Dedup, Options, Policy, Profile, Snapshot, Speed, erase};
use std::ffi::OsString;
use std::path::PathBuf;

pub const HELP: &str = "\
BeCopy: copia e move arquivos com várias threads

Uso:
  becopy ORIGEM [ORIGEM...] DESTINO [opções]
  becopy clean PASTA [PASTA...] [--builds] [--confirm]
  becopy disks [PASTA...] [--test] [--forget] [--auto-test=on|off]
  becopy network                          computadores com BeCopy na rede
  becopy network list NOME.becopy[/PASTA]
  becopy network get NOME.becopy/ITEM [NOME.becopy/ITEM...] DESTINO [opções]
  becopy network serve PASTA [PASTA...] [--password] [--hidden]
  becopy checksum ITEM [ITEM...] [--algorithm=NOME] [--output=ARQUIVO]
  becopy check ARQUIVO [ARQUIVO...]
  becopy erase ITEM [ITEM...] [--passes=N] [--confirm]

DESTINO é a pasta que recebe os itens. Ela é criada se não existir.

Opções:
  --move                move em vez de copiar; confere antes de apagar a origem
  --verify              relê o destino e compara com a origem
  --existing=MODO       o que fazer com arquivos que já existem no destino:
                          different  substitui se tamanho ou data mudou (padrão)
                          skip       mantém o que está lá
                          overwrite  substitui sempre
                          newer      substitui só se a origem for mais nova
                          both       mantém os dois
  --duplicates=MODO     arquivos de mesmo conteúdo: copy (padrão), link ou skip
  --skip-packages       deixa de fora node_modules, .venv, vendor e afins
  --skip-builds         deixa de fora target, bin/obj, dist, .next e afins
  --skip-installers     deixa de fora .msi, .deb, setup.exe e afins
  --exclude=PADRÃO      nome ou curinga; pode repetir (ex.: --exclude=*.iso)
  --purge-packages      ao mover, apaga da origem os pacotes deixados de fora
                        (definitivo, sem Lixeira)
  --also=PASTA          outro destino para os mesmos itens, ao mesmo tempo; pode
                        repetir. Com --move, só move depois de copiar para todos
  --folders-only        cria só a estrutura de pastas, sem os arquivos
  --permissions         copia as permissões (ACL e, como administrador, o dono)
  --locked-files        no Windows, copia também arquivos em uso por outro
                        programa; pede permissão de administrador se precisar
  --checksum[=NOME]     grava no destino os hashes do que foi copiado: md5, sha1,
                        sha256 (padrão) ou sha512
  --after=COMANDO       roda um comando no fim; o resultado vai nas variáveis
                        BECOPY_STATUS (ok ou failed), BECOPY_DEST, BECOPY_SOURCE,
                        BECOPY_COPIED, BECOPY_SKIPPED, BECOPY_FAILED e BECOPY_BYTES
  --no-wait             encerra se um disco ou a rede cair, em vez de esperar voltar
  --profile=PERFIL      light, auto (padrão) ou max
  --threads=N           fixa o número de threads
  --ignore-space        começa mesmo que pareça faltar espaço no destino
  --details             lista o que ficou de fora e os repetidos
  --                    daqui em diante, tudo é caminho
  --help, --version

becopy clean lista as pastas de pacotes e o tamanho de cada uma. Só exclui com
--confirm. Com --builds, inclui as saídas de compilação.

becopy disks mostra os discos da máquina e a velocidade dos que já conhece. Com
uma PASTA, mostra só o disco dela.
  --test                testa agora; só lê arquivos, não grava nada nos discos
  --forget              esquece as medidas guardadas
  --auto-test=on|off    testar discos novos em segundo plano ao copiar (padrão: on)

becopy network copia de outros computadores na rede local. No lugar do nome, aceita
o endereço IP. A senha vem de BECOPY_PASSWORD ou é perguntada.
  get                   aceita as opções acima, menos --move e --duplicates
  serve                 compartilha as pastas, só para leitura, até o Ctrl+C
    --password          exige uma senha; sem ela, qualquer um na rede pode copiar
    --hidden            não aparece na lista; só entra quem souber o endereço

becopy checksum grava os hashes ao lado do primeiro ITEM, no formato do sha256sum.
--algorithm aceita md5, sha1, sha256 (padrão) e sha512. becopy check confere os
arquivos listados, gerados aqui ou por outro programa.

becopy erase grava dados aleatórios por cima dos arquivos e exclui, sem Lixeira.
Só faz isso com --confirm; sem ele, mostra o que seria excluído. --passes=N repete
a gravação (1 a 7, padrão 1). Em SSD e pendrive, o próprio disco pode guardar
cópias antigas que nenhum programa alcança.

Código de saída: 0 deu tudo certo, 1 houve falhas, 2 uso incorreto
";

#[derive(Debug)]
pub enum Command {
    Help,
    Version,
    Copy(Copy),
    Clean(Clean),
    Disks(Disks),
    Network(Network),
    Checksum(Checksum),
    Check(Vec<PathBuf>),
    Erase(Erase),
}
#[derive(Debug)]
pub enum Network {
    Search,
    List(String),
    /// As origens de `options` são endereços como "sala.becopy/Fotos".
    Get(Copy),
    Serve(Serve),
}
#[derive(Debug, Default)]
pub struct Serve {
    pub folders: Vec<PathBuf>,
    pub password: bool,
    pub hidden: bool,
}
#[derive(Debug, Default)]
pub struct Checksum {
    pub roots: Vec<PathBuf>,
    pub algorithm: Algorithm,
    pub output: Option<PathBuf>,
}
#[derive(Debug, Default)]
pub struct Erase {
    pub roots: Vec<PathBuf>,
    pub passes: u32,
    pub confirmed: bool,
}
#[derive(Debug, Default)]
pub struct Copy {
    pub options: Options,
    pub ignore_space: bool,
    /// Encerra se um disco sumir, em vez de esperar.
    pub no_wait: bool,
    pub details: bool,
}
#[derive(Debug, Default)]
pub struct Clean {
    pub roots: Vec<PathBuf>,
    pub builds: bool,
    pub confirmed: bool,
}

#[derive(Debug, Default)]
pub struct Disks {
    /// Vazio = todos os discos da máquina.
    pub paths: Vec<PathBuf>,
    pub test: bool,
    pub forget: bool,
    pub auto_test: Option<bool>,
}

/// Valor de uma opção que é um caminho, sem perder caracteres fora do UTF-8.
fn path_value(arg: &OsString, name: &str) -> Option<PathBuf> {
    let bytes = arg.as_encoded_bytes().get(name.len() + 1..).filter(|b| !b.is_empty())?;
    // SAFETY: o corte vem logo depois de um `=`, que é ASCII.
    Some(unsafe { OsString::from_encoded_bytes_unchecked(bytes.into()) }.into())
}

pub fn parse(args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let mut args = args.peekable();
    if args.next_if(|a| a == "network").is_some() {
        return parse_network(&mut args).map(Command::Network);
    }
    if args.next_if(|a| a == "checksum").is_some() {
        return parse_checksum(args);
    }
    if args.next_if(|a| a == "check").is_some() {
        let (paths, help) = parse_simple(args, |_, _, _| false)?;
        return match (help, paths.is_empty()) {
            (true, _) => Ok(Command::Help),
            (_, true) => Err("Diga qual arquivo de checksum conferir.".into()),
            _ => Ok(Command::Check(paths)),
        };
    }
    if args.next_if(|a| a == "erase").is_some() {
        return parse_erase(args);
    }
    let cleaning = args.next_if(|a| a == "clean").is_some();
    let about_disks = !cleaning && args.next_if(|a| a == "disks").is_some();
    let mut disks = Disks::default();
    let mut paths: Vec<PathBuf> = Vec::new();
    let (mut copy, mut clean) = (Copy::default(), Clean::default());
    let mut only_paths = false;
    for arg in args {
        let text = arg.to_string_lossy().into_owned();
        if only_paths || !text.starts_with('-') || text == "-" {
            if arg.is_empty() {
                return Err("Um dos caminhos está vazio.".into());
            }
            paths.push(arg.into());
            continue;
        }
        let (name, value) = text.split_once('=').map_or((text.as_str(), None), |(n, v)| (n, Some(v)));
        let invalid = || format!("Opção inválida: {text}");
        let o = &mut copy.options;
        match (name, value) {
            ("--", None) => only_paths = true,
            ("--help" | "-h", None) => return Ok(Command::Help),
            ("--version" | "-V", None) => return Ok(Command::Version),
            ("--builds", None) if cleaning => clean.builds = true,
            ("--skip-builds", None) if !cleaning && !about_disks => o.skip_builds = true,
            ("--confirm", None) if cleaning => clean.confirmed = true,
            _ if cleaning => return Err(invalid()),
            ("--test", None) if about_disks => disks.test = true,
            ("--forget", None) if about_disks => disks.forget = true,
            ("--auto-test", Some("on")) if about_disks => disks.auto_test = Some(true),
            ("--auto-test", Some("off")) if about_disks => disks.auto_test = Some(false),
            _ if about_disks => return Err(invalid()),
            ("--move", None) => o.move_files = true,
            ("--verify", None) => o.verify = true,
            ("--skip-packages", None) => o.skip_packages = true,
            ("--skip-installers", None) => o.skip_installers = true,
            ("--purge-packages", None) => o.purge = true,
            ("--ignore-space", None) => copy.ignore_space = true,
            ("--details", None) => copy.details = true,
            ("--no-wait", None) => copy.no_wait = true,
            ("--also", Some(_)) => o.also.push(path_value(&arg, name).ok_or_else(invalid)?),
            ("--folders-only", None) => o.folders_only = true,
            ("--permissions", None) => o.permissions = true,
            ("--locked-files", None) => o.locked_files = true,
            ("--checksum", None) => o.checksum = Some(Algorithm::default()),
            ("--checksum", Some(v)) => o.checksum = Some(Algorithm::parse(v).ok_or_else(invalid)?),
            ("--after", Some(v)) if !v.trim().is_empty() => o.after = Some(v.into()),
            ("--exclude", Some(v)) if !v.is_empty() => o.exclude.push(v.into()),
            ("--threads", Some(v)) => {
                o.threads = Some(v.parse().ok().filter(|n| *n > 0).ok_or_else(invalid)?)
            }
            ("--existing", Some(v)) => {
                o.policy = match v {
                    "different" => Policy::Different,
                    "skip" => Policy::Skip,
                    "overwrite" => Policy::Overwrite,
                    "newer" => Policy::Newer,
                    "both" => Policy::KeepBoth,
                    _ => return Err(invalid()),
                }
            }
            ("--duplicates", Some(v)) => {
                o.dedup = match v {
                    "copy" => Dedup::Off,
                    "link" => Dedup::Link,
                    "skip" => Dedup::Skip,
                    _ => return Err(invalid()),
                }
            }
            ("--profile", Some(v)) => {
                o.profile = match v {
                    "light" => Profile::Light,
                    "auto" => Profile::Auto,
                    "max" => Profile::Max,
                    _ => return Err(invalid()),
                }
            }
            _ => return Err(invalid()),
        }
    }
    if cleaning {
        if paths.is_empty() {
            return Err("Diga qual pasta limpar.".into());
        }
        clean.roots = paths;
        return Ok(Command::Clean(clean));
    }
    if about_disks {
        disks.paths = paths;
        return Ok(Command::Disks(disks));
    }
    let o = &mut copy.options;
    if o.purge && !(o.move_files && (o.skip_packages || o.skip_builds)) {
        return Err("--purge-packages só vale com --move e --skip-packages ou --skip-builds.".into());
    }
    if o.folders_only && o.move_files {
        return Err("--folders-only não vale com --move: a origem ficaria sem os arquivos.".into());
    }
    match paths.pop() {
        None => return Ok(Command::Help),
        Some(_) if paths.is_empty() => return Err("Faltou o destino.".into()),
        Some(d) => o.dest = d,
    }
    o.sources = paths;
    Ok(Command::Copy(copy))
}

fn parse_network(mut args: &mut dyn Iterator<Item = OsString>) -> Result<Network, String> {
    let Some(what) = args.next() else { return Ok(Network::Search) };
    match &*what.to_string_lossy() {
        "list" => match (args.next().and_then(|a| a.into_string().ok()), args.next()) {
            (Some(a), None) if !a.is_empty() && !a.starts_with('-') => Ok(Network::List(a)),
            _ => Err("Diga um computador, como: becopy network list sala.becopy".into()),
        },
        "get" => match parse(&mut args)? {
            Command::Copy(c) if c.options.move_files || c.options.dedup != Dedup::Off => {
                Err("--move e --duplicates não valem para cópias pela rede.".into())
            }
            Command::Copy(c) => Ok(Network::Get(c)),
            _ => Err("Diga o que copiar e para onde: becopy network get sala.becopy/Fotos DESTINO".into()),
        },
        "serve" => {
            let mut s = Serve::default();
            for a in args {
                match a.to_str() {
                    Some("--password") => s.password = true,
                    Some("--hidden") => s.hidden = true,
                    Some(t) if t.starts_with('-') || t.is_empty() => {
                        return Err(format!("Opção inválida: {t}"));
                    }
                    _ => s.folders.push(a.into()),
                }
            }
            if s.folders.is_empty() {
                Err("Diga qual pasta compartilhar.".into())
            } else {
                Ok(Network::Serve(s))
            }
        }
        other => Err(format!("Comando de rede desconhecido: {other}")),
    }
}
/// Lê caminhos e opções. `option` recebe o argumento, o nome e o valor, e diz se entendeu. O segundo
/// valor devolvido é `true` se a pessoa pediu ajuda.
fn parse_simple(
    args: impl Iterator<Item = OsString>,
    mut option: impl FnMut(&OsString, &str, Option<&str>) -> bool,
) -> Result<(Vec<PathBuf>, bool), String> {
    let (mut paths, mut only_paths) = (Vec::new(), false);
    for arg in args {
        let text = arg.to_string_lossy().into_owned();
        if only_paths || !text.starts_with('-') || text == "-" {
            if arg.is_empty() {
                return Err("Um dos caminhos está vazio.".into());
            }
            paths.push(arg.into());
            continue;
        }
        let (name, value) = text.split_once('=').map_or((text.as_str(), None), |(n, v)| (n, Some(v)));
        match (name, value) {
            ("--", None) => only_paths = true,
            ("--help" | "-h", None) => return Ok((paths, true)),
            _ if option(&arg, name, value) => {}
            _ => return Err(format!("Opção inválida: {text}")),
        }
    }
    Ok((paths, false))
}
fn parse_checksum(args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let mut c = Checksum::default();
    let (roots, help) = parse_simple(args, |arg, name, value| match (name, value) {
        ("--algorithm", Some(v)) => Algorithm::parse(v).map(|a| c.algorithm = a).is_some(),
        ("--output", Some(_)) => {
            c.output = path_value(arg, name);
            c.output.is_some()
        }
        _ => false,
    })?;
    if !help && roots.is_empty() {
        return Err("Diga de quais arquivos ou pastas gerar os checksums.".into());
    }
    c.roots = roots;
    Ok(if help { Command::Help } else { Command::Checksum(c) })
}
fn parse_erase(args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let mut e = Erase { passes: 1, ..Default::default() };
    let (roots, help) = parse_simple(args, |_, name, value| match (name, value) {
        ("--confirm", None) => {
            e.confirmed = true;
            true
        }
        ("--passes", Some(v)) => {
            let n = v.parse().ok().filter(|n| (1..=erase::PASSES_MAX).contains(n));
            n.map(|n| e.passes = n).is_some()
        }
        _ => false,
    })?;
    if !help && roots.is_empty() {
        return Err("Diga quais arquivos ou pastas excluir.".into());
    }
    e.roots = roots;
    Ok(if help { Command::Help } else { Command::Erase(e) })
}

// ---------------------------------------------------------------- textos

pub fn duration(seconds: f64) -> String {
    let s = seconds.round() as u64;
    match s {
        _ if seconds < 10.0 => format!("{seconds:.1} s").replace('.', ","),
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min {:02} s", s / 60, s % 60),
        _ => format!("{} h {:02} min", s / 3600, s % 3600 / 60),
    }
}
/// Tempo que falta, arredondado: é uma previsão, e segundos exatos só fariam o número piscar.
fn rough(seconds: f64) -> String {
    match seconds {
        s if s < 5.0 => "pouco".into(),
        s if s < 60.0 => format!("{} s", (s / 5.0).round() as u64 * 5),
        s if s < 3570.0 => format!("{} min", (s / 60.0).round() as u64),
        s => {
            let tens = (s / 600.0).round() as u64;
            format!("{} h {:02} min", tens / 6, tens % 6 * 10)
        }
    }
}
/// Há quanto tempo, em dias.
pub fn age(t: std::time::SystemTime) -> String {
    match t.elapsed().map_or(0, |d| d.as_secs() / 86_400) {
        0 => "hoje".into(),
        n => format!("há {}", plural(n, "dia", "dias")),
    }
}
pub fn speed(s: &Speed) -> String {
    let threads = plural(s.threads as u64, "thread", "threads");
    let reads = plural(s.reads, "leitura pequena", "leituras pequenas");
    format!("{}/s em sequência, {reads} por segundo, rende até {threads}", bytes(s.sequential))
}
/// Linha de andamento. Cabe em 80 colunas, para o `\r` sempre voltar ao começo dela.
pub fn progress(s: &Snapshot, verify: bool) -> String {
    const WIDTH: usize = 20;
    let part = match (s.work_total, s.finished) {
        (0, true) => 1.0,
        (0, false) => 0.0,
        (t, _) => s.work_done as f64 / t as f64,
    };
    let full = (part * WIDTH as f64) as usize;
    let bar = "█".repeat(full) + &"░".repeat(WIDTH - full);
    let percent = format!("{:.0}%", (part * 100.0).floor());
    let mut line = format!("{bar} {percent:>4}  {} de {}", bytes(s.bytes_done), bytes(s.bytes_total));
    if !s.finished && s.speed > 0.0 {
        // Com conferência, cada byte é trabalhado duas vezes: mostra a velocidade de cópia.
        let speed = if verify { s.speed / 2.0 } else { s.speed };
        line += &format!("  {}/s", bytes(speed as u64));
        if let Some(t) = s.remaining {
            line += &format!("  falta {}", rough(t));
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn copy_with_options() {
        let Ok(Command::Copy(c)) = run(&["a", "b", "c", "--move", "--skip-packages", "--exclude=*.iso"])
        else {
            panic!()
        };
        assert_eq!(c.options.sources, [PathBuf::from("a"), "b".into()]);
        assert_eq!(c.options.dest, PathBuf::from("c"));
        assert!(c.options.move_files && c.options.skip_packages && c.options.exclude == ["*.iso"]);
    }

    #[test]
    fn rejects_what_it_does_not_understand() {
        for args in [
            &["a"][..],
            &["a", "b", "--mov"],
            &["a", "b", "--threads=0"],
            &["a", "b", "--purge-packages"],
            &["a", "b", "--confirm"],
            &["clean"],
            &["clean", "a", "--move"],
            &["a", ""],
            &["disks", "--move"],
            &["disks", "--skip-builds"],
            &["disks", "--auto-test=x"],
            &["a", "b", "--test"],
            &["network", "x"],
            &["network", "list"],
            &["network", "list", "a", "b"],
            &["network", "serve"],
            &["network", "serve", "a", "--move"],
            &["network", "get", "pc/a"],
            &["network", "get", "pc/a", "b", "--move"],
            &["network", "get", "clean", "b"],
            &["a", "b", "--move", "--folders-only"],
            &["a", "b", "--checksum=crc"],
            &["a", "b", "--also="],
            &["a", "b", "--after="],
            &["checksum"],
            &["checksum", "a", "--output="],
            &["check"],
            &["check", "a", "--confirm"],
            &["erase"],
            &["erase", "a", "--passes=0"],
            &["erase", "a", "--passes=8"],
            &["erase", "a", "--move"],
        ] {
            assert!(run(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn engine_options() {
        let args = ["a", "b", "--also=c=d", "--also=e", "--checksum", "--after=echo 'x=1'", "--permissions"];
        let Ok(Command::Copy(c)) = run(&args) else { panic!() };
        let o = c.options;
        assert_eq!(o.also, [PathBuf::from("c=d"), "e".into()]);
        assert_eq!((o.checksum, o.after.as_deref()), (Some(Algorithm::Sha256), Some("echo 'x=1'")));
        assert!(o.permissions && !o.locked_files && !c.no_wait);
        let Ok(Command::Erase(e)) = run(&["erase", "a", "--passes=3"]) else { panic!() };
        assert!(e.passes == 3 && !e.confirmed && e.roots == [PathBuf::from("a")]);
        let Ok(Command::Checksum(c)) = run(&["checksum", "a", "--algorithm=md5", "--output=x"]) else {
            panic!()
        };
        assert_eq!((c.algorithm, c.output), (Algorithm::Md5, Some("x".into())));
    }

    #[test]
    fn double_dash_ends_options() {
        let Ok(Command::Copy(c)) = run(&["--", "--move", "b"]) else { panic!() };
        assert!(c.options.sources == [PathBuf::from("--move")] && !c.options.move_files);
    }

    #[test]
    fn disks_options() {
        let Ok(Command::Disks(d)) = run(&["disks", "e", "--test", "--auto-test=off"]) else { panic!() };
        assert!(d.paths == [PathBuf::from("e")] && d.test && !d.forget && d.auto_test == Some(false));
        let Ok(Command::Disks(d)) = run(&["disks"]) else { panic!() };
        assert!(d.paths.is_empty() && !d.test && d.auto_test.is_none());
    }

    #[test]
    fn network_options() {
        assert!(matches!(run(&["network"]), Ok(Command::Network(Network::Search))));
        let Ok(Command::Network(Network::Get(c))) =
            run(&["network", "get", "pc.becopy/a", "b", "--existing=skip"])
        else {
            panic!()
        };
        assert!(c.options.sources == [PathBuf::from("pc.becopy/a")] && c.options.policy == Policy::Skip);
        let Ok(Command::Network(Network::Serve(s))) = run(&["network", "serve", "a", "--password"]) else {
            panic!()
        };
        assert!(s.folders == [PathBuf::from("a")] && s.password && !s.hidden);
    }

    #[test]
    fn texts() {
        assert_eq!(duration(75.0), "1 min 15 s");
        assert_eq!([3.0, 42.0, 1990.0, 7300.0].map(rough), ["pouco", "40 s", "33 min", "2 h 00 min"]);
    }
}
