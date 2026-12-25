//! Pastas de pacotes: reconhecer, medir e excluir.

use crate::paths::{matches, same_name};
use crate::plan::Found;
use crate::platform;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    /// Dependências baixadas, como node_modules.
    Deps,
    /// Saída de compilação, como target.
    Build,
}

/// Quando o nome da pasta basta e quando é preciso uma confirmação, para não confundir com uma
/// pasta comum de mesmo nome.
enum Marker {
    Always,
    /// Precisa haver um destes arquivos ao lado da pasta.
    Beside(&'static [&'static str]),
    /// Precisa haver este arquivo dentro da pasta.
    Inside(&'static str),
}
use Category::{Build, Deps};
use Marker::{Always, Beside, Inside};

const RULES: &[(&str, Category, Marker)] = &[
    ("node_modules", Deps, Always),
    ("bower_components", Deps, Always),
    ("jspm_packages", Deps, Always),
    (".pnpm-store", Deps, Always),
    (".npm", Deps, Always),
    (".yarn", Deps, Beside(&["package.json"])),
    ("__pycache__", Deps, Always),
    (".tox", Deps, Always),
    (".mypy_cache", Deps, Always),
    (".pytest_cache", Deps, Always),
    (".ruff_cache", Deps, Always),
    (".venv", Deps, Inside("pyvenv.cfg")),
    ("venv", Deps, Inside("pyvenv.cfg")),
    ("env", Deps, Inside("pyvenv.cfg")),
    ("vendor", Deps, Beside(&["composer.json", "go.mod", "Gemfile"])),
    ("Pods", Deps, Beside(&["Podfile"])),
    ("Carthage", Deps, Beside(&["Cartfile"])),
    (".gradle", Deps, Always),
    (".dart_tool", Deps, Always),
    (".nuget", Deps, Always),
    ("packages", Deps, Beside(&["packages.config", "*.sln"])),
    ("deps", Deps, Beside(&["mix.exs"])),
    (".terraform", Deps, Always),
    ("target", Build, Beside(&["Cargo.toml", "pom.xml", "build.sbt"])),
    ("bin", Build, Beside(&["*.csproj", "*.vbproj", "*.fsproj"])),
    ("obj", Build, Beside(&["*.csproj", "*.vbproj", "*.fsproj", "*.vcxproj"])),
    (
        "build",
        Build,
        Beside(&["build.gradle", "build.gradle.kts", "pubspec.yaml", "CMakeLists.txt", "package.json"]),
    ),
    ("dist", Build, Beside(&["package.json", "pyproject.toml", "setup.py"])),
    ("out", Build, Beside(&["package.json"])),
    (".next", Build, Always),
    (".nuxt", Build, Always),
    (".svelte-kit", Build, Always),
    (".turbo", Build, Always),
    (".parcel-cache", Build, Always),
    (".angular", Build, Always),
    ("_build", Build, Beside(&["mix.exs"])),
    (".vs", Build, Always),
];

const INSTALLERS: &[&str] = &[
    "*.msi",
    "*.msix",
    "*.msixbundle",
    "*.appx",
    "*.appxbundle",
    "*.msp",
    "*.msu",
    "*.cab",
    "*.dmg",
    "*.pkg",
    "*.deb",
    "*.rpm",
    "*.apk",
    "*setup*.exe",
    "*install*.exe",
];

