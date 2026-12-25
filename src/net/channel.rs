//! Conexão cifrada entre dois BeCopy.
//!
//! O aperto de mão usa SPAKE2: as duas pontas chegam à mesma chave só se souberem a mesma senha, e
//! quem escuta a rede não consegue testar senhas depois. Quem tenta entrar só testa uma por
//! conexão. Sem senha, o conteúdo ainda vai cifrado, mas qualquer um na rede pode se conectar.
//!
//! ```text
//! cliente -> MAGIC
//! servidor -> MAGIC, pede senha? (1), sal (16)
//! cliente -> SPAKE2 (33)
//! servidor -> SPAKE2 (33)
//! cliente -> registro cifrado CONFIRM
//! servidor -> resultado (1) e, se certo, registro cifrado CONFIRM
//! ```
//!
//! Depois disso, tudo são registros: tamanho (4 bytes) e conteúdo cifrado com ChaCha20-Poly1305. O
//! número de cada registro faz parte da cifra, então trocar, repetir ou cortar um é percebido.

use super::NetError;
use super::config::{Secret, derive};
use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce, Tag};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::Mutex;
use std::time::Duration;

/// O último byte é a versão do protocolo.
const MAGIC: [u8; 8] = *b"BeCopy\0\x01";
const CONFIRM: &[u8] = b"becopy ok";
/// Maior conteúdo de um registro.
pub const RECORD_MAX: usize = 256 * 1024;
const HEAD: usize = 4;
const TAG: usize = 16;
const SPAKE: usize = 33;
/// Tempo para completar o aperto de mão.
const HANDSHAKE: Duration = Duration::from_secs(10);

const ACCEPTED: u8 = 1;
const REJECTED: u8 = 0;
const BLOCKED: u8 = 2;

struct Half {
    cipher: ChaCha20Poly1305,
    counter: u64,
}
impl Half {
    fn new(key: &[u8]) -> Half {
        Half { cipher: ChaCha20Poly1305::new_from_slice(key).expect("chave de 32 bytes"), counter: 0 }
    }
    /// Cada registro usa um número novo. Repetir um quebraria a cifra.
    fn nonce(&mut self) -> Nonce {
        let mut n = Nonce::default();
        n[..8].copy_from_slice(&self.counter.to_le_bytes());
        self.counter += 1;
        n
    }
}

pub struct Channel {
    stream: TcpStream,
    send: Half,
    receive: Half,
    out: Vec<u8>,
    input: Vec<u8>,
}
impl Channel {
    fn new(stream: TcpStream, shared: &[u8], salt: &[u8; 16], server: bool) -> Channel {
        let mut keys = [0; 64];
        hkdf::Hkdf::<sha2::Sha256>::new(Some(salt), shared)
            .expand(b"becopy channel 1", &mut keys)
            .expect("64 bytes cabem no HKDF");
        let (client_key, server_key) = keys.split_at(32);
        let (mine, other) = if server { (server_key, client_key) } else { (client_key, server_key) };
        Channel {
            stream,
            send: Half::new(mine),
            receive: Half::new(other),
            out: Vec::new(),
            input: Vec::new(),
        }
    }
    /// Quanto esperar a outra ponta em cada leitura.
    pub fn set_patience(&self, read: Duration) -> io::Result<()> {
        self.stream.set_read_timeout(Some(read))?;
        self.stream.set_write_timeout(Some(Duration::from_secs(30)))
    }
    /// Envia um registro: um byte que diz o que é e o conteúdo.
    pub fn send(&mut self, kind: u8, data: &[u8]) -> io::Result<()> {
        assert!(data.len() < RECORD_MAX);
        let len = data.len() + 1;
        self.out.clear();
        self.out.extend_from_slice(&(len as u32).to_le_bytes());
        self.out.push(kind);
        self.out.extend_from_slice(data);
        let nonce = self.send.nonce();
        let (head, body) = self.out.split_at_mut(HEAD);
        let tag =
            self.send.cipher.encrypt_inout_detached(&nonce, head, body.into()).map_err(io::Error::other)?;
        self.out.extend_from_slice(&tag);
        self.stream.write_all(&self.out)
    }
    /// Recebe um registro de até `max` bytes de conteúdo.
    pub fn receive(&mut self, max: usize) -> io::Result<(u8, &[u8])> {
        let mut head = [0; HEAD];
        self.stream.read_exact(&mut head)?;
        let len = u32::from_le_bytes(head) as usize;
        if len == 0 || len > max.min(RECORD_MAX - 1) + 1 {
            return Err(ErrorKind::InvalidData.into());
        }
        self.input.resize(len + TAG, 0);
        self.stream.read_exact(&mut self.input)?;
        let nonce = self.receive.nonce();
        let (body, tag) = self.input.split_at_mut(len);
        let tag = Tag::try_from(&*tag).expect("tamanho fixo");
        self.receive
            .cipher
            .decrypt_inout_detached(&nonce, &head, (&mut *body).into(), &tag)
            .map_err(|_| io::Error::from(ErrorKind::InvalidData))?;
        Ok((body[0], &self.input[1..len]))
    }
    fn confirmed(&mut self) -> io::Result<bool> {
        match self.receive(CONFIRM.len()) {
            Ok((0, data)) => Ok(data == CONFIRM),
            Ok(_) => Ok(false),
            Err(e) if e.kind() == ErrorKind::InvalidData => Ok(false),
            Err(e) => Err(e),
        }
    }
}

