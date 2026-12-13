use std::collections::HashMap;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bevy_ecs::change_detection::Tick;
use bevy_ecs::resource::Resource;
use typst::diag::{FileError, FileResult};
use typst::foundations::Bytes;
use typst::syntax::{FileId, Source, VirtualRoot};

use crate::packages::prepare_package;
use crate::{TypstPackageDownload, VelystFiles};

/// What has been read for each file. In the first compile after
/// [`TypstFileSlots::reset`], each file is read again and its source
/// updated if it changed.
#[derive(Resource, Default)]
pub struct TypstFileSlots {
    // Typst reads files through `&self`.
    slots: Mutex<HashMap<FileId, FileSlot>>,
    /// When [`VelystFiles`] had last changed as of the last compile.
    files_seen: Mutex<Option<Tick>>,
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
        self.with(source.id(), |slot| slot.evaluated = Some(source));
    }

    pub(crate) fn evaluated(&self, id: FileId) -> Option<Source> {
        self.with(id, |slot| slot.evaluated.clone())
    }

    pub(crate) fn with<T>(
        &self,
        id: FileId,
        f: impl FnOnce(&mut FileSlot) -> T,
    ) -> T {
        let mut slots = self.slots.lock().unwrap();
        f(slots.entry(id).or_insert_with(|| FileSlot::new(id)))
    }
}

/// Holds the processed data for a file ID.
///
/// Both fields can be populated if the file is both imported and
/// read().
pub(crate) struct FileSlot {
    /// The slot's file id.
    id: FileId,
    /// The lazily loaded and incrementally updated source file.
    source: SlotCell<Source>,
    /// The lazily loaded raw byte buffer.
    file: SlotCell<Bytes>,
    /// The source last evaluated for this file.
    evaluated: Option<Source>,
}

impl FileSlot {
    /// Create a new path slot.
    fn new(id: FileId) -> Self {
        Self {
            id,
            source: SlotCell::new(),
            file: SlotCell::new(),
            evaluated: None,
        }
    }

    /// Retrieve the source for this file.
    pub(crate) fn source(
        &mut self,
        files: &VelystFiles,
        project_root: &Path,
        download: &TypstPackageDownload,
    ) -> FileResult<Source> {
        self.source.get_or_init(
            files,
            || system_path(files, project_root, self.id, download),
            |data, prev| {
                let text = decode_utf8(data.as_slice())?;
                if let Some(mut prev) = prev {
                    prev.replace(text);
                    Ok(prev)
                } else {
                    Ok(Source::new(self.id, text.into()))
                }
            },
        )
    }

    /// Retrieve the file's bytes.
    pub(crate) fn file(
        &mut self,
        files: &VelystFiles,
        project_root: &Path,
        download: &TypstPackageDownload,
    ) -> FileResult<Bytes> {
        self.file.get_or_init(
            files,
            || system_path(files, project_root, self.id, download),
            |data, _| Ok(data),
        )
    }

    /// Reset the accessed state of the file.
    fn reset(&mut self) {
        self.source.reset();
        self.file.reset();
    }
}

/// Lazily processes data for a file.
struct SlotCell<T> {
    /// The processed data.
    data: Option<FileResult<T>>,
    /// A hash of the raw file contents / access error.
    fingerprint: u128,
    /// Whether the slot has been accessed in the current
    /// compilation.
    accessed: bool,
}

impl<T: Clone> SlotCell<T> {
    /// Creates a new, empty cell.
    fn new() -> Self {
        Self {
            data: None,
            fingerprint: 0,
            accessed: false,
        }
    }

    /// Reset the accessed state of the file.
    fn reset(&mut self) {
        self.accessed = false;
    }

    /// Gets the contents of the cell or initialize them.
    fn get_or_init(
        &mut self,
        files: &VelystFiles,
        path: impl FnOnce() -> FileResult<PathBuf>,
        f: impl FnOnce(Bytes, Option<T>) -> FileResult<T>,
    ) -> FileResult<T> {
        // If we accessed the file already in this compilation,
        // retrieve it.
        if mem::replace(&mut self.accessed, true)
            && let Some(data) = &self.data
        {
            return data.clone();
        }

        // Read and hash the file.
        let result = path().and_then(|p| read(files, &p));
        let fingerprint = typst::utils::hash128(&result);

        // If the file contents didn't change, yield the old processed
        // data.
        if mem::replace(&mut self.fingerprint, fingerprint)
            == fingerprint
            && let Some(data) = &self.data
        {
            return data.clone();
        }

        let prev = self.data.take().and_then(Result::ok);
        let value = result.and_then(|data| f(data, prev));
        self.data = Some(value.clone());

        value
    }
}

/// Resolves the path of a file id on the system, downloading a
/// package if necessary.
fn system_path(
    files: &VelystFiles,
    project_root: &Path,
    id: FileId,
    download: &TypstPackageDownload,
) -> FileResult<PathBuf> {
    let root = if let VirtualRoot::Package(spec) = id.root() {
        prepare_package(files, spec, download)?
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
