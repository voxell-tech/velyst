//! Where Velyst reads the files Typst asks for.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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
/// A file handed over or taken back is seen by the next compile:
/// loaded sources are evaluated again, as when one of them changes.
///
/// Clones share the same files.
#[derive(Resource, Default, Clone)]
pub struct VelystFiles {
    memory: Arc<RwLock<BTreeMap<PathBuf, Arc<[u8]>>>>,
    /// Goes up whenever a file is handed over or taken back.
    changes: Arc<AtomicU64>,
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
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    /// Takes back the file handed over at `path`. Returns whether
    /// there was one.
    pub fn remove(&self, path: impl AsRef<Path>) -> bool {
        let removed = self
            .memory
            .write()
            .unwrap()
            .remove(path.as_ref())
            .is_some();
        if removed {
            self.changes.fetch_add(1, Ordering::Relaxed);
        }
        removed
    }

    /// How many times a file has been handed over or taken back: when
    /// it moves, what Typst read may be out of date.
    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::Relaxed)
    }

    /// The bytes of the file at `path`.
    pub fn read(
        &self,
        path: impl AsRef<Path>,
    ) -> io::Result<Vec<u8>> {
        let path = path.as_ref();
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
    /// or one on disk. A file handed over at `path` makes it a file.
    pub fn is_dir(&self, path: impl AsRef<Path>) -> bool {
        let path = path.as_ref();
        // Paths order by component, so whatever is inside `path`
        // comes straight after it.
        let holds_files = {
            let memory = self.memory.read().unwrap();
            match memory.range(path.to_path_buf()..).next() {
                Some((file, _)) if file == path => return false,
                Some((file, _)) => file.starts_with(path),
                None => false,
            }
        };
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
    fn a_file_handed_over_where_a_folder_is_on_disk_is_a_file() {
        let files = VelystFiles::default();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        assert!(files.is_dir(&src));
        files.insert(src.clone(), b"a file".to_vec());
        assert!(!files.is_dir(&src));
        assert_eq!(files.read(&src).unwrap(), b"a file");
    }

    #[test]
    fn handing_over_and_taking_back_are_changes() {
        let files = VelystFiles::default();
        assert_eq!(files.changes(), 0);
        files.insert("a.typ", b"a".to_vec());
        assert_eq!(files.changes(), 1);
        assert!(!files.remove("b.typ"));
        assert_eq!(files.changes(), 1, "nothing was taken back");
        assert!(files.remove("a.typ"));
        assert_eq!(files.changes(), 2);
    }

    #[test]
    fn clones_share_their_files() {
        let files = VelystFiles::default();
        files.clone().insert("a.typ", b"a".to_vec());
        assert_eq!(files.read(Path::new("a.typ")).unwrap(), b"a");
    }
}
