//! Where Velyst reads the files Typst asks for.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use bevy::prelude::*;

/// The files Typst reads: those handed over with
/// [`VelystFiles::insert`] first, then the filesystem. A browser has
/// no filesystem, so there only the handed-over files exist.
///
/// Paths are the ones Typst's files resolve to: under
/// [`TypstRoot`](super::TypstRoot) for the project's files, and under
/// the package cache
/// ([`TypstPackageDownload`](super::TypstPackageDownload)) for
/// packages, so a package handed over there counts as cached.
///
/// Clones share the same files.
#[derive(Resource, Default, Clone)]
pub struct VelystFiles {
    memory: Arc<RwLock<BTreeMap<PathBuf, Arc<[u8]>>>>,
}

impl VelystFiles {
    /// Puts `bytes` at `path`, in place of any file there (one on
    /// disk included).
    pub fn insert(
        &self,
        path: impl Into<PathBuf>,
        bytes: impl Into<Arc<[u8]>>,
    ) {
        self.memory
            .write()
            .unwrap()
            .insert(path.into(), bytes.into());
    }

    /// Takes back the file handed over at `path`. Returns whether
    /// there was one.
    pub fn remove(&self, path: &Path) -> bool {
        self.memory.write().unwrap().remove(path).is_some()
    }

    /// The bytes of the file at `path`.
    pub fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        if let Some(bytes) = self.memory.read().unwrap().get(path) {
            return Ok(bytes.to_vec());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::fs::read(path)
        }
        #[cfg(target_arch = "wasm32")]
        {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "{} was not handed to Velyst",
                    path.display()
                ),
            ))
        }
    }

    /// Whether `path` is a folder: one that holds handed-over files,
    /// or one on disk.
    pub fn is_dir(&self, path: &Path) -> bool {
        let holds_files = self
            .memory
            .read()
            .unwrap()
            .range(path.to_path_buf()..)
            .next()
            .is_some_and(|(file, _)| {
                file != path && file.starts_with(path)
            });
        #[cfg(not(target_arch = "wasm32"))]
        let holds_files = holds_files || path.is_dir();
        holds_files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_handed_over_is_read_back() {
        let files = VelystFiles::default();
        files.insert("typst/lib.typ", b"#let x = 1".to_vec());
        assert_eq!(
            files.read(Path::new("typst/lib.typ")).unwrap(),
            b"#let x = 1"
        );
        assert_eq!(
            files
                .read(Path::new("typst/other.typ"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn its_folders_are_folders() {
        let files = VelystFiles::default();
        files.insert(
            "packages/preview/cetz/0.5.3/lib.typ",
            b"".to_vec(),
        );
        assert!(
            files.is_dir(Path::new("packages/preview/cetz/0.5.3"))
        );
        assert!(files.is_dir(Path::new("packages/preview")));
        assert!(!files.is_dir(Path::new(
            "packages/preview/cetz/0.5.3/lib.typ"
        )));
        assert!(
            !files.is_dir(Path::new("packages/preview/fletcher"))
        );
        // A name that only begins like the folder's isn't inside it.
        assert!(!files.is_dir(Path::new("packages/pre")));
    }

    #[test]
    fn a_file_handed_over_comes_before_the_disk_and_goes_back() {
        let files = VelystFiles::default();
        let manifest =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let on_disk = std::fs::read(&manifest).unwrap();
        files.insert(manifest.clone(), b"handed over".to_vec());
        assert_eq!(files.read(&manifest).unwrap(), b"handed over");
        assert!(files.remove(&manifest));
        assert_eq!(files.read(&manifest).unwrap(), on_disk);
        assert!(!files.remove(&manifest));
    }

    #[test]
    fn clones_share_their_files() {
        let files = VelystFiles::default();
        files.clone().insert("a.typ", b"a".to_vec());
        assert_eq!(files.read(Path::new("a.typ")).unwrap(), b"a");
    }
}
