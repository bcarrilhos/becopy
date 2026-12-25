//! Exclusão segura: grava dados aleatórios por cima do conteúdo antes de excluir.
//!
//! Só alcança o que o sistema de arquivos mostra. Um SSD ou pendrive pode guardar cópias antigas em
//! áreas que nenhum programa consegue escrever, e quem chama deve avisar disso.

use crate::error::describe;
use crate::progress::Progress;
use crate::{Kind, paths, platform};
use std::fs::{self, File, Metadata};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

pub const PASSES_MAX: u32 = 7;
const BLOCK: usize = 1 << 20;

/// Motivo para recusar uma pasta inteira: a raiz de um disco e as que contêm a pasta do usuário.
fn forbidden(path: &Path) -> Option<&'static str> {
    if path.file_name().is_none() {
        return Some("É a raiz de um disco. Escolha uma pasta ou arquivo dentro dela");
    }
    let real = |p: PathBuf| p.canonicalize().unwrap_or(p);
    let home = std::env::home_dir().filter(|h| !h.as_os_str().is_empty()).map(real);
    let is_link = path.symlink_metadata().is_ok_and(|m| m.is_symlink());
    if !is_link && home.is_some_and(|h| h.starts_with(real(path.into()))) {
        return Some("Contém a pasta do usuário inteira. Escolha uma pasta dentro dela");
    }
    None
}

/// Conta o que seria excluído, sem alterar nada, e devolve os caminhos completos. O que for
/// recusado entra no relatório de `p` como falha.
pub fn list(roots: &[PathBuf], p: &Progress) -> Vec<PathBuf> {
    let mut accepted: Vec<PathBuf> = Vec::new();
    for r in roots {
        let path = match paths::full(r).and_then(|p| p.symlink_metadata().map(|_| p)) {
            Ok(x) => x,
            Err(e) => {
                p.fail(r, format!("Não foi possível abrir: {}", describe(&e)));
                continue;
            }
        };
        if let Some(why) = forbidden(&path) {
            p.fail(&path, why);
        } else if !accepted.iter().any(|a| path.starts_with(a)) {
            accepted.retain(|a| !a.starts_with(&path));
            accepted.push(path);
        }
    }
    for root in &accepted {
        let mut queue = vec![root.clone()];
        while let Some(path) = queue.pop() {
            if p.cancelled() {
                return accepted;
            }
            // O que não puder ser lido aqui vira falha na hora de excluir.
            let Ok(m) = path.symlink_metadata() else { continue };
            if m.is_dir() {
                queue.extend(fs::read_dir(&path).into_iter().flatten().flatten().map(|e| e.path()));
            } else {
                p.files_total.fetch_add(1, Relaxed);
                p.bytes_total.fetch_add(if m.is_file() { m.len() } else { 0 }, Relaxed);
            }
        }
    }
    accepted
}

