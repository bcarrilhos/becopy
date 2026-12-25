//! Motor de cópia do BeCopy. Não depende de interface nem de sistema operacional.
//!
//! Caminho de uma operação:
//!
//! 1. [`Plan::scan`] lê todas as origens, sem tocar no destino.
//! 2. Quem chama olha o plano (conflitos, pacotes, espaço) e decide se segue.
//! 3. [`Job::start`] executa o plano em threads próprias e publica [`Snapshot`].
//!
//! [`net`] traz arquivos de outro computador com BeCopy, com plano e execução próprios.
//!
//! [`operation::Operation`] junta os três passos e faz as perguntas do meio. É o que a janela usa.
//!
//! Regras que o código não pode quebrar:
//!
//! 1. Um arquivo existente só é substituído quando o novo está completo (temporário + rename).
//! 2. Ao mover entre discos, a origem só é apagada depois de copiar e conferir (`Job::done`).
//! 3. Nada é criado por cima de um arquivo que a leitura inicial não viu (`create_new`).
//! 4. A exclusão de pacotes não segue links nem sai da pasta do pacote (`packages::remove_tree`).
//! 5. A exclusão segura não segue links nem sobrescreve o que ainda tem outro nome (`erase::file`).
//! 6. Com vários destinos, a origem só é movida depois que todas as outras cópias deram certo
//!    (`Group`).

pub mod after;
mod buffer;
pub mod checksum;
pub mod disks;
pub mod erase;
mod error;
mod eta;
#[cfg(windows)]
pub mod explorer;
mod files;
mod group;
pub mod history;
mod job;
pub mod net;
pub mod operation;
mod options;
pub mod packages;
mod paths;
mod place;
mod plan;
pub mod platform;
mod probe;
mod progress;
pub mod queue;
pub mod settings;
pub mod text;
mod tuner;

pub use files::{FileList, FileState};
pub use group::Group;
pub use job::{Job, Sample, Snapshot};
pub use options::{Dedup, Disk, Options, Policy, Profile};
pub use plan::{Found, Issue, Kind, Plan};
pub use probe::{Speed, measure};
pub use progress::Progress;
