//! BeCopy com janela: bandeja, janela principal e uma janela por operação.
//!
//! Win32 puro: controles nativos desenhados pelo programa, com GDI+ para as formas e GDI para os
//! textos. Toda a interface roda em uma thread só. O motor tem as threads dele, e um timer busca o
//! andamento 16 vezes por segundo (`app::hub_proc`).
//!
//! | Módulo        | Papel                                                        |
//! |---------------|--------------------------------------------------------------|
//! | `win`         | Chamadas do Windows embrulhadas em funções seguras           |
//! | `dialogs`     | Seletores de arquivo, área de transferência e barra de tarefas |
//! | `theme`       | Cores, fontes, escala e desenho                              |
//! | `controls`    | Botões desenhados                                            |
//! | `list`        | Lista de arquivos e do histórico                             |
//! | `frame`       | Moldura sem borda, com a barra superior                      |
//! | `main_window` | Nova cópia, Histórico, Limpar pacotes, Opções e bandeja      |
//! | `network_page` | Rede: outros computadores e o que este compartilha   |
//! | `copy_window` | Progresso, perguntas e relatório                             |
//! | `tray`        | Ícone e menu da bandeja                                      |
//! | `app`         | Estado, operações em andamento, instância única              |

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod controls;
#[cfg(windows)]
mod copy_window;
#[cfg(windows)]
mod dialogs;
#[cfg(windows)]
mod frame;
#[cfg(windows)]
mod list;
#[cfg(windows)]
mod main_window;
#[cfg(windows)]
mod network_page;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    app::main()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("A janela ainda só existe no Windows. Use o programa de terminal: becopy --help");
    std::process::ExitCode::FAILURE
}
