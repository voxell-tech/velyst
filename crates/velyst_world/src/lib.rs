//! Velyst's Typst world: file access, fonts, packages, the clock, and
//! compilation with diagnostics, built on `bevy_ecs` and `bevy_app`
//! only. [`VelystWorldPlugin`] inserts each part as a [`Resource`].
//! [`VelystWorld`] compiles with those resources inside a system,
//! [`TypstWorld`] compiles with borrowed references to them, and
//! [`OwnedTypstWorld`] holds owned handles to them for compiling on
//! another thread. [`TypstWorld::compile`] compiles a whole
//! [`TypstDocument`] whose own files are served ahead of the world's.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bevy_app::{App, Plugin, Update};
use bevy_derive::{Deref, DerefMut};
use bevy_ecs::change_detection::DetectChanges;
use bevy_ecs::resource::Resource;
use bevy_ecs::system::{Res, ResMut, SystemParam};
use chrono::{DateTime, Datelike, Local, Timelike};
use ecow::EcoVec;
use typst::comemo::Track;
use typst::diag::{
    FileResult, Severity, SourceDiagnostic, SourceResult,
};
use typst::engine::{Engine, Route, Sink, Traced};
use typst::foundations::{
    Bytes, Content, Datetime, Module, StyleChain,
};
use typst::introspection::EmptyIntrospector;
use typst::layout::{Frame, Region};
use typst::syntax::{FileId, Source};
use typst::text::{Font, FontBook};
use typst::utils::{LazyHash, Protected};
use typst::{Library, LibraryExt};

mod diagnostic;
mod document;
mod files;
mod fonts;
mod packages;
mod slots;
#[cfg(test)]
mod tests;

pub use diagnostic::{Diagnostic, Location};
pub use document::{FileResolver, TypstDocument};
pub use files::VelystFiles;
pub use fonts::{FontSlot, TypstFonts};
pub use packages::TypstPackages;
pub use slots::TypstFileSlots;
pub use typst_layout::PagedDocument;

/// Inserts the world's resources, keeping any the app already has,
/// and updates [`TypstDateTime`] once per second.
pub struct VelystWorldPlugin {
    /// The [`TypstRoot`] to insert.
    pub root: PathBuf,
    /// The [`TypstPackages`] to insert.
    pub packages: TypstPackages,
}

impl Default for VelystWorldPlugin {
    /// Uses `assets/` as the root, caches packages in
    /// `assets/typst_packages/`, and downloads missing packages in
    /// debug builds.
    fn default() -> Self {
        let root = PathBuf::from("assets");
        Self {
            packages: TypstPackages {
                bundled: Vec::new(),
                cache: Some(root.join("typst_packages")),
                download: cfg!(debug_assertions),
            },
            root,
        }
    }
}

impl Plugin for VelystWorldPlugin {
    fn build(&self, app: &mut App) {
        if !app.world().contains_resource::<TypstRoot>() {
            app.insert_resource(TypstRoot(self.root.clone()));
        }
        if !app.world().contains_resource::<TypstPackages>() {
            app.insert_resource(self.packages.clone());
        }
        app.init_resource::<TypstLibrary>()
            .init_resource::<TypstFonts>()
            .init_resource::<VelystFiles>()
            .init_resource::<TypstDateTime>()
            .init_resource::<TypstFileSlots>()
            .add_systems(Update, update_date_time);
    }
}

fn update_date_time(mut date_time: ResMut<TypstDateTime>) {
    let now = Local::now();
    // Typst datetimes have one-second resolution. Updating only when
    // the second changes avoids triggering change detection every
    // frame.
    if now.timestamp() != date_time.timestamp() {
        date_time.0 = now;
    }
}

/// The root directory of the project's files (files outside
/// packages).
#[derive(Resource, Deref, DerefMut, Debug, Clone)]
pub struct TypstRoot(pub PathBuf);

/// Typst's standard library, reference counted so compiles on other
/// threads share it.
#[derive(Resource, Deref, DerefMut, Clone)]
pub struct TypstLibrary(pub Arc<LazyHash<Library>>);

impl Default for TypstLibrary {
    fn default() -> Self {
        Self(Arc::new(LazyHash::new(Library::default())))
    }
}

/// The time `datetime.today()` returns. Every compile that reads this
/// resource sees the same value.
#[derive(Resource, Deref, DerefMut, Debug, Clone, Copy)]
pub struct TypstDateTime(pub DateTime<Local>);

impl Default for TypstDateTime {
    /// The current local time.
    fn default() -> Self {
        Self(Local::now())
    }
}

