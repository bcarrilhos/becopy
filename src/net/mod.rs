//! Compartilhamento entre computadores com BeCopy na mesma rede.
//!
//! | Módulo      | Papel                                                              |
//! |-------------|--------------------------------------------------------------------|
//! | `config`    | O que este computador mostra e compartilha                         |
//! | `discovery` | Encontra os outros pelo nome, por aviso na rede local (UDP)        |
//! | `channel`   | Conexão cifrada, com ou sem senha (TCP)                            |
//! | `server`    | Entrega as pastas compartilhadas, só para leitura                  |
//! | `client`    | Lista as pastas de outro computador e lê os arquivos               |
//! | `download`  | Copia de outro computador com várias conexões                      |
//!
//! Regras que o código não pode quebrar:
//!
//! 1. Nada é visível nem compartilhado até o usuário ligar, e só as pastas que ele escolheu.
//! 2. O servidor nunca grava, e nenhum pedido sai da pasta compartilhada (`server::resolve`).
//! 3. A senha não passa pela rede nem é guardada: só um hash dela, com sal.
//! 4. Só endereços de rede local são atendidos (`is_local`).
//! 5. Um nome vindo de outro computador só vira arquivo depois de `safe_name`.

pub(crate) mod channel;
pub mod client;
pub mod config;
pub mod discovery;
pub(crate) mod download;
pub mod server;

pub use download::Source;
use std::io::{self, ErrorKind};
use std::net::IpAddr;

/// Porta padrão, em UDP para a descoberta e em TCP para os arquivos.
pub const PORT: u16 = 24275;
/// Final do nome de cada computador no BeCopy. Só existe dentro dele, não é um domínio de internet.
pub const SUFFIX: &str = ".becopy";

/// Por que não deu para falar com o outro computador.
#[derive(Debug)]
pub enum NetError {
    /// Ninguém respondeu por este nome.
    Unknown,
    PasswordNeeded,
    WrongPassword,
    /// Tentativas demais com a senha errada.
    Blocked,
    /// A outra ponta não fala a nossa língua.
    Protocol,
    Io(io::Error),
    /// O outro computador respondeu que não pode atender este pedido.
    Refused(Refusal),
}
/// Motivo de uma recusa. O número vai na resposta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Refusal {
    NotFound = 1,
    Denied = 2,
    /// O arquivo mudou durante a leitura.
    Changed = 3,
    Failed = 4,
}
impl Refusal {
    fn from_byte(b: u8) -> Refusal {
        [Refusal::NotFound, Refusal::Denied, Refusal::Changed]
            .into_iter()
            .find(|r| *r as u8 == b)
            .unwrap_or(Refusal::Failed)
    }
}
impl From<io::Error> for NetError {
    fn from(e: io::Error) -> NetError {
        if e.kind() == ErrorKind::InvalidData { NetError::Protocol } else { NetError::Io(e) }
    }
}
impl NetError {
    pub fn message(&self) -> String {
        match self {
            NetError::Unknown => "Nenhum computador respondeu por este nome. Veja se o BeCopy está aberto \
                                  nele e visível na rede"
                .into(),
            NetError::PasswordNeeded => "Este computador pede uma senha".into(),
            NetError::WrongPassword => "Senha incorreta".into(),
            NetError::Blocked => "Senha errada vezes demais. Espere um minuto e tente de novo".into(),
            NetError::Protocol => "A resposta não veio de um BeCopy compatível".into(),
            NetError::Io(e) => match e.kind() {
                ErrorKind::ConnectionRefused => {
                    "O computador respondeu, mas o servidor de arquivos dele está desligado".into()
                }
                ErrorKind::TimedOut | ErrorKind::WouldBlock => {
                    "O computador não respondeu. O firewall dele pode estar bloqueando o BeCopy".into()
                }
                _ => format!("A conexão caiu: {e}"),
            },
            NetError::Refused(r) => match r {
                Refusal::NotFound => "não encontrado no outro computador",
                Refusal::Denied => "o outro computador não tem permissão para ler",
                Refusal::Changed => "o arquivo mudou durante a cópia",
                Refusal::Failed => "o outro computador não conseguiu ler",
            }
            .into(),
        }
    }
    /// A conexão se perdeu, e tentar de novo pode resolver?
    pub(crate) fn is_connection(&self) -> bool {
        matches!(self, NetError::Io(_) | NetError::Protocol)
    }
}

/// Nome deste computador na rede, como "sala.becopy".
pub fn computer_name() -> String {
    let raw = if cfg!(windows) {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    } else {
        ["/proc/sys/kernel/hostname", "/etc/hostname"]
            .iter()
            .find_map(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default()
    };
    clean_name(&raw).unwrap_or_else(|| "computador".into()) + SUFFIX
}
/// Primeira parte de um nome de computador, em minúsculas. `None` se não sobrar nada.
fn clean_name(raw: &str) -> Option<String> {
    let first = raw.trim().split('.').next()?;
    let name: String = first
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            '_' | ' ' => Some('-'),
            c => (c.is_alphanumeric() || c == '-').then_some(c),
        })
        .take(63)
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Endereço de rede local? Quem vem de fora é ignorado, mesmo que o roteador deixe passar.
fn is_local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => a.is_private() || a.is_loopback() || a.is_link_local(),
        IpAddr::V6(a) => a.is_loopback() || a.is_unicast_link_local() || a.is_unique_local(),
    }
}

/// Um nome recebido pela rede pode virar um arquivo aqui? Barra, `..` e nomes especiais do Windows
/// levariam a gravação para outro lugar.
pub(crate) fn safe_name(name: &str) -> bool {
    let plain = !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0']);
    plain && (!cfg!(windows) || safe_on_windows(name))
}
fn safe_on_windows(name: &str) -> bool {
    const DEVICES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    let base = name.split('.').next().unwrap_or(name).trim_end().to_uppercase();
    // COM1 a COM9 e LPT1 a LPT9, também com os algarismos sobrescritos.
    let port = ["COM", "LPT"].iter().any(|p| {
        base.strip_prefix(p).is_some_and(|n| {
            n.chars().count() == 1 && n.chars().all(|c| c.is_ascii_digit() || "¹²³".contains(c))
        })
    });
    !name.contains(|c: char| c.is_control() || "<>:\"/\\|?*".contains(c))
        && !name.ends_with(['.', ' '])
        && !DEVICES.contains(&base.as_str())
        && !port
}

/// Bytes aleatórios do sistema.
fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut b = [0; N];
    getrandom::fill(&mut b).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(clean_name("PC_da Sala.local\n").as_deref(), Some("pc-da-sala"));
        assert_eq!(clean_name(" .x"), None);
        for bad in ["", ".", "..", "a/b", "a\0"] {
            assert!(!safe_name(bad), "{bad:?}");
        }
        for bad in ["a\\b", "c:x", "a:b", "nul", "Con.txt", "COM1", "lpt¹.x", "fim.", "fim ", "a\n", "a?"] {
            assert!(!safe_on_windows(bad), "{bad:?}");
        }
        for good in ["a.txt", "ação (2).jpg", "console", "com10", ".git", "..x"] {
            assert!(safe_name(good) && safe_on_windows(good), "{good:?}");
        }
    }

    #[test]
    fn only_local_addresses() {
        for ip in ["192.168.0.9", "10.1.1.1", "172.20.0.1", "127.0.0.1", "169.254.3.3", "::ffff:10.0.0.1"] {
            assert!(is_local(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "::ffff:8.8.8.8", "2001:db8::1"] {
            assert!(!is_local(ip.parse().unwrap()), "{ip}");
        }
    }
}
