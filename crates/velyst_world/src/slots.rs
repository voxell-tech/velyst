use std::collections::HashMap;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bevy_ecs::change_detection::Tick;
use bevy_ecs::resource::Resource;
use typst::diag::{FileError, FileResult};
use typst::foundations::Bytes;
use typst::syntax::{FileId, Source, VirtualRoot};

use crate::packages::package_dir;
use crate::{TypstPackages, VelystFiles};

/// Cache of the files Typst has read. After
/// [`TypstFileSlots::reset`], the next compile rereads each file and
/// updates its source if the contents changed.
///
/// Clones share the cache, so the app and compiles on other threads
/// ([`OwnedTypstWorld`](crate::OwnedTypstWorld)) read each file once.
#[derive(Resource, Default, Clone)]
pub struct TypstFileSlots {
    // Typst reads files through `&self`.
    slots: Arc<Mutex<HashMap<FileId, FileSlot>>>,
    /// The change tick of [`VelystFiles`] as of the last compile.
    files_seen: Arc<Mutex<Option<Tick>>>,
}

impl TypstFileSlots {
    pub fn reset(&self) {
        for slot in self.slots.lock().unwrap().values_mut() {
            slot.reset();
        }
    }

    /// Resets the slots if [`VelystFiles`] changed at
    /// `files_changed`, after the last compile observed it.
    pub(crate) fn reset_if_files_changed(&self, files_changed: Tick) {
        let mut seen = self.files_seen.lock().unwrap();
        if *seen != Some(files_changed) {
            *seen = Some(files_changed);
            self.reset();
        }
    }

    /// Retains `source`, as evaluated, for locating diagnostics from
    /// later compiles. Imports of its file still read the file.
    pub(crate) fn retain_evaluated(&self, source: Source) {
        let id = source.id();
        self.with_slot(id, |slot| slot.evaluated = Some(source));
    }

    pub(crate) fn evaluated(&self, id: FileId) -> Option<Source> {
        self.with_slot(id, |slot| slot.evaluated.clone())
    }

    /// The source of `id`'s file.
    pub(crate) fn source(
        &self,
        id: FileId,
        files: &VelystFiles,
        project_root: &Path,
        packages: &TypstPackages,
    ) -> FileResult<Source> {
        let version = files.version();
        let cached =
            self.with_slot(id, |slot| slot.source.cached(version));
        if let Some(source) = cached {
            return source;
        }
        let read = read_file(files, project_root, id, packages);
        self.with_slot(id, |slot| {
            slot.source.store(read, version, |data, prev| {
                let text = decode_utf8(data.as_slice())?;
                if let Some(mut prev) = prev {
                    prev.replace(text);
                    Ok(prev)
                } else {
                    Ok(Source::new(id, text.into()))
                }
            })
        })
    }

    /// The bytes of `id`'s file.
    pub(crate) fn file(
        &self,
        id: FileId,
        files: &VelystFiles,
        project_root: &Path,
        packages: &TypstPackages,
    ) -> FileResult<Bytes> {
        let version = files.version();
        if let Some(bytes) =
            self.with_slot(id, |slot| slot.file.cached(version))
        {
            return bytes;
        }
        let read = read_file(files, project_root, id, packages);
        self.with_slot(id, |slot| {
            slot.file.store(read, version, |data, _| Ok(data))
        })
    }

    /// Runs `f` on `id`'s slot, holding the lock only while `f` runs
    /// so compiles on other threads can read files concurrently.
    fn with_slot<T>(
        &self,
        id: FileId,
        f: impl FnOnce(&mut FileSlot) -> T,
    ) -> T {
        let mut slots = self.slots.lock().unwrap();
        f(slots.entry(id).or_default())
    }
}

/// Cached data for one file id: its parsed source, its bytes, or
/// both.
#[derive(Default)]
struct FileSlot {
    source: SlotCell<Source>,
    file: SlotCell<Bytes>,
    /// The source last evaluated for this file.
    evaluated: Option<Source>,
}

impl FileSlot {
    fn reset(&mut self) {
        self.source.reset();
        self.file.reset();
    }
}

/// Data derived from a file, with a hash of the contents it was
/// derived from.
struct SlotCell<T> {
    data: Option<FileResult<T>>,
    fingerprint: u128,
    /// Whether the file has been read since the last reset.
    read: bool,
    /// The [`VelystFiles`] version the data was read from.
    files_version: u64,
}

impl<T> Default for SlotCell<T> {
    fn default() -> Self {
        Self {
            data: None,
            fingerprint: 0,
            read: false,
            files_version: 0,
        }
    }
}

impl<T: Clone> SlotCell<T> {
    fn reset(&mut self) {
        self.read = false;
    }

