//! Tudo o que define uma operação.

use crate::checksum::Algorithm;
use std::path::PathBuf;

/// O que fazer quando o arquivo já existe no destino.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Policy {
    /// Substitui só se o tamanho ou a data forem diferentes.
    #[default]
    Different,
    Skip,
    Overwrite,
    /// Substitui só se a origem for mais nova.
    Newer,
    /// Mantém os dois: o novo vira "nome (2).ext".
    KeepBoth,
}

/// Quanto da máquina o motor pode usar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Profile {
    Light,
    #[default]
    Auto,
    Max,
}

/// Arquivos repetidos (mesmo conteúdo) dentro da mesma operação.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Dedup {
    #[default]
    Off,
    /// Cria um hardlink para o primeiro. Editar um altera os outros.
    Link,
    Skip,
}

/// Tipo de disco. Define o tamanho dos blocos e o limite de threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disk {
    Ssd,
    Hdd,
    Usb,
    Net,
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub sources: Vec<PathBuf>,
    /// Pasta que recebe os itens. É criada se não existir.
    pub dest: PathBuf,
    /// Outras pastas que recebem os mesmos itens, ao mesmo tempo. Quem as usa é
    /// [`Plan::scan_all`](crate::Plan::scan_all).
    pub also: Vec<PathBuf>,
    /// Move em vez de copiar. Liga a conferência.
    pub move_files: bool,
    /// Relê o destino e compara com o que foi lido da origem.
    pub verify: bool,
    pub policy: Policy,
    pub profile: Profile,
    pub dedup: Dedup,
    /// Deixa de fora node_modules, .venv e afins.
    pub skip_packages: bool,
    /// Deixa de fora target, dist, bin/obj e afins.
    pub skip_builds: bool,
    /// Deixa de fora .msi, .deb, setup.exe e afins.
    pub skip_installers: bool,
    /// Nomes ou curingas a deixar de fora, como `*.iso`.
    pub exclude: Vec<String>,
    /// Ao mover, exclui da origem os pacotes que ficaram de fora. Definitivo.
    pub purge: bool,
    /// Cria só as pastas, sem os arquivos. Não vale ao mover.
    pub folders_only: bool,
    /// Copia também as permissões: a ACL e, se possível, o dono.
    pub permissions: bool,
    /// Lê de um instantâneo do disco os arquivos que outro programa prendeu. Só no Windows, e pede
    /// permissão de administrador se houver algum.
    pub locked_files: bool,
    /// Grava no destino um arquivo com o hash de cada arquivo copiado.
    pub checksum: Option<Algorithm>,
    /// Comando a rodar no fim (ver [`after::start`](crate::after::start)).
    pub after: Option<String>,
    /// Fixa o número de threads. `None` ajusta sozinho.
    pub threads: Option<usize>,
    /// Arquivo com as medidas dos discos (ver `disks::Catalog`). `None` não usa medida nenhuma.
    pub known_disks: Option<PathBuf>,
    /// Testa em segundo plano, durante a leitura das origens, os discos que não estão no arquivo.
    pub test_disks: bool,
}
