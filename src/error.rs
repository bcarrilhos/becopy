//! Falhas de um arquivo e o que fazer com cada uma.

use crate::platform;
use std::io::{self, ErrorKind};

#[derive(Debug)]
pub(crate) enum Cause {
    Io(io::Error),
    /// A origem mudou enquanto era copiada.
    Changed,
    /// A conferência achou diferença.
    Mismatch,
    /// Origem e destino são o mesmo arquivo.
    SameFile,
}

/// Uma falha e a etapa em que aconteceu.
#[derive(Debug)]
pub(crate) struct Failure {
    pub what: &'static str,
    pub cause: Cause,
    /// Aconteceu ao ler a origem, e não no destino.
    pub reading: bool,
}

/// Como o motor reage a uma falha.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reaction {
    /// Pausa: o destino encheu.
    Full,
    /// Espera e tenta de novo: o disco ou a rede sumiu.
    Gone,
    Retry,
    GiveUp,
}

impl Failure {
    pub fn io(what: &'static str) -> impl FnOnce(io::Error) -> Failure {
        move |e| Failure { what, cause: Cause::Io(e), reading: false }
    }
    /// Como [`Failure::io`], para erros da origem.
    pub fn read(what: &'static str) -> impl FnOnce(io::Error) -> Failure {
        move |e| Failure { what, cause: Cause::Io(e), reading: true }
    }
    pub fn new(what: &'static str, cause: Cause) -> Failure {
        Failure { what, cause, reading: false }
    }
    /// Outro programa está usando a origem? Um instantâneo do disco resolveria.
    pub fn in_use(&self) -> bool {
        match &self.cause {
            Cause::Io(e) => self.reading && platform::is_locked(e),
            Cause::Changed => true,
            _ => false,
        }
    }
    /// O erro pode ser só o sintoma de um disco ou rede que sumiu? "Não encontrado", por exemplo, é
    /// o que o Windows responde sobre uma letra que não existe mais.
    pub fn may_be_lost(&self) -> bool {
        matches!(&self.cause, Cause::Io(e) if may_be_lost(e))
    }
    /// O destino apareceu depois da leitura inicial?
    pub fn already_exists(&self) -> bool {
        matches!(&self.cause, Cause::Io(e) if e.kind() == ErrorKind::AlreadyExists)
    }
    pub fn reaction(&self) -> Reaction {
        match &self.cause {
            Cause::Changed | Cause::Mismatch => Reaction::Retry,
            Cause::SameFile => Reaction::GiveUp,
            Cause::Io(e) if platform::is_disconnected(e) => Reaction::Gone,
            Cause::Io(e) => match e.kind() {
                ErrorKind::StorageFull | ErrorKind::QuotaExceeded => Reaction::Full,
                ErrorKind::PermissionDenied
                | ErrorKind::NotFound
                | ErrorKind::FileTooLarge
                | ErrorKind::InvalidFilename
                | ErrorKind::InvalidInput
                | ErrorKind::ReadOnlyFilesystem
                | ErrorKind::Unsupported => Reaction::GiveUp,
                _ => Reaction::Retry,
            },
        }
    }
    pub fn message(&self) -> String {
        let why = match &self.cause {
            Cause::Changed => "o arquivo mudou durante a cópia".into(),
            Cause::Mismatch => "o destino ficou diferente da origem".into(),
            Cause::SameFile => "origem e destino são o mesmo arquivo".into(),
            Cause::Io(e) => describe(e),
        };
        format!("{}: {why}", self.what)
    }
}

pub(crate) fn may_be_lost(e: &io::Error) -> bool {
    let odd = Failure { what: "", cause: Cause::Io(io::Error::from(e.kind())), reading: false };
    platform::is_disconnected(e)
        || matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::ReadOnlyFilesystem)
        || (e.kind() != ErrorKind::AlreadyExists && odd.reaction() == Reaction::Retry)
}

/// Mensagem de um erro do sistema, em português nos casos comuns.
pub(crate) fn describe(e: &io::Error) -> String {
    if platform::is_locked(e) {
        return "outro programa está usando o arquivo".into();
    }
    match e.kind() {
        ErrorKind::PermissionDenied => "sem permissão ou arquivo em uso".into(),
        ErrorKind::NotFound => "não encontrado".into(),
        ErrorKind::StorageFull => "o disco está cheio".into(),
        ErrorKind::ReadOnlyFilesystem => "o disco é somente leitura".into(),
        ErrorKind::FileTooLarge => "grande demais para este disco".into(),
        _ => e.to_string(),
    }
}