/// Sobrescreve `passes` vezes e exclui. `roots` deve vir de [`list`].
pub fn run(roots: &[PathBuf], passes: u32, p: &Progress) {
    let passes = passes.clamp(1, PASSES_MAX);
    let mut noise = Noise::new();
    for r in roots.iter().filter(|r| forbidden(r).is_none()) {
        let (Some(parent), Some(name)) = (r.parent(), r.file_name()) else { continue };
        let result = r.symlink_metadata().and_then(|m| Ok((m, parent.canonicalize()?.join(name))));
        match result {
            Ok((meta, real)) => entry(r, &real, &meta, passes, &mut noise, p),
            Err(e) => {
                p.fail(r, format!("Não foi possível abrir: {}", describe(&e)));
                false
            }
        };
        if p.cancelled() {
            return;
        }
    }
}
/// Exclui um arquivo, link ou pasta. `real` é o caminho esperado sem links: se uma pasta foi trocada
/// por um link no meio do trabalho, ela não é seguida. `true` se saiu inteiro.
fn entry(path: &Path, real: &Path, meta: &Metadata, passes: u32, noise: &mut Noise, p: &Progress) -> bool {
    if !p.proceed() {
        return false;
    }
    let result = if meta.is_dir() {
        if path.canonicalize().ok().as_deref() != Some(real) {
            p.fail(path, "A pasta mudou de lugar durante a exclusão");
            return false;
        }
        let entries = match fs::read_dir(path) {
            Ok(e) => e,
            Err(e) => {
                p.fail(path, format!("Não foi possível ler a pasta: {}", describe(&e)));
                return false;
            }
        };
        let mut whole = true;
        for e in entries {
            whole &= match e.and_then(|e| e.path().symlink_metadata().map(|m| (e, m))) {
                Ok((e, m)) => entry(&e.path(), &real.join(e.file_name()), &m, passes, noise, p),
                Err(e) => {
                    p.fail(path, format!("Não foi possível ler um item: {}", describe(&e)));
                    false
                }
            };
            if p.cancelled() {
                return false;
            }
        }
        // A falha de dentro já está no relatório; a pasta que sobrou por causa dela, não precisa.
        if !whole {
            return false;
        }
        platform::remove_dir(path).map(|()| true)
    } else {
        p.begin(path);
        file(path, meta, passes, noise, p).inspect(|gone| {
            p.files_done.fetch_add(u64::from(*gone), Relaxed);
        })
    };
    result.unwrap_or_else(|e| {
        p.fail(path, format!("Não foi possível excluir: {}", describe(&e)));
        false
    })
}
/// `false` se foi cancelado antes de excluir.
fn file(path: &Path, meta: &Metadata, passes: u32, noise: &mut Noise, p: &Progress) -> io::Result<bool> {
    if !meta.is_file() {
        // De um link sai só o atalho, nunca o alvo.
        return platform::remove_entry(path, meta).map(|()| true);
    }
    let out = platform::open_erase(path)?;
    let size = out.metadata()?.len();
    if platform::link_count(&out)? > 1 {
        // Sobrescrever destruiria os outros nomes do mesmo arquivo, que ninguém pediu para excluir.
        drop(out);
        platform::remove_file(path)?;
        p.bytes_done.fetch_add(size, Relaxed);
        p.note(
            path,
            "Excluído sem sobrescrever: o conteúdo continua em outro arquivo vinculado a este",
            Kind::Warning,
        );
        return Ok(true);
    }
    for stream in platform::extra_streams(&out, path) {
        let s = File::options().write(true).open(&stream)?;
        let len = s.metadata()?.len();
        if !overwrite(&s, len, passes, noise, p, 0)? {
            return Ok(false);
        }
    }
    if !overwrite(&out, size, passes, noise, p, size)? {
        return Ok(false);
    }
    // Nem o tamanho nem o nome ficam no registro do disco.
    let _ = out.set_len(0);
    drop(out);
    let hidden = paths::temp(path);
    let last = if platform::rename_new(path, &hidden).is_ok() { hidden.as_path() } else { path };
    match platform::remove_file(last) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        r => r.map(|()| true),
    }
}
/// `counted` são os bytes que este conteúdo representa no andamento.
fn overwrite(
    f: &File,
    size: u64,
    passes: u32,
    noise: &mut Noise,
    p: &Progress,
    counted: u64,
) -> io::Result<bool> {
    let mut shown = 0;
    for pass in 0..passes {
        let mut at = 0;
        while at < size {
            if !p.proceed() {
                return Ok(false);
            }
            let n = (size - at).min(BLOCK as u64);
            platform::write_full(f, &noise.next()[..n as usize], at)?;
            at += n;
            if counted > 0 {
                let part = u128::from(size * u64::from(pass) + at) * u128::from(counted);
                let now = (part / (u128::from(size) * u128::from(passes))) as u64;
                p.bytes_done.fetch_add(now - shown, Relaxed);
                shown = now;
            }
        }
        // Sem isto, o sistema juntaria as passadas na memória e gravaria só a última, ou nenhuma.
        f.sync_all()?;
    }
    Ok(true)
}

/// Dados imprevisíveis o bastante para não parecerem com nada, e rápidos de gerar.
struct Noise {
    state: u64,
    block: Vec<u8>,
}
impl Noise {
    fn new() -> Noise {
        Noise { state: RandomState::new().hash_one(std::process::id()) | 1, block: vec![0; BLOCK] }
    }
    fn next(&mut self) -> &[u8] {
        for word in self.block.as_chunks_mut::<8>().0 {
            self.state ^= self.state << 13;
            self.state ^= self.state >> 7;
            self.state ^= self.state << 17;
            *word = self.state.to_le_bytes();
        }
        &self.block
    }
}
