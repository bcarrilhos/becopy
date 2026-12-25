//! Encontra os outros BeCopy da rede local.
//!
//! Quem procura manda uma pergunta para todos da rede, e quem está visível responde direto para ele.
//! Assim, um computador invisível não manda nada, e só quem responde precisa abrir o firewall.

use super::client::Host;
use super::{NetError, PORT, SUFFIX, clean_name, computer_name, is_local, random};
use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const QUESTION: &[u8; 8] = b"BeCopy?\x01";
const ANSWER: &[u8; 8] = b"BeCopy!\x01";
/// Quanto esperar pelas respostas. O Wi-Fi pode segurar um aviso por algumas centenas de ms.
const WAIT: Duration = Duration::from_millis(1500);
/// Repete a pergunta, porque avisos na rede podem se perder.
const REPEAT: Duration = Duration::from_millis(400);
const FOUND_MAX: usize = 500;

/// Um computador que respondeu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Computer {
    /// Como "sala.becopy".
    pub name: String,
    pub address: SocketAddr,
    /// O servidor de arquivos está ligado.
    pub sharing: bool,
    pub password: bool,
    id: [u8; 8],
}
impl Computer {
    /// É este mesmo programa?
    pub fn is_self(&self) -> bool {
        self.id == *ID
    }
}
/// Identifica este programa enquanto ele roda, para não aparecer na própria lista.
static ID: LazyLock<[u8; 8]> = LazyLock::new(|| random().unwrap_or_default());

/// O que responder a quem pergunta.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Presence {
    /// Porta do servidor de arquivos, se ligado.
    pub port: Option<u16>,
    pub password: bool,
}