#[derive(SystemParam)]
pub struct VelystWorld<'w> {
    pub root: Res<'w, TypstRoot>,
    pub library: Res<'w, TypstLibrary>,
    pub fonts: Res<'w, TypstFonts>,
    pub files: Res<'w, VelystFiles>,
    pub date_time: Res<'w, TypstDateTime>,
    pub file_slots: Res<'w, TypstFileSlots>,
    pub packages: Res<'w, TypstPackages>,
}

impl VelystWorld<'_> {
    /// A borrowed Typst world over these resources. Invalidates the
    /// file cache if [`VelystFiles`] changed since the last compile.
    pub fn typst(&self) -> TypstWorld<'_> {
        self.file_slots
            .reset_if_files_changed(self.files.last_changed());
        TypstWorld {
            root: &self.root,
            library: &self.library,
            fonts: &self.fonts,
            files: &self.files,
            slots: &self.file_slots,
            packages: &self.packages,
            now: self.date_time.0,
        }
    }

    /// An owned Typst world over these resources, for compiling on
    /// another thread. Invalidates the file cache if [`VelystFiles`]
    /// changed since the last compile.
    pub fn to_owned_world(&self) -> OwnedTypstWorld {
        self.file_slots
            .reset_if_files_changed(self.files.last_changed());
        OwnedTypstWorld {
            root: self.root.to_path_buf(),
            library: self.library.clone(),
            fonts: self.fonts.clone(),
            files: self.files.clone(),
            slots: self.file_slots.clone(),
            packages: self.packages.clone(),
            now: self.date_time.0,
        }
    }

    /// Evaluates `source` into a module, logging its diagnostics.
    pub fn eval_source(&self, source: &Source) -> Option<Module> {
        self.typst().eval_source(source)
    }

    /// Lays `content` out in `region`, logging its diagnostics.
    pub fn layout_frame(
        &self,
        content: &Content,
        region: Region,
    ) -> Option<Frame> {
        self.typst().layout_frame(content, region)
    }
}

/// A Typst world that owns its resources, for compiling on another
/// thread. Its library, fonts, files and file cache are reference
/// counted handles to the app's resources, so files and fonts loaded
/// through it stay cached for later compiles.
#[derive(Clone)]
pub struct OwnedTypstWorld {
    pub root: PathBuf,
    pub library: TypstLibrary,
    pub fonts: TypstFonts,
    pub files: VelystFiles,
    pub slots: TypstFileSlots,
    pub packages: TypstPackages,
    pub now: DateTime<Local>,
}

impl OwnedTypstWorld {
    pub fn as_world(&self) -> TypstWorld<'_> {
        TypstWorld {
            root: &self.root,
            library: &self.library,
            fonts: &self.fonts,
            files: &self.files,
            slots: &self.slots,
            packages: &self.packages,
            now: self.now,
        }
    }
}

fn log(diagnostics: &[Diagnostic]) {
    for diagnostic in diagnostics {
        match diagnostic.severity {
            Severity::Error => tracing::error!("{diagnostic}"),
            Severity::Warning => tracing::warn!("{diagnostic}"),
        }
    }
}

/// The result of a compile: its output or the errors that stopped
/// it, plus the diagnostics that did not.
#[derive(Debug, Clone)]
pub struct Compiled<T> {
    pub output: Result<T, Vec<Diagnostic>>,
    /// Warnings, and in a layout, the errors Typst delays.
    pub diagnostics: Vec<Diagnostic>,
}

/// A Typst world over borrowed resources.
pub struct TypstWorld<'a> {
    pub root: &'a Path,
    pub library: &'a LazyHash<Library>,
    pub fonts: &'a TypstFonts,
    pub files: &'a VelystFiles,
    pub slots: &'a TypstFileSlots,
    pub packages: &'a TypstPackages,
    pub now: DateTime<Local>,
}

