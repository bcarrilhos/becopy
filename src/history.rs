//! Histórico das cópias feitas pela janela.
//!
//! Um arquivo de texto com uma linha por operação, da mais nova para a mais antiga, com campos
//! separados por tabulação. Guarda os itens escolhidos, o destino e os totais, não a lista de
//! todos os arquivos copiados.

use crate::disks::{user_dir, write_whole};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Operações guardadas. As mais antigas saem.
const MAX: usize = 500;
/// Itens escolhidos guardados por operação.
const SOURCES_MAX: usize = 200;

/// Separa os destinos dentro do campo. `plain` garante que nenhum caminho o contém.
const BETWEEN_DESTS: &str = "\u{1f}";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Copy,
    Move,
    /// Copiou de outro computador. As origens são `nome.becopy/pasta/arquivo`.
    Fetch,
    Clean,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// Terminou, mas algo falhou.
    Failed,
    Cancelled,
}
const ACTIONS: [(&str, Action); 4] =
    [("copy", Action::Copy), ("move", Action::Move), ("fetch", Action::Fetch), ("clean", Action::Clean)];
const OUTCOMES: [(&str, Outcome); 3] =
    [("done", Outcome::Done), ("failed", Outcome::Failed), ("cancelled", Outcome::Cancelled)];

/// Uma operação que terminou.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub when: SystemTime,
    pub action: Action,
    pub outcome: Outcome,
    /// Arquivos copiados, movidos ou, em uma limpeza, excluídos.
    pub files: u64,
    pub skipped: u64,
    pub failed: u64,
    pub bytes: u64,
    pub seconds: f64,
    /// Um ou mais destinos. Vazio em uma limpeza.
    pub dests: Vec<PathBuf>,
    /// Itens escolhidos. Pode ter menos que `source_count`.
    pub sources: Vec<PathBuf>,
    pub source_count: usize,
}
impl Record {
    /// Todos os itens escolhidos foram guardados, então dá para fazer de novo?
    pub fn repeatable(&self) -> bool {
        // De outro computador, a cópia começa na página Rede: pode precisar de senha.
        matches!(self.action, Action::Copy | Action::Move)
            && !self.dests.is_empty()
            && !self.sources.is_empty()
            && self.sources.len() == self.source_count
    }
    fn encode(&self) -> String {
        let seconds = self.when.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let action = ACTIONS.iter().find(|a| a.1 == self.action).map_or("", |a| a.0);
        let outcome = OUTCOMES.iter().find(|o| o.1 == self.outcome).map_or("", |o| o.0);
        let mut line = format!(
            "{seconds}\t{action}\t{outcome}\t{}\t{}\t{}\t{}\t{:.1}\t{}\t{}",
            self.files,
            self.skipped,
            self.failed,
            self.bytes,
            self.seconds,
            self.source_count,
            self.dests.iter().filter_map(|d| plain(d)).collect::<Vec<_>>().join(BETWEEN_DESTS),
        );
        // Um caminho que não cabe em texto fica de fora, e a operação deixa de poder ser repetida.
        for s in self.sources.iter().filter_map(|s| plain(s)).take(SOURCES_MAX) {
            line.push('\t');
            line += s;
        }
        line.push('\n');
        line
    }
    fn decode(line: &str) -> Option<Record> {
        let mut f = line.split('\t');
        let mut next = || f.next();
        let when = UNIX_EPOCH.checked_add(Duration::from_secs(next()?.parse().ok()?))?;
        let (action, outcome) = (next()?, next()?);
        Some(Record {
            when,
            action: ACTIONS.iter().find(|a| a.0 == action)?.1,
            outcome: OUTCOMES.iter().find(|o| o.0 == outcome)?.1,
            files: next()?.parse().ok()?,
            skipped: next()?.parse().ok()?,
            failed: next()?.parse().ok()?,
            bytes: next()?.parse().ok()?,
            seconds: next()?.parse().ok()?,
            source_count: next()?.parse().ok()?,
            dests: next()?.split(BETWEEN_DESTS).filter(|d| !d.is_empty()).map(PathBuf::from).collect(),
            sources: f.map(PathBuf::from).collect(),
        })
    }
}
/// O caminho como texto, se ele couber em um campo do arquivo.
fn plain(p: &Path) -> Option<&str> {
    p.to_str().filter(|t| !t.contains(char::is_control))
}

/// As operações guardadas, da mais nova para a mais antiga.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    pub records: Vec<Record>,
}
impl History {
    /// Onde o arquivo fica para o usuário atual.
    pub fn default_path() -> Option<PathBuf> {
        Some(user_dir()?.join("history.tsv"))
    }
    /// Lê o arquivo. Linhas que não fazem sentido são ignoradas.
    pub fn load(path: &Path) -> io::Result<History> {
        match std::fs::read(path) {
            Ok(b) => {
                let text = String::from_utf8_lossy(&b);
                Ok(History { records: text.lines().filter_map(Record::decode).collect() })
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(History::default()),
            Err(e) => Err(e),
        }
    }
    pub fn save(&self, path: &Path) -> io::Result<()> {
        write_whole(path, &self.records.iter().map(Record::encode).collect::<String>())
    }
    pub fn add(&mut self, r: Record) {
        self.records.insert(0, r);
        self.records.truncate(MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(files: u64) -> Record {
        Record {
            when: UNIX_EPOCH + Duration::from_secs(1_798_236_774),
            action: Action::Move,
            outcome: Outcome::Failed,
            files,
            skipped: 2,
            failed: 1,
            bytes: 5 << 40,
            seconds: 12.5,
            dests: vec![r"D:\ação".into(), r"E:\b; c".into()],
            sources: vec![r"C:\a b".into(), r"C:\c".into()],
            source_count: 2,
        }
    }

    #[test]
    fn records_survive_and_bad_lines_do_not() {
        let mut clean = record(3);
        (clean.action, clean.dests) = (Action::Clean, Vec::new());
        for r in [record(7), clean] {
            assert_eq!(Record::decode(r.encode().trim_end_matches('\n')), Some(r));
        }
        for bad in ["", "x", "1\tcopy\tdone", "99999999999999999999\tcopy\tdone\t1\t1\t1\t1\t1\t1\td\ts"] {
            assert_eq!(Record::decode(bad), None);
        }
    }
    #[test]
    fn only_complete_records_can_be_repeated() {
        let mut r = record(1);
        assert!(r.repeatable());
        r.sources.push("quebra\nde linha".into());
        r.source_count = 3;
        assert!(!Record::decode(r.encode().trim_end_matches('\n')).unwrap().repeatable());
        r.sources = (0..SOURCES_MAX + 1).map(|i| i.to_string().into()).collect();
        r.source_count = r.sources.len();
        assert!(!Record::decode(r.encode().trim_end_matches('\n')).unwrap().repeatable());
    }
    #[test]
    fn newest_first_with_a_limit() {
        let mut h = History::default();
        (0..MAX as u64 + 5).for_each(|i| h.add(record(i)));
        assert_eq!((h.records.len(), h.records[0].files), (MAX, MAX as u64 + 4));
        let path = std::env::temp_dir().join(format!("becopy-history-{}.tsv", std::process::id()));
        assert_eq!(History::load(&path).unwrap(), History::default());
        h.save(&path).unwrap();
        assert_eq!(History::load(&path).unwrap(), h);
        std::fs::remove_file(path).unwrap();
    }
}
