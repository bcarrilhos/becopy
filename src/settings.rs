//! Preferências da janela. Um arquivo de texto com uma linha por opção: nome, tabulação e valor.

use crate::disks::{Catalog, user_dir, write_whole};
use crate::{Dedup, Options, Profile};
use std::io;
use std::path::{Path, PathBuf};

/// O que fazer com as pastas de pacotes encontradas em uma cópia.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packages {
    Ask,
    Skip,
    Copy,
}
/// O que abrir quando o programa inicia junto com o Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Startup {
    Tray,
    Minimized,
    Window,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub packages: Packages,
    /// Ao mover, exclui da origem os pacotes que ficaram de fora. Só vale com `Packages::Skip`.
    pub purge: bool,
    /// Trata saídas de compilação como pacotes.
    pub builds: bool,
    pub dedup: Dedup,
    pub skip_installers: bool,
    /// Nomes ou curingas a deixar de fora, separados por ponto e vírgula.
    pub exclude: String,
    pub verify: bool,
    /// Uma cópia espera a outra terminar.
    pub queue: bool,
    /// O colar e o arrastar do Explorer usam o BeCopy.
    pub explorer: bool,
    /// Mostra os itens do BeCopy no botão direito do Explorer.
    pub explorer_menu: bool,
    /// Vale também para as cópias do Explorer o que `dedup` diz. Desligado, elas copiam tudo.
    pub explorer_dedup: bool,
    pub profile: Profile,
    pub startup: Startup,
    /// Mostra o gráfico e os detalhes na janela de andamento.
    pub details: bool,
    /// Itens visíveis no menu da bandeja, um bit para cada.
    pub tray_menu: u32,
    /// Já avisou que o programa continua na bandeja depois de fechar a janela.
    pub tray_notice: bool,
}
impl Default for Settings {
    fn default() -> Settings {
        Settings {
            packages: Packages::Ask,
            purge: false,
            builds: false,
            dedup: Dedup::Link,
            skip_installers: false,
            exclude: String::new(),
            verify: false,
            queue: true,
            explorer: false,
            explorer_menu: false,
            explorer_dedup: false,
            profile: Profile::Auto,
            startup: Startup::Tray,
            details: true,
            tray_menu: 0x1BF,
            tray_notice: false,
        }
    }
}

/// Nomes de cada valor no arquivo.
const PACKAGES: &[(&str, Packages)] =
    &[("ask", Packages::Ask), ("skip", Packages::Skip), ("copy", Packages::Copy)];
const DEDUP: &[(&str, Dedup)] = &[("copy", Dedup::Off), ("link", Dedup::Link), ("skip", Dedup::Skip)];
const PROFILE: &[(&str, Profile)] =
    &[("light", Profile::Light), ("auto", Profile::Auto), ("max", Profile::Max)];
const STARTUP: &[(&str, Startup)] =
    &[("tray", Startup::Tray), ("minimized", Startup::Minimized), ("window", Startup::Window)];
const SWITCH: &[(&str, bool)] = &[("on", true), ("off", false)];

