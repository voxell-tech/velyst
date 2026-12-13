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

/// What has been read for each file. In the first compile after
/// [`TypstFileSlots::reset`], each file is read again and its source
/// updated if it changed.
///
/// A clone shares what has been read, so compiles on other threads
/// ([`OwnedTypstWorld`](crate::OwnedTypstWorld)) and the app read
/// each file once between them.
#[derive(Resource, Default, Clone)]
pub struct TypstFileSlots {
    // Typst reads files through `&self`.
    slots: Arc<Mutex<HashMap<FileId, FileSlot>>>,
    /// When [`VelystFiles`] had last changed as of the last compile.
    files_seen: Arc<Mutex<Option<Tick>>>,
}

impl TypstFileSlots {
    pub fn reset(&self) {
        for slot in self.slots.lock().unwrap().values_mut() {
            slot.reset();
        }
    }

    /// Resets the slots if [`VelystFiles`] changed at
    /// `files_changed`, after the last compile that saw it.
    pub(crate) fn see_files(&self, files_changed: Tick) {
        let mut seen = self.files_seen.lock().unwrap();
        if *seen != Some(files_changed) {
            *seen = Some(files_changed);
            self.reset();
        }
    }

    /// Keeps `source`, evaluated, to locate the diagnostics of later
    /// compiles in. Its file is still read as the file.
    pub(crate) fn keep_evaluated(&self, source: Source) {
        let id = source.id();
        self.slot(id, |slot| slot.evaluated = Some(source));
    }

    pub(crate) fn evaluated(&self, id: FileId) -> Option<Source> {
        self.slot(id, |slot| slot.evaluated.clone())
    }

    /// The source of `id`'s file.
    pub(crate) fn source(
        &self,
        id: FileId,
        files: &VelystFiles,
        project_root: &Path,
        packages: &TypstPackages,
    ) -> FileResult<Source> {
        let known = self.slot(id, |slot| slot.source.read_now());
        if let Some(source) = known {
            return source;
        }
        let read = read_file(files, project_root, id, packages);
        self.slot(id, |slot| {
            slot.source.keep(read, |data, prev| {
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
        if let Some(bytes) =
            self.slot(id, |slot| slot.file.read_now())
        {
            return bytes;
        }
        let read = read_file(files, project_root, id, packages);
        self.slot(id, |slot| slot.file.keep(read, |data, _| Ok(data)))
    }

    /// Runs `f` on `id`'s slot. The lock is held only for `f`, so
    /// compiles on other threads read their files meanwhile.
    fn slot<T>(
        &self,
        id: FileId,
        f: impl FnOnce(&mut FileSlot) -> T,
    ) -> T {
        let mut slots = self.slots.lock().unwrap();
        f(slots.entry(id).or_default())
    }
}

/// What has been read for one file id: as a source, as bytes, or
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

/// What was made from a file, with a hash of what it was made from.
struct SlotCell<T> {
    data: Option<FileResult<T>>,
    fingerprint: u128,
    /// Whether the file has been read since the last reset.
    read: bool,
}

impl<T> Default for SlotCell<T> {
    fn default() -> Self {
        Self {
            data: None,
            fingerprint: 0,
            read: false,
        }
    }
}

impl<T: Clone> SlotCell<T> {
    fn reset(&mut self) {
        self.read = false;
    }

    /// What was made from the file, when it has been read since the
    /// last reset.
    fn read_now(&self) -> Option<FileResult<T>> {
        self.read.then(|| self.data.clone()).flatten()
    }

    /// Keeps what `make` makes from `read`, or what was made before
    /// when the file is unchanged. Another thread may have read the
    /// file meanwhile; what it kept stands, so every compile until
    /// the next reset sees the file as it was first read.
    fn keep(
        &mut self,
        read: FileResult<Bytes>,
        make: impl FnOnce(Bytes, Option<T>) -> FileResult<T>,
    ) -> FileResult<T> {
        if let Some(kept) = self.read_now() {
            return kept;
        }
        self.read = true;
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

/// Reads `id`'s file, downloading its package first if need be.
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
fn decode_utf8(buf: &[u8]) -> FileResult<&str> {
    // Remove UTF-8 BOM.
    Ok(std::str::from_utf8(
        buf.strip_prefix(b"\xef\xbb\xbf").unwrap_or(buf),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keeps `text` as the file's bytes and gives back what `cell`
    /// holds.
    fn keep(cell: &mut SlotCell<Bytes>, text: &str) -> Vec<u8> {
        let read = Ok(Bytes::new(text.as_bytes().to_vec()));
        cell.keep(read, |data, _| Ok(data)).unwrap().to_vec()
    }

    #[test]
    fn the_first_read_since_a_reset_stands() {
        let mut cell = SlotCell::default();

        // Two threads read the file before either kept it, and it
        // changed in between.
        assert_eq!(keep(&mut cell, "old"), b"old");
        assert_eq!(keep(&mut cell, "new"), b"old");

        cell.reset();
        assert_eq!(keep(&mut cell, "new"), b"new");
    }
}