impl TypstWorld<'_> {
    /// Evaluates `source` into a module, logging its diagnostics.
    pub fn eval_source(&self, source: &Source) -> Option<Module> {
        let Compiled {
            output,
            diagnostics,
        } = self.eval(source);
        log(&diagnostics);
        output
            .inspect_err(|errors| {
                tracing::error!(
                    "Evaluation failed for {:?}!",
                    source.id()
                );
                log(errors);
            })
            .ok()
    }

    /// Lays `content` out in `region`, logging its diagnostics.
    pub fn layout_frame(
        &self,
        content: &Content,
        region: Region,
    ) -> Option<Frame> {
        let Compiled {
            output,
            diagnostics,
        } = self.layout(content, region);
        log(&diagnostics);
        output
            .inspect_err(|errors| {
                tracing::error!("Layout failed!");
                log(errors);
            })
            .ok()
    }

    /// Evaluates `source` into a module. The world retains `source`
    /// to locate diagnostics from later compiles.
    pub fn eval(&self, source: &Source) -> Compiled<Module> {
        self.slots.retain_evaluated(source.clone());
        let sources = SourceOverrides {
            world: self,
            main: Some(source),
            evaluated: false,
        };
        let world: &dyn typst::World = &sources;
        let mut sink = Sink::new();
        let output = typst_eval::eval(
            world.track(),
            world.library(),
            Traced::default().track(),
            sink.track_mut(),
            Route::default().track(),
            source,
        );
        compiled(world, output, sink.warnings())
    }

    pub fn layout(
        &self,
        content: &Content,
        region: Region,
    ) -> Compiled<Frame> {
        let world: &dyn typst::World = self;
        let styles = StyleChain::new(&world.library().styles);
        let introspector = EmptyIntrospector;
        let traced = Traced::default();
        let mut sink = Sink::new();

        // Relayout until all introspections stabilize, for at most
        // five attempts.
        // TODO: Implement the loop to support counter & states.
        let output = {
            // Clear delayed errors.
            sink.delayed();

            let mut engine = Engine {
                world: world.track(),
                library: world.library(),
                introspector: Protected::new(introspector.track()),
                traced: traced.track(),
                sink: sink.track_mut(),
                route: Route::default(),
            };

            let locator = typst::introspection::Locator::root();

            typst_layout::layout_frame(
                &mut engine,
                content,
                locator,
                styles,
                region,
            )
        };

        let mut diagnostics = sink.delayed();
        diagnostics.extend(sink.warnings());
        let sources = SourceOverrides {
            world: self,
            main: None,
            evaluated: true,
        };
        compiled(&sources, output, diagnostics)
    }
}

fn compiled<T>(
    world: &dyn typst::World,
    output: SourceResult<T>,
    diagnostics: EcoVec<SourceDiagnostic>,
) -> Compiled<T> {
    let diagnose = |diagnostics: &[SourceDiagnostic]| {
        diagnostics
            .iter()
            .map(|diagnostic| diagnostic::diagnose(world, diagnostic))
            .collect::<Vec<_>>()
    };
    Compiled {
        output: output.map_err(|errors| diagnose(&errors)),
        diagnostics: diagnose(&diagnostics),
    }
}

/// Source lookup that takes precedence over the world's files: the
/// source being evaluated, which overrides its file even while a
/// compile on another thread evaluates a different version, and, when
/// locating a layout's diagnostics, the sources evaluated earlier.
struct SourceOverrides<'w, 'p> {
    world: &'w TypstWorld<'p>,
    main: Option<&'w Source>,
    evaluated: bool,
}

impl typst::World for SourceOverrides<'_, '_> {
    fn library(&self) -> &LazyHash<Library> {
        self.world.library()
    }

    fn book(&self) -> &LazyHash<FontBook> {
        self.world.book()
    }

    fn main(&self) -> FileId {
        self.main.map_or_else(|| self.world.main(), Source::id)
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if let Some(main) = self.main.filter(|main| main.id() == id) {
            return Ok(main.clone());
        }
        if self.evaluated
            && let Some(source) = self.world.slots.evaluated(id)
        {
            return Ok(source);
        }
        self.world.source(id)
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.world.file(id)
    }

    fn font(&self, index: usize) -> Option<Font> {
        self.world.font(index)
    }

    fn today(
        &self,
        offset: Option<typst::foundations::Duration>,
    ) -> Option<Datetime> {
        self.world.today(offset)
    }
}

impl typst::World for TypstWorld<'_> {
    fn library(&self) -> &LazyHash<Library> {
        self.library
    }

    fn book(&self) -> &LazyHash<FontBook> {
        &self.fonts.book
    }

    fn main(&self) -> FileId {
        unreachable!()
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        self.slots.source(id, self.files, self.root, self.packages)
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.slots.file(id, self.files, self.root, self.packages)
    }

    fn font(&self, index: usize) -> Option<Font> {
        self.fonts.fonts[index].get()
    }

    fn today(
        &self,
        offset: Option<typst::foundations::Duration>,
    ) -> Option<Datetime> {
        let naive = match offset {
            None => self.now.naive_local(),
            Some(offset) => {
                self.now.naive_utc()
                    + chrono::Duration::seconds(
                        offset.seconds() as i64
                    )
            }
        };

        Datetime::from_ymd_hms(
            naive.year(),
            naive.month().try_into().ok()?,
            naive.day().try_into().ok()?,
            naive.hour().try_into().ok()?,
            naive.minute().try_into().ok()?,
            naive.second().try_into().ok()?,
        )
    }
}