fn identities() -> (Identity, Identity) {
    (Identity::new(b"becopy client"), Identity::new(b"becopy server"))
}
fn prepare(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(HANDSHAKE))?;
    stream.set_write_timeout(Some(HANDSHAKE))
}

/// Senha digitada pelo usuário. Guarda o hash da última vez, porque cada conexão precisa dele.
#[derive(Default)]
pub struct Credentials {
    password: Option<String>,
    last: Mutex<Option<Secret>>,
}
impl Credentials {
    pub fn new(password: Option<String>) -> Credentials {
        Credentials { password, last: Mutex::default() }
    }
    fn key(&self, salt: &[u8; 16]) -> Result<[u8; 32], NetError> {
        let password = self.password.as_ref().ok_or(NetError::PasswordNeeded)?;
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = last.as_ref().filter(|s| s.salt == *salt) {
            return Ok(s.key);
        }
        let key = derive(password, salt)?;
        *last = Some(Secret { salt: *salt, key });
        Ok(key)
    }
}

/// Lado de quem se conecta.
pub fn connect(mut stream: TcpStream, credentials: &Credentials) -> Result<Channel, NetError> {
    prepare(&stream)?;
    stream.write_all(&MAGIC)?;
    let mut hello = [0; MAGIC.len() + 1 + 16];
    stream.read_exact(&mut hello)?;
    if hello[..MAGIC.len()] != MAGIC {
        return Err(NetError::Protocol);
    }
    let salt: [u8; 16] = hello[MAGIC.len() + 1..].try_into().expect("tamanho fixo");
    let password = match hello[MAGIC.len()] {
        0 => Password::new(b""),
        _ => Password::new(credentials.key(&salt)?),
    };
    let (a, b) = identities();
    let (state, mine) = Spake2::<Ed25519Group>::start_a(&password, &a, &b);
    stream.write_all(&mine)?;
    let mut other = [0; SPAKE];
    stream.read_exact(&mut other)?;
    let shared = state.finish(&other).map_err(|_| NetError::Protocol)?;
    let mut c = Channel::new(stream, &shared, &salt, false);
    c.send(0, CONFIRM)?;
    let mut result = [0];
    c.stream.read_exact(&mut result)?;
    match result[0] {
        ACCEPTED if c.confirmed()? => Ok(c),
        ACCEPTED | REJECTED => Err(NetError::WrongPassword),
        BLOCKED => Err(NetError::Blocked),
        _ => Err(NetError::Protocol),
    }
}