/// Responde às perguntas até `stop`. Para acordar a espera, mande qualquer coisa para a porta.
pub(crate) fn respond(socket: &UdpSocket, stop: &AtomicBool, presence: impl Fn() -> Presence) {
    let name = computer_name();
    let mut b = [0; 64];
    while !stop.load(Relaxed) {
        let (n, from) = match socket.recv_from(&mut b) {
            Ok(x) => x,
            Err(_) => {
                // No Windows, a resposta que não chegou a alguém volta como erro na leitura seguinte.
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        if n != QUESTION.len() + 8 || !b.starts_with(QUESTION) || !is_local(from.ip()) {
            continue;
        }
        let p = presence();
        let mut a = ANSWER.to_vec();
        a.extend_from_slice(&b[QUESTION.len()..n]);
        a.extend_from_slice(&*ID);
        a.push(u8::from(p.port.is_some()) | u8::from(p.password) << 1);
        a.extend_from_slice(&p.port.unwrap_or(0).to_le_bytes());
        a.extend_from_slice(name.trim_end_matches(SUFFIX).as_bytes());
        let _ = socket.send_to(&a, from);
    }
}
fn read_answer(b: &[u8], nonce: &[u8; 8], from: SocketAddr) -> Option<Computer> {
    let b = b.strip_prefix(ANSWER)?.strip_prefix(nonce)?;
    let (id, b) = b.split_first_chunk::<8>()?;
    let (&[flags, low, high], name) = b.split_first_chunk::<3>()?;
    // O nome vem de fora: passa pela mesma limpeza do nosso.
    let name = clean_name(std::str::from_utf8(name).ok()?)? + SUFFIX;
    let port = u16::from_le_bytes([low, high]);
    let address = SocketAddr::new(from.ip(), port);
    Some(Computer { name, address, sharing: flags & 1 != 0 && port != 0, password: flags & 2 != 0, id: *id })
}

/// Endereço de cada placa de rede e para onde avisar todos que estão nela.
fn networks() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    let mut all = vec![(Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST)];
    #[cfg(not(target_os = "redox"))]
    for i in if_addrs::get_if_addrs().unwrap_or_default() {
        if let if_addrs::IfAddr::V4(a) = i.addr
            && !a.ip.is_loopback()
        {
            all.push((a.ip, a.broadcast.unwrap_or(Ipv4Addr::BROADCAST)));
        }
    }
    // Sem a lista das placas, o sistema escolhe uma. No Redox, não há como pedir a lista.
    if all.len() == 1 {
        all.push((Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST));
    }
    all
}

/// Procura os computadores visíveis. Leva cerca de um segundo e meio.
pub fn search() -> io::Result<Vec<Computer>> {
    let mut all = search_until(PORT, |_| false)?;
    all.sort_by(|a, b| (&a.name, a.address).cmp(&(&b.name, b.address)));
    Ok(all)
}
/// Procura até `enough` aceitar alguém, que então vem por último na lista.
fn search_until(port: u16, enough: impl Fn(&Computer) -> bool + Sync) -> io::Result<Vec<Computer>> {
    let nonce: [u8; 8] = random()?;
    let question = [&QUESTION[..], &nonce].concat();
    let found = Mutex::new((Vec::<Computer>::new(), HashSet::new()));
    let over = AtomicBool::new(false);
    let start = Instant::now();
    let ask = |own: Ipv4Addr, everyone: Ipv4Addr| -> io::Result<()> {
        // Uma pergunta por placa: sem isso, o sistema escolheria só uma, talvez a da VPN.
        let socket = UdpSocket::bind((own, 0))?;
        socket.set_broadcast(true)?;
        socket.set_read_timeout(Some(Duration::from_millis(50)))?;
        let mut asked = 0;
        let mut b = [0; 300];
        while start.elapsed() < WAIT && !over.load(Relaxed) {
            if asked < 3 && start.elapsed() >= REPEAT * asked {
                // Uma placa sem rede só não encontra ninguém.
                let _ = socket.send_to(&question, (everyone, port));
                asked += 1;
            }
            let Ok((n, from)) = socket.recv_from(&mut b) else { continue };
            let Some(c) = read_answer(&b[..n], &nonce, from).filter(|c| is_local(c.address.ip())) else {
                continue;
            };
            let mut f = found.lock().unwrap_or_else(|e| e.into_inner());
            if over.load(Relaxed) || f.0.len() >= FOUND_MAX || !f.1.insert(c.id) {
                continue; // já respondeu, por esta ou por outra placa
            }
            over.store(enough(&c), Relaxed);
            f.0.push(c);
        }
        Ok(())
    };
    let ask = &ask;
    std::thread::scope(|s| {
        for (own, everyone) in networks() {
            s.spawn(move || ask(own, everyone));
        }
    });
    Ok(found.into_inner().unwrap_or_else(|e| e.into_inner()).0)
}

/// Descobre para onde ligar: um IP, com ou sem porta, ou o nome de um computador visível.
pub fn resolve(host: &str) -> Result<Host, NetError> {
    let host = host.trim();
    let ip = host.parse::<IpAddr>().map(|ip| SocketAddr::new(ip, PORT));
    if let Ok(address) = host.parse::<SocketAddr>().or(ip) {
        return Ok(Host { name: host.into(), address });
    }
    let name = clean_name(host).ok_or(NetError::Unknown)? + SUFFIX;
    let found = search_until(PORT, |c| c.name == name && c.sharing)?;
    let c = found.into_iter().rfind(|c| c.name == name).ok_or(NetError::Unknown)?;
    if !c.sharing {
        return Err(io::Error::from(io::ErrorKind::ConnectionRefused).into());
    }
    Ok(Host { name: c.name, address: c.address })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn asks_and_answers() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = socket.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let server = std::thread::spawn(move || {
            respond(&socket, &stopped, || Presence { port: Some(99), password: true });
        });
        let found = search_until(to.port(), |_| true).unwrap();
        stop.store(true, Relaxed);
        UdpSocket::bind("127.0.0.1:0").unwrap().send_to(b"x", to).unwrap();
        server.join().unwrap();
        let [c] = &found[..] else { panic!("{found:?}") };
        assert!(c.name == computer_name() && c.sharing && c.password && c.is_self());
        assert_eq!(c.address, "127.0.0.1:99".parse().unwrap());
    }

    #[test]
    fn strange_answers_are_ignored() {
        let from = "10.0.0.2:5".parse().unwrap();
        let nonce = *b"12345678";
        let answer = |nonce: &[u8], name: &[u8]| [ANSWER, nonce, b"idididid", &[1, 9, 0], name].concat();
        let c = read_answer(&answer(&nonce, "../SALA".as_bytes()), &nonce, from);
        assert_eq!(c, None);
        assert_eq!(read_answer(&answer(&nonce, b"PC\x1b[2J"), &nonce, from).unwrap().name, "pc2j.becopy");
        assert_eq!(read_answer(&answer(b"xxxxxxxx", b"pc"), &nonce, from), None);
        assert_eq!(read_answer(ANSWER, &nonce, from), None);
    }
}
