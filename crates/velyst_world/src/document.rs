use std::collections::HashMap;
use std::sync::Arc;

use typst::diag::{FileError, FileResult, Warned};
use typst::foundations::{Bytes, Datetime, Duration};
use typst::syntax::{FileId, Source};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, World};
use typst_layout::PagedDocument;

use crate::slots::decode_utf8;
use crate::{Compiled, TypstWorld, compiled};

/// A whole Typst document: its main source, and files served ahead of
/// the world's, such as an app's generated sources and data.
#[derive(Clone)]
pub struct TypstDocument {
    pub main: Source,
    /// Served ahead of the world's files. A text file here is also
    /// imported as a source.
    pub files: HashMap<FileId, Bytes>,
    /// Reads the files that neither `files` nor the world has.
    // An `Arc` so documents and compiles on other threads share one
    // resolver and whatever it caches.
    pub resolver: Option<Arc<dyn FileResolver>>,
}

impl TypstDocument {
    /// A document of `main` alone.
    pub fn new(main: Source) -> Self {
        Self {
            main,
            files: HashMap::new(),
            resolver: None,
        }
    }
}

/// Reads files a [`TypstDocument`] imports that the world does not
/// have, such as files in an app's data folder. Reads run inside the
/// compile, which holds Typst's memoization cache: a read that blocks
/// also blocks `comemo::evict` until it returns.
pub trait FileResolver: Send + Sync {
    /// The bytes of `id`'s file, or `None` for a file it does not
    /// serve, which keeps the world's error.
    fn file(&self, id: FileId) -> Option<FileResult<Bytes>>;
}

impl TypstWorld<'_> {
    /// Compiles `document` into pages. Diagnostics are located in the
    /// document's own files.
    pub fn compile(
        &self,
        document: &TypstDocument,
    ) -> Compiled<PagedDocument> {
        let world = DocumentWorld {
            world: self,
            document,
        };
        let Warned { output, warnings } =
            typst::compile::<PagedDocument>(&world);
        compiled(&world, output, warnings)
    }
}

/// A [`TypstWorld`] that serves a document's files ahead of its own,
/// and its resolver's for the files it does not have.
struct DocumentWorld<'w, 'p> {
    world: &'w TypstWorld<'p>,
    document: &'w TypstDocument,
}

impl DocumentWorld<'_, '_> {
    /// The resolver's file in place of `read`, if the world does not
    /// have it.
    fn or_resolved<T>(
        &self,
        id: FileId,
        read: FileResult<T>,
        make: impl FnOnce(Bytes) -> FileResult<T>,
    ) -> FileResult<T> {
        if let (Err(FileError::NotFound(_)), Some(resolver)) =
            (&read, &self.document.resolver)
            && let Some(resolved) = resolver.file(id)
        {
            return resolved.and_then(make);
        }
        read
    }
}

impl World for DocumentWorld<'_, '_> {
    fn library(&self) -> &LazyHash<Library> {
        self.world.library()
    }

    fn book(&self) -> &LazyHash<FontBook> {
        self.world.book()
    }

    fn main(&self) -> FileId {
        self.document.main.id()
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        let parse = |bytes: Bytes| {
            Ok(Source::new(id, decode_utf8(&bytes)?.into()))
        };
        if id == self.main() {
            return Ok(self.document.main.clone());
        }
        if let Some(bytes) = self.document.files.get(&id) {
            return parse(bytes.clone());
        }
        self.or_resolved(id, self.world.source(id), parse)
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        if id == self.main() {
            let text = self.document.main.text();
            return Ok(Bytes::from_string(text.to_owned()));
        }
        if let Some(bytes) = self.document.files.get(&id) {
            return Ok(bytes.clone());
        }
        self.or_resolved(id, self.world.file(id), Ok)
    }

    fn font(&self, index: usize) -> Option<Font> {
        self.world.font(index)
    }

    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        self.world.today(offset)
    }
}
