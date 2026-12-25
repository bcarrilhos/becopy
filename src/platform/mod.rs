//! O que muda de um sistema para outro. Cada módulo oferece as mesmas funções; o resto do motor
//! não sabe em que sistema está.

#[cfg(windows)]
mod shadow;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use shadow::*;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

use crate::{Disk, Speed};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Identifica um arquivo físico: dois caminhos com o mesmo valor levam ao mesmo arquivo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileId {
    pub volume: u64,
    pub file: u64,
}

/// Tipo do disco e uma identificação do disco físico, quando o sistema informa.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskInfo {
    pub kind: Disk,
    pub device: Option<String>,
    /// `None` na rede e quando o sistema não informa. Sem isso não dá para reconhecer o disco.
    pub identity: Option<Identity>,
    /// Medida do teste de leitura, se o disco já foi testado.
    pub speed: Option<Speed>,
}
impl DiskInfo {
    fn new(kind: Disk, device: Option<String>) -> DiskInfo {
        DiskInfo { kind, device, identity: None, speed: None }
    }
}
/// O que permite reconhecer o mesmo disco em outro dia.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// Hash do modelo e do número de série.
    pub key: String,
    /// Modelo, para mostrar ao usuário.
    pub name: String,
    /// Raiz do volume consultado.
    pub root: PathBuf,
}
impl Identity {
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))] // o Redox ainda não informa
    fn new(name: &str, serial: &str, root: PathBuf) -> Identity {
        let key = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(format!("{name}\n{serial}").as_bytes()));
        Identity { key, name: name.into(), root }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Memory {
    pub available: u64,
    pub total: u64,
}

/// Tempo de CPU acumulado, para calcular o uso entre duas leituras.
#[derive(Clone, Copy, Debug)]
pub struct CpuTimes {
    pub idle: u64,
    pub total: u64,
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// O usuário apertou Ctrl+C? Só vale depois de `catch_interrupt`.
pub fn interrupted() -> bool {
    INTERRUPTED.load(Relaxed)
}

/// Apaga um temporário que pode já ter recebido o nome definitivo.
pub(crate) fn remove_file_if_exists(path: &std::path::Path) -> io::Result<()> {
    match remove_file(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Lê até encher `buf` ou chegar ao fim do arquivo. Devolve quanto leu.
pub(crate) fn read_full(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match read_at(file, &mut buf[got..], offset + got as u64) {
            Ok(0) => break,
            // Leitura quebrada no meio de um setor só acontece no fim do arquivo, e sem cache o
            // Windows recusa continuar de uma posição desalinhada.
            Ok(n) if cfg!(windows) && n % crate::buffer::PAGE != 0 => {
                got += n;
                break;
            }
            Ok(n) => got += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(got)
}

pub(crate) fn write_full(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match write_at(file, buf, offset) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => {
                buf = &buf[n..];
                offset += n as u64;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
