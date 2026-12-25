//! O que muda de um sistema para outro. Cada módulo oferece as mesmas funções; o resto do motor
//! não sabe em que sistema está.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

use crate::Disk;
use std::fs::File;
use std::io::{self, ErrorKind};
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