fn name<T: PartialEq>(names: &[(&'static str, T)], value: T) -> &'static str {
    names.iter().find(|n| n.1 == value).map_or("", |n| n.0)
}
/// Um valor que não existe mantém o que estava.
fn set<T: Copy>(names: &[(&str, T)], text: &str, value: &mut T) {
    if let Some(n) = names.iter().find(|n| n.0 == text) {
        *value = n.1;
    }
}

impl Settings {
    /// Onde o arquivo fica para o usuário atual.
    pub fn default_path() -> Option<PathBuf> {
        Some(user_dir()?.join("settings.tsv"))
    }
    /// Lê o arquivo. O que faltar ou não fizer sentido fica no padrão.
    pub fn load(path: &Path) -> Settings {
        std::fs::read(path).map_or_else(
            |_| Settings::default(),
            |b| {
                let text = String::from_utf8_lossy(&b);
                Settings::decode(&text)
            },
        )
    }
    pub fn save(&self, path: &Path) -> io::Result<()> {
        write_whole(path, &self.encode())
    }

    /// Opções de uma cópia feita pela janela.
    pub fn options(&self, sources: Vec<PathBuf>, dest: PathBuf, move_files: bool) -> Options {
        let skip = self.packages != Packages::Copy;
        let known_disks = Catalog::default_path();
        let test_disks = known_disks.as_deref().is_some_and(|p| Catalog::load(p).is_ok_and(|c| c.auto_test));
        Options {
            sources,
            dest,
            move_files,
            verify: self.verify,
            profile: self.profile,
            dedup: self.dedup,
            skip_packages: skip,
            skip_builds: skip && self.builds,
            skip_installers: self.skip_installers,
            exclude: self
                .exclude
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(Into::into)
                .collect(),
            purge: move_files && self.purge && self.packages == Packages::Skip,
            known_disks,
            test_disks,
            ..Default::default()
        }
    }

    /// Opções de uma cópia feita pelo Explorer, que se comporta como a do Windows: nada fica de fora
    /// por nome, e os repetidos só são tratados se o usuário pedir.
    pub fn explorer_options(&self, sources: Vec<PathBuf>, dest: PathBuf, move_files: bool) -> Options {
        let dedup = if self.explorer_dedup { self.dedup } else { Dedup::Off };
        let like_windows = Settings { dedup, exclude: String::new(), skip_installers: false, ..self.clone() };
        like_windows.options(sources, dest, move_files)
    }

    fn encode(&self) -> String {
        let lines = [
            ("packages", name(PACKAGES, self.packages)),
            ("purge-packages", name(SWITCH, self.purge)),
            ("builds", name(SWITCH, self.builds)),
            ("duplicates", name(DEDUP, self.dedup)),
            ("skip-installers", name(SWITCH, self.skip_installers)),
            ("exclude", &self.exclude.replace(char::is_control, " ")),
            ("verify", name(SWITCH, self.verify)),
            ("queue", name(SWITCH, self.queue)),
            ("explorer", name(SWITCH, self.explorer)),
            ("explorer-menu", name(SWITCH, self.explorer_menu)),
            ("explorer-duplicates", name(SWITCH, self.explorer_dedup)),
            ("profile", name(PROFILE, self.profile)),
            ("startup", name(STARTUP, self.startup)),
            ("details", name(SWITCH, self.details)),
            ("tray-menu", &self.tray_menu.to_string()),
            ("tray-notice", name(SWITCH, self.tray_notice)),
        ];
        lines.iter().map(|(k, v)| format!("{k}\t{v}\n")).collect()
    }
    fn decode(text: &str) -> Settings {
        let mut s = Settings::default();
        for (key, value) in text.lines().filter_map(|l| l.split_once('\t')) {
            match key {
                "packages" => set(PACKAGES, value, &mut s.packages),
                "purge-packages" => set(SWITCH, value, &mut s.purge),
                "builds" => set(SWITCH, value, &mut s.builds),
                "duplicates" => set(DEDUP, value, &mut s.dedup),
                "skip-installers" => set(SWITCH, value, &mut s.skip_installers),
                "exclude" => s.exclude = value.into(),
                "verify" => set(SWITCH, value, &mut s.verify),
                "queue" => set(SWITCH, value, &mut s.queue),
                "explorer" => set(SWITCH, value, &mut s.explorer),
                "explorer-menu" => set(SWITCH, value, &mut s.explorer_menu),
                "explorer-duplicates" => set(SWITCH, value, &mut s.explorer_dedup),
                "profile" => set(PROFILE, value, &mut s.profile),
                "startup" => set(STARTUP, value, &mut s.startup),
                "details" => set(SWITCH, value, &mut s.details),
                "tray-menu" => s.tray_menu = value.parse().unwrap_or(s.tray_menu),
                "tray-notice" => set(SWITCH, value, &mut s.tray_notice),
                _ => {}
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_bad_values() {
        let s = Settings {
            packages: Packages::Skip,
            purge: true,
            dedup: Dedup::Skip,
            exclude: "*.iso; temp".into(),
            startup: Startup::Window,
            details: false,
            queue: false,
            explorer: true,
            explorer_menu: true,
            explorer_dedup: true,
            tray_menu: 5,
            ..Default::default()
        };
        assert_eq!(Settings::decode(&s.encode()), s);
        let odd = "packages\tx\nprofile\tmax\nlixo\ntray-menu\t-1\n";
        assert_eq!(Settings::decode(odd), Settings { profile: Profile::Max, ..Default::default() });
    }

    #[test]
    fn options_follow_the_choices() {
        let mut s = Settings { builds: true, purge: true, exclude: " a ;;b".into(), ..Default::default() };
        let o = s.options(vec![], "d".into(), true);
        // Com a pergunta ligada, excluir da origem depende da resposta.
        assert!(o.skip_packages && o.skip_builds && !o.purge && o.exclude == ["a", "b"]);
        s.packages = Packages::Skip;
        assert!(s.options(vec![], "d".into(), true).purge && !s.options(vec![], "d".into(), false).purge);
        let mut e = s.explorer_options(vec![], "d".into(), true);
        assert!(e.purge && e.exclude.is_empty() && e.dedup == Dedup::Off);
        s.explorer_dedup = true;
        e = s.explorer_options(vec![], "d".into(), true);
        assert_eq!(e.dedup, Dedup::Link);
        s.packages = Packages::Copy;
        let o = s.options(vec![], "d".into(), true);
        assert!(!o.skip_packages && !o.skip_builds && !o.purge);
    }
}
