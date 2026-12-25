//! Reconhece quando o disco ou a rede de uma cópia sumiu, e quando voltou.

use crate::{paths, platform};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Um caminho e o volume em que ele estava no começo da operação.
#[derive(Clone, Debug)]
struct Place {
    path: PathBuf,
    /// `None` se o sistema não informou. Aí não dá para saber se o volume é o mesmo.
    volume: Option<String>,
}
impl Place {
    /// Compara o volume, e não só o caminho: com o disco fora, o ponto de montagem do Linux vira
    /// uma pasta vazia do disco do sistema, e no Windows a letra pode ir para outro disco.
    fn present(&self) -> bool {
        self.volume.is_none() || platform::volume_key(paths::nearest(&self.path)) == self.volume
    }
}

/// Os lugares de uma operação: o destino e cada origem.
#[derive(Clone, Debug)]
pub(crate) struct Places {
    dest: Place,
    sources: Vec<Place>,
}
impl Places {
    pub fn of<'a>(dest: &Path, sources: impl Iterator<Item = &'a Path>) -> Places {
        let key = |p: &Path| platform::volume_key(paths::nearest(p));
        // Mil arquivos escolhidos na mesma pasta são uma consulta só.
        let mut known: HashMap<PathBuf, Option<String>> = HashMap::new();
        let sources = sources.map(|s| {
            // A origem pode ser um ponto de montagem, então pasta não usa o volume do pai.
            let from = if s.is_dir() { s } else { s.parent().unwrap_or(s) };
            let volume = known.entry(from.into()).or_insert_with(|| key(from)).clone();
            Place { path: from.into(), volume }
        });
        Places { sources: sources.collect(), dest: Place { path: dest.into(), volume: key(dest) } }
    }
    /// O destino e a origem `root` estão no lugar? Pode demorar se a rede não responder.
    pub fn present(&self, root: usize) -> bool {
        self.dest.present() && self.sources.get(root).is_none_or(Place::present)
    }
}
