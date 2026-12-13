use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bevy_ecs::resource::Resource;
use typst::foundations::Bytes;

/// The files Typst reads: files inserted with
/// [`VelystFiles::insert`], then the filesystem.
///
/// Paths are those Typst file ids resolve to: under
/// [`TypstRoot`](crate::TypstRoot) for project files, and under one of
/// the [`TypstPackages`](crate::TypstPackages) directories for package
/// files, so an inserted package counts as bundled or cached.
///
/// Clones share the inserted files until either is modified (copy on
/// write).
#[derive(Resource, Default, Clone)]
pub struct VelystFiles {
    inserted: Arc<BTreeMap<PathBuf, Bytes>>,
    /// Identifies these contents: every insert or removal takes a
    /// new value, unique across all instances.
    version: u64,
}

/// The next [`VelystFiles`] version.
static NEXT_VERSION: AtomicU64 = AtomicU64::new(1);

impl VelystFiles {
    /// Inserts `bytes` at `path`, overriding any file there,
    /// including one on disk.
    pub fn insert(&mut self, path: impl Into<PathBuf>, bytes: Bytes) {
        Arc::make_mut(&mut self.inserted).insert(path.into(), bytes);
        self.version = NEXT_VERSION.fetch_add(1, Ordering::Relaxed);
    }

    /// Removes the file inserted at `path`. Returns whether there was
    /// one.
    pub fn remove(&mut self, path: impl AsRef<Path>) -> bool {
        let path = path.as_ref();
        if !self.inserted.contains_key(path) {
            return false;
        }
        Arc::make_mut(&mut self.inserted).remove(path);
        self.version = NEXT_VERSION.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// The version of these contents, which [`TypstFileSlots`]
    /// tags its cache entries with.
    ///
    /// [`TypstFileSlots`]: crate::TypstFileSlots
    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    pub fn read(&self, path: impl AsRef<Path>) -> io::Result<Bytes> {
        let path = path.as_ref();
        if let Some(bytes) = self.inserted.get(path) {
            return Ok(bytes.clone());
        }
        // A browser has no filesystem.
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::fs::read(path).map(Bytes::new)
        }
        #[cfg(target_arch = "wasm32")]
        {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} was not inserted", path.display()),
            ))
        }
    }

    /// Whether `path` is a directory: one containing inserted files,
    /// or a directory on disk with no file inserted at that path.
    pub fn is_dir(&self, path: impl AsRef<Path>) -> bool {
        let path = path.as_ref();
        // Paths order by component, so whatever is inside `path`
        // comes straight after it.
        match self.inserted.range(path.to_path_buf()..).next() {
            Some((file, _)) if file == path => false,
            Some((file, _)) if file.starts_with(path) => true,
            _ => Self::is_dir_on_disk(path),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_dir_on_disk(path: &Path) -> bool {
        path.is_dir()
    }

    #[cfg(target_arch = "wasm32")]
    fn is_dir_on_disk(_: &Path) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(text: &str) -> Bytes {
        Bytes::new(text.as_bytes().to_vec())
    }

    #[test]
    fn a_folder_holds_what_is_handed_over_inside_it() {
        let mut files = VelystFiles::default();
        files
            .insert("packages/preview/cetz/0.5.3/lib.typ", bytes(""));
        assert!(files.is_dir("packages/preview/cetz/0.5.3"));
        assert!(files.is_dir("packages/preview"));
        assert!(!files.is_dir("packages/preview/cetz/0.5.3/lib.typ"));
        assert!(!files.is_dir("packages/preview/fletcher"));
        // A name that only begins like the folder's is not inside it.
        assert!(!files.is_dir("packages/pre"));
    }

    #[test]
    fn a_file_handed_over_comes_before_the_disk() {
        let mut files = VelystFiles::default();
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let manifest = crate_dir.join("Cargo.toml");
        let on_disk = std::fs::read(&manifest).unwrap();

        files.insert(manifest.clone(), bytes("handed over"));
        assert_eq!(
            files.read(&manifest).unwrap(),
            bytes("handed over")
        );
        assert!(files.remove(&manifest));
        assert_eq!(
            files.read(&manifest).unwrap(),
            Bytes::new(on_disk)
        );

        let src = crate_dir.join("src");
        files.insert(src.clone(), bytes("a file"));
        assert!(!files.is_dir(&src));
    }
}