    /// The cached data, if the file has been read since the last
    /// reset from [`VelystFiles`] at `files_version`.
    fn cached(&self, files_version: u64) -> Option<FileResult<T>> {
        (self.read && self.files_version == files_version)
            .then(|| self.data.clone())
            .flatten()
    }

    /// Stores what `make` derives from `read`, made from
    /// [`VelystFiles`] at `files_version`, or reuses the previous
    /// result if the contents are unchanged. If another thread stored
    /// a result from the same version since the last reset, that
    /// result is kept, so every compile until the next reset sees one
    /// version of the file. A read from an older version than the
    /// cached one is returned without being stored.
    fn store(
        &mut self,
        read: FileResult<Bytes>,
        files_version: u64,
        make: impl FnOnce(Bytes, Option<T>) -> FileResult<T>,
    ) -> FileResult<T> {
        if let Some(kept) = self.cached(files_version) {
            return kept;
        }
        if self.read && files_version < self.files_version {
            return read.and_then(|data| make(data, None));
        }
        self.read = true;
        self.files_version = files_version;
        let fingerprint = typst::utils::hash128(&read);
        if mem::replace(&mut self.fingerprint, fingerprint)
            == fingerprint
            && let Some(data) = &self.data
        {
            return data.clone();
        }
        let prev = self.data.take().and_then(Result::ok);
        let value = read.and_then(|data| make(data, prev));
        self.data = Some(value.clone());
        value
    }
}

/// Reads `id`'s file, downloading its package first if needed.
fn read_file(
    files: &VelystFiles,
    project_root: &Path,
    id: FileId,
    packages: &TypstPackages,
) -> FileResult<Bytes> {
    system_path(files, project_root, id, packages)
        .and_then(|path| read(files, &path))
}

/// Resolves the path of a file id on the system, downloading a
/// package if necessary.
fn system_path(
    files: &VelystFiles,
    project_root: &Path,
    id: FileId,
    packages: &TypstPackages,
) -> FileResult<PathBuf> {
    let root = if let VirtualRoot::Package(spec) = id.root() {
        package_dir(files, spec, packages)?
    } else {
        project_root.to_path_buf()
    };

    // Join the path to the root. If it tries to escape, deny
    // access. Note: It can still escape via symlinks.
    id.vpath()
        .realize(&root)
        .map_err(|_| FileError::AccessDenied)
}

/// Read a file.
fn read(files: &VelystFiles, path: &Path) -> FileResult<Bytes> {
    if files.is_dir(path) {
        Err(FileError::IsDirectory)
    } else {
        files.read(path).map_err(|e| FileError::from_io(e, path))
    }
}

/// Decode UTF-8 with an optional BOM.
pub(crate) fn decode_utf8(buf: &[u8]) -> FileResult<&str> {
    // Remove UTF-8 BOM.
    Ok(std::str::from_utf8(
        buf.strip_prefix(b"\xef\xbb\xbf").unwrap_or(buf),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stores `text` as the file's bytes and returns the bytes `cell`
    /// holds.
    fn store(cell: &mut SlotCell<Bytes>, text: &str) -> Vec<u8> {
        let read = Ok(Bytes::new(text.as_bytes().to_vec()));
        cell.store(read, 0, |data, _| Ok(data)).unwrap().to_vec()
    }

    #[test]
    fn the_first_read_since_a_reset_stands() {
        let mut cell = SlotCell::default();

        // Two threads read the file before either stored it, and the
        // file changed in between.
        assert_eq!(store(&mut cell, "old"), b"old");
        assert_eq!(store(&mut cell, "new"), b"old");

        cell.reset();
        assert_eq!(store(&mut cell, "new"), b"new");
    }

    #[test]
    fn a_read_from_older_files_does_not_reach_newer_compiles() {
        use typst::syntax::{RootedPath, VirtualPath};

        let root = Path::new("/project");
        let id = FileId::new(RootedPath::new(
            VirtualRoot::Project,
            VirtualPath::new("answer.typ").unwrap(),
        ));
        let packages = TypstPackages::default();
        let bytes = |text: &str| Bytes::new(text.as_bytes().to_vec());
        let mut older = VelystFiles::default();
        older.insert(root.join("answer.typ"), bytes("1"));
        let mut newer = older.clone();
        newer.insert(root.join("answer.typ"), bytes("2"));

        // A compile holding the older files reads after the reset
        // that followed the change.
        let slots = TypstFileSlots::default();
        slots.reset();
        let read =
            |files| slots.file(id, files, root, &packages).unwrap();
        assert_eq!(read(&older), bytes("1"));
        assert_eq!(read(&newer), bytes("2"));
        assert_eq!(read(&older), bytes("1"));
        assert_eq!(read(&newer), bytes("2"));
    }
}
