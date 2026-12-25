//! Nomes e caminhos.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Caminho absoluto, sem barra no fim e sem `..` no último componente.
pub(crate) fn full(path: &Path) -> io::Result<PathBuf> {
    let p: PathBuf = std::path::absolute(path)?.components().collect();
    if p.file_name().is_none() && p.parent().is_some() { p.canonicalize() } else { Ok(p) }
}

/// Existe algo neste caminho? Um link quebrado conta.
pub(crate) fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// A pasta existente mais próxima.
pub(crate) fn nearest(path: &Path) -> &Path {
    path.ancestors().find(|p| p.exists()).unwrap_or(path)
}

/// Caminho real, com links resolvidos, mesmo que o fim ainda não exista.
pub(crate) fn planned(path: &Path) -> PathBuf {
    let base = nearest(path);
    let real = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
    match path.strip_prefix(base) {
        Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
        _ => real,
    }
}

/// Põe `suffix` antes da extensão: "foto.jpg" vira "foto (2).jpg".
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_stem().unwrap_or_default().to_os_string();
    name.push(suffix);
    if let Some(ext) = path.extension() {
        name.push(".");
        name.push(ext);
    }
    path.with_file_name(name)
}
pub(crate) fn numbered(path: &Path, n: u32) -> PathBuf {
    with_suffix(path, &format!(" ({n})"))
}
/// Cópia na mesma pasta: "nome - Copia", como no Explorer.
pub(crate) fn copy_name(path: &Path) -> PathBuf {
    let first = with_suffix(path, " - Copia");
    let mut p = first.clone();
    let mut n = 2;
    while exists(&p) {
        p = numbered(&first, n);
        n += 1;
    }
    p
}

/// Nome temporário na mesma pasta do destino, para que o rename final seja imediato.
pub(crate) fn temp(dst: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let clock = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.subsec_nanos());
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    dst.with_file_name(format!("~becopy-{}-{clock}-{n}.tmp", std::process::id()))
}

/// Compara nomes pela regra do sistema: o Windows não diferencia maiúsculas.
pub(crate) fn same_name(a: &OsStr, b: &str) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}
/// Chave para procurar um nome em um mapa, pela mesma regra.
pub(crate) fn name_key(name: &OsStr) -> OsString {
    if cfg!(windows) { name.to_string_lossy().to_lowercase().into() } else { name.to_os_string() }
}

/// O nome combina com o padrão? Aceita `*` e `?` e nunca diferencia maiúsculas.
pub(crate) fn matches(name: &OsStr, pattern: &str) -> bool {
    let name: Vec<char> = name.to_string_lossy().to_lowercase().chars().collect();
    let pat: Vec<char> = pattern.to_lowercase().chars().collect();
    let (mut n, mut p) = (0, 0);
    // Último `*` visto e até onde ele já engoliu, para voltar se o resto não combinar.
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pat.len() && pat[p] == '*' {
            star = Some((p, n));
            p += 1;
        } else if p < pat.len() && (pat[p] == '?' || pat[p] == name[n]) {
            n += 1;
            p += 1;
        } else if let Some((sp, sn)) = star {
            star = Some((sp, sn + 1));
            p = sp + 1;
            n = sn + 1;
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        let m = |n: &str, p: &str| matches(OsStr::new(n), p);
        assert!(
            m("disco.ISO", "*.iso") && m("abc", "a?c") && m("x-setup-1.exe", "*setup*.exe") && m("", "*")
        );
        assert!(!m("disco.iso.txt", "*.iso") && !m("ac", "a?c") && !m("abc", "ab") && !m("ab", ""));
    }

    #[test]
    fn numbering_keeps_the_extension() {
        assert_eq!(numbered(Path::new("/a/foto.jpg"), 2), Path::new("/a/foto (2).jpg"));
        assert_eq!(numbered(Path::new("/a/.env"), 2), Path::new("/a/.env (2)"));
    }
}
