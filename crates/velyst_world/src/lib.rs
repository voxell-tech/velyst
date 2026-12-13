//! Velyst's Typst world: the files Typst reads, its fonts and
//! packages, the clock, and compiling with diagnostics, on `bevy_ecs`
//! and `bevy_app` alone. [`VelystWorldPlugin`] puts each piece in the
//! app as a [`Resource`]; [`VelystWorld`] compiles with them in a
//! system, and [`TypstWorld`] with the same pieces borrowed from
//! anywhere, a worker thread's for example.

use std::path::{Path, PathBuf};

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
mod files;
mod fonts;
mod packages;
mod slots;
#[cfg(test)]
mod tests;

pub use diagnostic::{Diagnostic, Location};
pub use files::VelystFiles;
pub use fonts::{FontSlot, TypstFonts};
pub use packages::TypstPackageDownload;
pub use slots::TypstFileSlots;

/// Puts the world's pieces in the app, keeping any already there, and
/// keeps [`TypstDateTime`] at the current second.
pub struct VelystWorldPlugin {
    /// The [`TypstRoot`] put in the app.
    pub root: PathBuf,
    /// The [`TypstPackageDownload`] put in the app.
    pub packages: TypstPackageDownload,
}

impl Default for VelystWorldPlugin {
    /// `assets/` as the root, with packages kept in
    /// `assets/typst_packages/` and downloaded in debug builds.
    fn default() -> Self {
        let root = PathBuf::from("assets");
        Self {
            packages: TypstPackageDownload {
                enabled: cfg!(debug_assertions),
                cache_dir: root.join("typst_packages"),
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
        if !app.world().contains_resource::<TypstPackageDownload>() {
            app.insert_resource(self.packages.clone());
        }
        app.init_resource::<TypstLibrary>()
            .init_resource::<TypstFonts>()
            .init_resource::<VelystFiles>()
            .init_resource::<TypstDateTime>()
            .init_resource::<TypstFileSlots>()
            .add_systems(Update, follow_the_clock);
    }
}

fn follow_the_clock(mut date_time: ResMut<TypstDateTime>) {
    let now = Local::now();
    // Typst's dates go down to the second; changing it only then
    // keeps it unchanged for Bevy between seconds.
    if now.timestamp() != date_time.timestamp() {
        date_time.0 = now;
    }
}

/// The folder a project's files (those not in a package) are in.
#[derive(Resource, Deref, DerefMut, Debug, Clone)]
pub struct TypstRoot(pub PathBuf);

/// Typst's standard library.
#[derive(Resource, Deref, DerefMut)]
pub struct TypstLibrary(pub LazyHash<Library>);

impl Default for TypstLibrary {
    fn default() -> Self {
        Self(LazyHash::new(Library::default()))
    }
}

/// The moment `datetime.today()` gives, the same for everything
/// compiled together.
#[derive(Resource, Deref, DerefMut, Debug, Clone, Copy)]
pub struct TypstDateTime(pub DateTime<Local>);

impl Default for TypstDateTime {
    /// Now.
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
    pub package_download: Res<'w, TypstPackageDownload>,
}

impl VelystWorld<'_> {
    /// The world these resources make, reading again the files read
    /// before [`VelystFiles`] last changed.
    pub fn typst(&self) -> TypstWorld<'_> {
        self.file_slots.see_files(self.files.last_changed());
        TypstWorld {
            root: &self.root,
            library: &self.library,
            fonts: &self.fonts,
            files: &self.files,
            slots: &self.file_slots,
            packages: &self.package_download,
            now: self.date_time.0,
        }
    }

    /// Evaluates `source` into a module, logging its diagnostics.
    pub fn eval_source(&self, source: &Source) -> Option<Module> {
        let Compiled {
            output,
            diagnostics,
        } = self.typst().eval(source);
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
        } = self.typst().layout(content, region);
        log(&diagnostics);
        output
            .inspect_err(|errors| {
                tracing::error!("Layout failed!");
                log(errors);
            })
            .ok()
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

/// What a compile gives: its output or the errors that stopped it,
/// and the diagnostics that didn't.
#[derive(Debug, Clone)]
pub struct Compiled<T> {
    pub output: Result<T, Vec<Diagnostic>>,
    /// Warnings, and in a layout, the errors Typst delays.
    pub diagnostics: Vec<Diagnostic>,
}

/// A Typst world over borrowed pieces.
pub struct TypstWorld<'a> {
    pub root: &'a Path,
    pub library: &'a LazyHash<Library>,
    pub fonts: &'a TypstFonts,
    pub files: &'a VelystFiles,
    pub slots: &'a TypstFileSlots,
    pub packages: &'a TypstPackageDownload,
    pub now: DateTime<Local>,
}

impl TypstWorld<'_> {
    /// Evaluates `source` into a module. The world keeps `source` to
    /// locate the diagnostics of later compiles in.
    pub fn eval(&self, source: &Source) -> Compiled<Module> {
        self.slots.keep_evaluated(source.clone());
        let sources = Sources {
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

        // Relayout until all introspections stabilize.
        // If that doesn't happen within five attempts, we give up.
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
        let sources = Sources {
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

/// A world's sources with others ahead of its files: the source being
/// evaluated, which is its file's source here whatever another
/// compile on another thread evaluates meanwhile, and, to locate a
/// layout's diagnostics, the sources evaluated before.
struct Sources<'w, 'p> {
    world: &'w TypstWorld<'p>,
    main: Option<&'w Source>,
    evaluated: bool,
}

impl typst::World for Sources<'_, '_> {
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
        self.slots.with(id, |slot| {
            slot.source(self.files, self.root, self.packages)
        })
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.slots.with(id, |slot| {
            slot.file(self.files, self.root, self.packages)
        })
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