/// Esta pasta é de pacotes? Só olha o disco quando o nome já combinou com uma regra.
pub fn classify(dir: &Path) -> Option<Category> {
    let is_file = |p: &Path| p.metadata().is_ok_and(|m| m.is_file());
    let beside = |f: &str| {
        let parent = dir.parent().unwrap_or(dir);
        if !f.contains('*') {
            return is_file(&parent.join(f));
        }
        fs::read_dir(parent)
            .is_ok_and(|d| d.flatten().any(|e| matches(&e.file_name(), f) && is_file(&e.path())))
    };
    classify_by(dir.file_name()?, beside, |f| is_file(&dir.join(f)))
}
/// As mesmas regras para uma pasta que não está neste computador. `beside` e `inside` dizem se há um
/// arquivo com este nome (ou curinga) ao lado ou dentro dela.
pub(crate) fn classify_by(
    name: &OsStr,
    beside: impl Fn(&str) -> bool,
    mut inside: impl FnMut(&str) -> bool,
) -> Option<Category> {
    RULES.iter().filter(|r| same_name(name, r.0)).find_map(|(_, category, marker)| {
        let hit = match marker {
            Always => true,
            Inside(file) => inside(file),
            Beside(files) => files.iter().any(|f| beside(f)),
        };
        hit.then_some(*category)
    })
}

pub(crate) fn is_installer(name: &OsStr) -> bool {
    INSTALLERS.iter().any(|p| matches(name, p))
}

/// Uma pasta de pacotes encontrada.
#[derive(Clone, Debug)]
pub struct Package {
    pub path: PathBuf,
    pub files: u64,
    pub bytes: u64,
}

/// Localiza as pastas de pacotes dentro de `root` e mede o tamanho. Não altera nada.
pub fn find(root: &Path, builds: bool, cancel: &AtomicBool) -> Vec<Package> {
    find_counting(root, builds, cancel, &Found::default())
}
/// Como [`find`], somando em `count` os arquivos dos pacotes que vai encontrando.
pub(crate) fn find_counting(root: &Path, builds: bool, cancel: &AtomicBool, count: &Found) -> Vec<Package> {
    let mut found = Vec::new();
    let mut queue = vec![root.to_path_buf()];
    while let Some(dir) = queue.pop() {
        if cancel.load(Relaxed) {
            break;
        }
        if classify(&dir).is_some_and(|c| c == Deps || builds) {
            let (files, bytes) = measure(&dir, cancel);
            count.add(files, bytes);
            found.push(Package { path: dir, files, bytes });
        } else {
            queue.extend(subdirs(&dir));
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}
/// Subpastas de verdade: links ficam de fora.
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
}
pub(crate) fn measure(top: &Path, cancel: &AtomicBool) -> (u64, u64) {
    let (mut files, mut bytes) = (0, 0);
    let mut queue = vec![top.to_path_buf()];
    while let Some(dir) = queue.pop() {
        if cancel.load(Relaxed) {
            break;
        }
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                queue.push(e.path());
            } else {
                files += 1;
                bytes += m.len();
            }
        }
    }
    (files, bytes)
}

/// Exclui uma pasta de pacotes. `true` se saiu inteira.
pub fn remove(dir: &Path, cancel: &AtomicBool, removed: &AtomicU64) -> bool {
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else { return false };
    let Ok(parent) = parent.canonicalize() else { return false };
    remove_tree(dir, &parent.join(name), cancel, removed)
}
/// Apaga uma árvore sem seguir links: de um link sai só o atalho, nunca o alvo. Além do tipo
/// informado pelo sistema, confere se o caminho real continua sendo o esperado (`real`).
fn remove_tree(dir: &Path, real: &Path, cancel: &AtomicBool, removed: &AtomicU64) -> bool {
    if dir.canonicalize().ok().as_deref() != Some(real) {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else { return false };
    let mut ok = true;
    for e in entries {
        if cancel.load(Relaxed) {
            return false;
        }
        let Ok(e) = e else { return false };
        let (path, Ok(meta)) = (e.path(), e.metadata()) else {
            ok = false;
            continue;
        };
        if meta.is_dir() {
            ok &= remove_tree(&path, &real.join(e.file_name()), cancel, removed);
        } else if platform::remove_entry(&path, &meta).is_ok() {
            removed.fetch_add(1, Relaxed);
        } else {
            ok = false;
        }
    }
    platform::remove_dir(dir).is_ok() && ok
}
