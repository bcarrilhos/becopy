//! Comando do usuário que roda quando a cópia termina.

use crate::{Options, Snapshot};
use std::io;
use std::process::{Child, Command};

/// Inicia o comando de `Options::after` pelo interpretador do sistema. `None` se não há comando ou
/// se a operação foi cancelada. O resultado vai em variáveis de ambiente, nunca dentro do comando:
/// um nome de pasta não pode virar outro comando.
pub fn start(options: &Options, s: &Snapshot, window: bool) -> Option<io::Result<Child>> {
    let text = options.after.as_deref().map(str::trim).filter(|t| !t.is_empty())?;
    if s.cancelled {
        return None;
    }
    let mut c = shell(text, window);
    c.env("BECOPY_STATUS", if s.files_failed == 0 { "ok" } else { "failed" })
        .env("BECOPY_OPERATION", if options.move_files { "move" } else { "copy" })
        .env("BECOPY_DEST", &options.dest)
        .env("BECOPY_COPIED", s.files_done.to_string())
        .env("BECOPY_SKIPPED", s.files_skipped.to_string())
        .env("BECOPY_FAILED", s.files_failed.to_string())
        .env("BECOPY_BYTES", s.bytes_done.to_string());
    if let Some(first) = options.sources.first() {
        c.env("BECOPY_SOURCE", first);
    }
    Some(c.spawn())
}

#[cfg(windows)]
fn shell(text: &str, window: bool) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut c = Command::new("cmd");
    // Com /S, o cmd tira só as aspas de fora e deixa o resto como foi escrito.
    c.raw_arg(format!("/D /S /C \"{text}\""));
    if window {
        c.creation_flags(CREATE_NO_WINDOW); // sem isto, um console piscaria na tela
    }
    c
}
#[cfg(not(windows))]
fn shell(text: &str, _: bool) -> Command {
    let mut c = Command::new("sh");
    c.arg("-c").arg(text);
    c
}
