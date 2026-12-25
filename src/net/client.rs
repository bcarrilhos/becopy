//! Lê as pastas de outro computador.

use super::channel::{self, Channel, Credentials, RECORD_MAX};
use super::server::{DATA, END, HEADER, ITEMS, LIST, READ, REFUSED};
use super::{NetError, Refusal};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

const CONNECT: Duration = Duration::from_secs(6);
/// Um HD parado do outro lado pode levar vários segundos para responder.
const PATIENCE: Duration = Duration::from_secs(30);
/// Limite de itens em uma pasta, para um servidor com defeito não esgotar a memória.
const ITEMS_MAX: usize = 5_000_000;

/// Nome e endereço de um computador.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    pub name: String,
    pub address: SocketAddr,
}

/// Um computador e a senha dele. Cada thread abre a própria conexão com [`Remote::connect`].
pub struct Remote {
    pub host: Host,
    credentials: Credentials,
}
impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.host.fmt(f)
    }
}
impl Remote {
    pub fn new(host: Host, password: Option<String>) -> Remote {
        Remote { host, credentials: Credentials::new(password) }
    }
    pub fn connect(&self) -> Result<Connection, NetError> {
        let stream = TcpStream::connect_timeout(&self.host.address, CONNECT)?;
        let channel = channel::connect(stream, &self.credentials)?;
        channel.set_patience(PATIENCE)?;
        Ok(Connection { channel })
    }
}

/// Um item de uma pasta de outro computador. O nome ainda não passou por `safe_name`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    /// Nanossegundos desde 1970.
    pub modified: i64,
}
#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub items: Vec<Item>,
    /// Itens que o outro computador não pode enviar, como links.
    pub omitted: u32,
}
/// Tamanho e data de um arquivo no momento em que foi aberto.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Header {
    pub size: u64,
    pub modified: i64,
}

/// Uma conexão, que faz um pedido por vez. Depois de um erro que não seja [`NetError::Refused`], ou
/// de uma leitura parada no meio, ela não serve mais.
pub struct Connection {
    channel: Channel,
}
impl Connection {
    fn ask(&mut self, kind: u8, path: &str, offset: u64) -> Result<(), NetError> {
        let request = [&offset.to_le_bytes(), path.as_bytes()].concat();
        Ok(self.channel.send(kind, &request)?)
    }
    /// Próxima parte da resposta.
    fn answer(&mut self) -> Result<(u8, &[u8]), NetError> {
        match self.channel.receive(RECORD_MAX)? {
            (REFUSED, why) => {
                Err(NetError::Refused(Refusal::from_byte(why.first().copied().unwrap_or_default())))
            }
            x => Ok(x),
        }
    }
    /// Lista uma pasta. O caminho vazio lista as pastas compartilhadas. Pastas primeiro, por nome.
    pub fn list(&mut self, path: &str) -> Result<Listing, NetError> {
        self.ask(LIST, path, 0)?;
        let mut l = Listing::default();
        loop {
            match self.answer()? {
                (ITEMS, mut data) => {
                    while !data.is_empty() {
                        l.items.push(read_item(&mut data).ok_or(NetError::Protocol)?);
                    }
                    if l.items.len() > ITEMS_MAX {
                        return Err(NetError::Protocol);
                    }
                }
                (END, n) => {
                    l.omitted = u32::from_le_bytes(n.try_into().map_err(|_| NetError::Protocol)?);
                    break;
                }
                _ => return Err(NetError::Protocol),
            }
        }
        l.items.sort_by_cached_key(|i| (!i.dir, i.name.to_lowercase()));
        Ok(l)
    }
    /// Começa a ler um arquivo. Depois, chame [`Connection::next`] até `None`.
    pub(crate) fn open(&mut self, path: &str, offset: u64) -> Result<Header, NetError> {
        self.ask(READ, path, offset)?;
        match self.answer()? {
            (HEADER, h) if h.len() == 16 => {
                let (size, modified) = h.split_at(8);
                Ok(Header {
                    size: u64::from_le_bytes(size.try_into().expect("8 bytes")),
                    modified: i64::from_le_bytes(modified.try_into().expect("8 bytes")),
                })
            }
            _ => Err(NetError::Protocol),
        }
    }
    /// Próximo pedaço do arquivo. `None` = acabou, e ele não mudou durante a leitura.
    pub(crate) fn next(&mut self) -> Result<Option<&[u8]>, NetError> {
        match self.answer()? {
            (DATA, d) if !d.is_empty() => Ok(Some(d)),
            (END, _) => Ok(None),
            _ => Err(NetError::Protocol),
        }
    }
}
fn read_item(data: &mut &[u8]) -> Option<Item> {
    let (dir, rest) = data.split_first()?;
    let (size, rest) = rest.split_first_chunk::<8>()?;
    let (modified, rest) = rest.split_first_chunk::<8>()?;
    let (len, rest) = rest.split_first_chunk::<2>()?;
    let (name, rest) = rest.split_at_checked(u16::from_le_bytes(*len).into())?;
    *data = rest;
    Some(Item {
        name: std::str::from_utf8(name).ok()?.into(),
        dir: *dir != 0,
        size: u64::from_le_bytes(*size),
        modified: i64::from_le_bytes(*modified),
    })
}

/// Separa "sala.becopy/Fotos/2024" em computador e caminho. Aceita também barras do Windows.
pub fn split_address(text: &str) -> (String, String) {
    let text = text.trim().trim_matches('"').replace('\\', "/");
    let (host, path) = text.trim_start_matches('/').split_once('/').unwrap_or((text.trim_matches('/'), ""));
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    (host.into(), parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for (text, host, path) in [
            ("sala.becopy", "sala.becopy", ""),
            ("sala.becopy/", "sala.becopy", ""),
            (" sala/Fotos//2024/ ", "sala", "Fotos/2024"),
            ("\\\\sala.becopy\\Fotos", "sala.becopy", "Fotos"),
            ("\\\\sala", "sala", ""),
            ("192.168.0.2:80/a b", "192.168.0.2:80", "a b"),
            ("", "", ""),
        ] {
            assert_eq!(split_address(text), (host.into(), path.into()), "{text}");
        }
    }

    #[test]
    fn broken_items_are_refused() {
        let good = [&[1][..], &[0; 16], &2u16.to_le_bytes(), b"ab"].concat();
        assert_eq!(read_item(&mut &good[..]).unwrap().name, "ab");
        assert!((0..good.len()).all(|n| read_item(&mut &good[..n]).is_none()));
    }
}
