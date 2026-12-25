//! O que este computador mostra e compartilha. Tudo começa desligado e sem nenhuma pasta.

use super::random;
use crate::disks::{user_dir, write_whole};
use std::io;
use std::path::{Path, PathBuf};

/// Menor senha aceita.
pub const PASSWORD_MIN: usize = 6;

/// Hash da senha, com sal. A senha mesmo nunca é guardada.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Secret {
    pub(crate) salt: [u8; 16],
    pub(crate) key: [u8; 32],
}
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret")
    }
}
impl Secret {
    /// Demora alguns milésimos de propósito, para encarecer quem tente adivinhar.
    pub fn new(password: &str) -> io::Result<Secret> {
        let salt = random()?;
        Ok(Secret { salt, key: derive(password, &salt)? })
    }
}
/// O mesmo cálculo é feito nas duas pontas. Mudar os parâmetros quebra as senhas já guardadas.
pub(crate) fn derive(password: &str, salt: &[u8; 16]) -> io::Result<[u8; 32]> {
    let params = argon2::Params::new(19 * 1024, 2, 1, Some(32)).expect("parâmetros fixos e válidos");
    let argon = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut key = [0; 32];
    argon
        .hash_password_into(password.as_bytes(), salt, &mut key)
        .map_err(|e| io::Error::other(e.to_string()))?;
    Ok(key)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Aparece na lista dos outros computadores.
    pub visible: bool,
    /// Atende quem pede as pastas compartilhadas.
    pub serving: bool,
    /// `None` = quem estiver na rede entra sem senha.
    pub secret: Option<Secret>,
    pub folders: Vec<PathBuf>,
}
impl Config {
    pub fn default_path() -> Option<PathBuf> {
        Some(user_dir()?.join("network.tsv"))
    }
    /// Lê o arquivo. Se algo não fizer sentido, o servidor fica desligado: uma senha ilegível não
    /// pode virar "sem senha".
    pub fn load(path: &Path) -> Config {
        let Ok(b) = std::fs::read(path) else { return Config::default() };
        let c = String::from_utf8(b).ok().and_then(|t| Config::decode(&t));
        c.unwrap_or_default()
    }
    pub fn save(&self, path: &Path) -> io::Result<()> {
        write_whole(path, &self.encode())
    }
    /// Compartilha uma pasta. Repetida não entra de novo.
    pub fn add_folder(&mut self, folder: PathBuf) {
        if !self.folders.contains(&folder) {
            self.folders.push(folder);
        }
    }
    /// Nome com que cada pasta aparece para os outros, sem repetir.
    pub fn shares(&self) -> Vec<(String, PathBuf)> {
        let mut all: Vec<(String, PathBuf)> = Vec::new();
        for f in &self.folders {
            let plain = share_name(f);
            let mut name = plain.clone();
            let mut n = 2;
            while all.iter().any(|a| a.0.to_lowercase() == name.to_lowercase()) {
                name = format!("{plain} ({n})");
                n += 1;
            }
            all.push((name, f.clone()));
        }
        all
    }

    fn encode(&self) -> String {
        let switch = |on| if on { "on" } else { "off" };
        let mut t = format!("visible\t{}\nserving\t{}\n", switch(self.visible), switch(self.serving));
        if let Some(s) = &self.secret {
            t += &format!("password\t{}{}\n", hex(&s.salt), hex(&s.key));
        }
        // Uma pasta cujo nome não cabe em uma linha de texto não é guardada.
        let folders = self.folders.iter().filter_map(|f| f.to_str()).filter(|f| !f.contains(['\n', '\r']));
        folders.for_each(|f| t += &format!("folder\t{f}\n"));
        t
    }
    fn decode(text: &str) -> Option<Config> {
        let mut c = Config::default();
        for (key, value) in text.lines().filter_map(|l| l.split_once('\t')) {
            match key {
                "visible" => c.visible = value == "on",
                "serving" => c.serving = value == "on",
                "password" => {
                    let b = unhex(value)?;
                    let (salt, key) = b.split_at_checked(16)?;
                    c.secret = Some(Secret { salt: salt.try_into().ok()?, key: key.try_into().ok()? });
                }
                "folder" => c.folders.push(value.into()),
                _ => {}
            }
        }
        Some(c)
    }
}

/// A raiz de um disco não tem nome próprio.
fn share_name(folder: &Path) -> String {
    if let Some(n) = folder.file_name() {
        return n.to_string_lossy().into_owned();
    }
    let letter = folder.to_string_lossy().chars().find(char::is_ascii_alphabetic);
    letter.map_or("raiz".into(), |c| format!("Disco {}", c.to_ascii_uppercase()))
}
fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}
fn unhex(t: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<u8>> = t.chars().map(|c| c.to_digit(16).map(|d| d as u8)).collect();
    let digits = digits.filter(|d| d.len().is_multiple_of(2))?;
    Some(digits.chunks(2).map(|p| p[0] << 4 | p[1]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_closed_and_survives_the_file() {
        let c = Config::default();
        assert!(!c.visible && !c.serving && c.folders.is_empty());
        let c = Config {
            visible: true,
            serving: true,
            secret: Some(Secret::new("segredo").unwrap()),
            folders: vec!["/a/Fotos é".into(), "/b".into()],
        };
        let text = c.encode();
        assert_eq!(Config::decode(&text), Some(c));
        assert!(!text.contains("segredo"));
    }

    #[test]
    fn unreadable_password_never_means_open() {
        for bad in ["password\t", "password\tzz", "password\t00ff", "password\t0"] {
            assert_eq!(Config::decode(&format!("serving\ton\n{bad}\n")), None, "{bad}");
        }
    }

    #[test]
    fn share_names_do_not_repeat() {
        let c = Config {
            folders: vec!["/a/Fotos".into(), "/b/fotos".into(), "/".into()],
            ..Default::default()
        };
        let names: Vec<String> = c.shares().into_iter().map(|s| s.0).collect();
        assert_eq!(names, ["Fotos", "fotos (2)", "raiz"]);
    }
}
