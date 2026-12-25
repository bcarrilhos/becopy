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
}

/// Como o motor reage a uma falha.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reaction {
    /// Pausa: o destino encheu.
    Full,
    /// Pausa: o disco ou a rede sumiu.
    Gone,
    Retry,
    GiveUp,
}

impl Failure {
    pub fn io(what: &'static str) -> impl FnOnce(io::Error) -> Failure {
        move |e| Failure { what, cause: Cause::Io(e) }
    }
    pub fn new(what: &'static str, cause: Cause) -> Failure {
        Failure { what, cause }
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

/// Mensagem de um erro do sistema, em português nos casos comuns.
pub(crate) fn describe(e: &io::Error) -> String {
    match e.kind() {
        ErrorKind::PermissionDenied => "sem permissão ou arquivo em uso".into(),
        ErrorKind::NotFound => "não encontrado".into(),
        ErrorKind::StorageFull => "o disco está cheio".into(),
        ErrorKind::ReadOnlyFilesystem => "o disco é somente leitura".into(),
        ErrorKind::FileTooLarge => "grande demais para este disco".into(),
        _ => e.to_string(),
    }
}