/// Lado do servidor. `allow` diz se este endereço ainda pode tentar uma senha; é chamada uma vez, e
/// só se houver senha. `Ok(None)` = a senha estava errada.
pub fn accept(
    mut stream: TcpStream,
    secret: Option<&Secret>,
    allow: impl FnOnce() -> bool,
) -> io::Result<Option<Channel>> {
    prepare(&stream)?;
    let mut magic = [0; MAGIC.len()];
    stream.read_exact(&mut magic)?;
    if magic != MAGIC {
        return Err(ErrorKind::InvalidData.into());
    }
    let salt = secret.map_or_else(super::random, |s| Ok(s.salt))?;
    let mut hello = MAGIC.to_vec();
    hello.push(secret.is_some().into());
    hello.extend_from_slice(&salt);
    stream.write_all(&hello)?;
    let mut other = [0; SPAKE];
    stream.read_exact(&mut other)?;
    let password = secret.map_or(Password::new(b""), |s| Password::new(s.key));
    let (a, b) = identities();
    let (state, mine) = Spake2::<Ed25519Group>::start_b(&password, &a, &b);
    stream.write_all(&mine)?;
    let shared = state.finish(&other).map_err(|_| io::Error::from(ErrorKind::InvalidData))?;
    let mut c = Channel::new(stream, &shared, &salt, true);
    // A tentativa conta antes de se saber o resultado, para conexões simultâneas não escaparem.
    let allowed = secret.is_none() || allow();
    let right = c.confirmed()?;
    if !allowed || !right {
        c.stream.write_all(&[if allowed { REJECTED } else { BLOCKED }])?;
        return Ok(None);
    }
    c.stream.write_all(&[ACCEPTED])?;
    c.send(0, CONFIRM)?;
    Ok(Some(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Conecta um cliente a um servidor e devolve os dois resultados.
    fn meet(secret: Option<Secret>, password: Option<&str>) -> (Result<Channel, NetError>, Option<Channel>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let to = l.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            accept(l.accept().unwrap().0, secret.as_ref(), || true).ok().flatten()
        });
        let credentials = Credentials::new(password.map(Into::into));
        let client = connect(TcpStream::connect(to).unwrap(), &credentials);
        (client, server.join().unwrap())
    }

    #[test]
    fn same_password_opens_and_different_does_not() {
        let secret = Some(Secret::new("correta").unwrap());
        let (client, server) = meet(secret, Some("correta"));
        let (mut client, mut server) = (client.ok().unwrap(), server.unwrap());
        client.send(7, b"oi").unwrap();
        assert_eq!(server.receive(10).unwrap(), (7, &b"oi"[..]));
        let big = vec![5; RECORD_MAX - 1];
        let sender = std::thread::spawn(move || server.send(3, &big).unwrap());
        assert_eq!(client.receive(RECORD_MAX).unwrap().1.len(), RECORD_MAX - 1);
        sender.join().unwrap();

        let (client, server) = meet(secret, Some("errada"));
        assert!(matches!(client, Err(NetError::WrongPassword)) && server.is_none());
        let (client, server) = meet(secret, None);
        assert!(matches!(client, Err(NetError::PasswordNeeded)) && server.is_none());
        // Sem senha no servidor, a que o cliente lembra não atrapalha.
        assert!(meet(None, Some("qualquer")).0.is_ok());
    }

    #[test]
    fn altered_records_are_refused() {
        let (client, server) = meet(None, None);
        let (mut client, mut server) = (client.ok().unwrap(), server.unwrap());
        client.send(1, b"um").unwrap();
        // Alguém no meio repete o registro que acabou de passar.
        let again = client.out.clone();
        client.stream.write_all(&again).unwrap();
        assert!(server.receive(10).is_ok());
        assert_eq!(server.receive(10).unwrap_err().kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn nothing_readable_on_the_wire() {
        let (client, _server) = meet(None, None);
        let mut client = client.ok().unwrap();
        client.send(1, b"conteudo secreto").unwrap();
        assert!(!client.out.windows(8).any(|w| w == b"conteudo"));
    }
}
