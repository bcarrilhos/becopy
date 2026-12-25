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

mod buffer;
pub mod disks;
mod error;
mod eta;
mod files;
pub mod history;
mod job;
pub mod net;
pub mod operation;
mod options;
pub mod packages;
mod paths;
mod plan;
pub mod platform;
mod probe;
pub mod settings;
pub mod text;
mod tuner;

pub use files::{FileList, FileState};
pub use job::{Job, Sample, Snapshot};
pub use options::{Dedup, Disk, Options, Policy, Profile};
pub use plan::{Found, Issue, Kind, Plan};
pub use probe::{Speed, measure};
