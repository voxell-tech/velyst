use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use bevy::ecs::change_detection::Tick;
use bevy::ecs::system::SystemParam;
use bevy::platform::collections::HashMap;
use bevy::prelude::*;
use bevy::time::common_conditions::on_timer;
use chrono::{DateTime, Datelike, Local, Timelike};
use ecow::eco_format;
use files::VelystFiles;
use fonts::TypstFonts;
use typst::comemo::Track;
use typst::diag::{
    FileError, FileResult, PackageError, Severity, SourceDiagnostic,
};
use typst::engine::{Engine, Route, Sink, Traced};
use typst::foundations::{
    Bytes, Content, Datetime, Module, StyleChain,
};
use typst::introspection::EmptyIntrospector;
use typst::layout::{Frame, Region};
use typst::syntax::package::PackageSpec;
use typst::syntax::{FileId, Source, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::{LazyHash, Protected};
use typst::{Library, LibraryExt, World, WorldExt};
use typst_layout::layout_frame;

pub mod files;
pub mod fonts;

pub struct VelystWorldPlugin;

impl Plugin for VelystWorldPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<TypstRoot>()
            .init_resource::<TypstLibrary>()
            .init_resource::<TypstFonts>()
            .init_resource::<VelystFiles>()
            .init_resource::<TypstDateTime>()
            .init_resource::<TypstFileSlots>()
            .init_resource::<TypstPackageDownload>();

        app.add_systems(
            Update,
            // Date time only goes down to the second,
            // so we don't need to update every frame.
            update_date_time.run_if(on_timer(Duration::from_secs(1))),
        );
    }
}

/// Update [`TypstDateTime`].
fn update_date_time(mut date_time: ResMut<TypstDateTime>) {
    date_time.0 = chrono::Local::now();
}

/// The root folder of the Typst assets.
#[derive(Resource, Deref, DerefMut)]
pub struct TypstRoot(PathBuf);

impl Default for TypstRoot {
    fn default() -> Self {
        Self(asset_base().join(AssetPlugin::default().file_path))
    }
}

/// The folder Bevy's assets are read from: next to the executable (or
/// the crate, under Cargo). A browser has no such folder, so its
/// paths stay relative.
fn asset_base() -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    {
        bevy::asset::io::file::FileAssetReader::get_base_path()
    }
    #[cfg(target_arch = "wasm32")]
    {
        PathBuf::new()
    }
}

/// Typst's standard library.
#[derive(Resource, Deref, DerefMut)]
pub struct TypstLibrary(LazyHash<Library>);

impl Default for TypstLibrary {
    fn default() -> Self {
        Self(LazyHash::new(Library::default()))
    }
}

/// The current datetime if requested. This is stored here to ensure
/// it is always the same within one frame. Reset between frames.
#[derive(Resource, Deref, DerefMut)]
pub struct TypstDateTime(DateTime<Local>);

impl Default for TypstDateTime {
    fn default() -> Self {
        Self(chrono::Local::now())
    }
}

/// Maps file ids to source files and buffers.
pub type FileSlots = HashMap<FileId, FileSlot>;

/// A [`Mutex`] holder of [`FileSlots`].
#[derive(Resource, Default, Deref, DerefMut)]
pub struct TypstFileSlots {
    #[deref]
    slots: Mutex<FileSlots>,
    /// When [`VelystFiles`] had last changed as of the last compile.
    files_seen: Mutex<Option<Tick>>,
}

/// Controls whether typst packages can be downloaded from the
/// internet, and where they are cached locally.
///
/// Enabled by default in debug builds, disabled in release builds.
/// Change this resource at runtime to override the default behavior.
#[derive(Resource)]
pub struct TypstPackageDownload {
    pub enabled: bool,
    /// Local directory where downloaded packages are cached.
    /// Defaults to `assets/typst_packages`.
    pub cache_dir: PathBuf,
}

impl Default for TypstPackageDownload {
    fn default() -> Self {
        Self {
            enabled: cfg!(debug_assertions),
            cache_dir: asset_base()
                .join(AssetPlugin::default().file_path)
                .join("typst_packages"),
        }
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
    pub fn eval_source(&self, source: &Source) -> Option<Module> {
        self.see_files();
        // Typst world
        let world: &dyn typst::World = self;
        let mut sink = Sink::new();

        // Try to evaluate the source file into a module.
        let module = typst_eval::eval(
            world.track(),
            world.library(),
            Traced::default().track(),
            sink.track_mut(),
            Route::default().track(),
            source,
        );

        match module {
            Ok(module) => {
                for warning in sink.warnings() {
                    log_diagnostic(self, warning);
                }

                Some(module)
            }
            Err(errors) => {
                error!("Evaluation failed for {:?}!", source.id());
                for error in errors {
                    log_diagnostic(self, error);
                }

                None
            }
        }
    }

    pub fn layout_frame(
        &self,
        content: &Content,
        region: Region,
    ) -> Option<Frame> {
        self.see_files();
        let world: &dyn typst::World = self;
        let styles = StyleChain::new(&world.library().styles);

        let introspector = EmptyIntrospector;

        let traced = Traced::default();
        let mut sink = Sink::new();

        // Relayout until all introspections stabilize.
        // If that doesn't happen within five attempts, we give up.
        // TODO: Implement the loop to support counter & states.
        let frame = {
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

            // Layout!
            layout_frame(
                &mut engine,
                content,
                locator,
                styles,
                region,
            )
        };

        // Log delayed errors.
        for delay in sink.delayed() {
            log_diagnostic(self, delay);
        }

        match frame {
            Ok(frame) => {
                for warning in sink.warnings() {
                    log_diagnostic(self, warning);
                }

                Some(frame)
            }
            Err(errors) => {
                error!("Layout failed!");
                for error in errors {
                    log_diagnostic(self, error);
                }

                None
            }
        }
    }

    /// Lets this compile read again the files read before
    /// [`VelystFiles`] last changed.
    fn see_files(&self) {
        let changed = self.files.last_changed();
        let mut seen = self.file_slots.files_seen.lock().unwrap();
        if *seen != Some(changed) {
            *seen = Some(changed);
            for slot in self.file_slots.lock().unwrap().values_mut() {
                slot.reset();
            }
        }
    }

    /// Access the canonical slot for the given file id.
    fn slot<F, T>(&self, id: FileId, f: F) -> T
    where
        F: FnOnce(&mut FileSlot) -> T,
    {
        let mut file_slots = self.file_slots.lock().unwrap();
        f(file_slots.entry(id).or_insert_with(|| FileSlot::new(id)))
    }
}

impl typst::World for VelystWorld<'_> {
    fn library(&self) -> &LazyHash<Library> {
        &self.library
    }

    fn book(&self) -> &LazyHash<FontBook> {
        &self.fonts.book
    }

    fn main(&self) -> FileId {
        unreachable!()
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        self.slot(id, |slot| {
            slot.source(
                &self.files,
                &self.root,
                &self.package_download,
            )
        })
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.slot(id, |slot| {
            slot.file(&self.files, &self.root, &self.package_download)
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
            None => self.date_time.naive_local(),
            Some(offset) => {
                self.date_time.naive_utc()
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

/// Holds the processed data for a file ID.
///
/// Both fields can be populated if the file is both imported and
/// read().
pub struct FileSlot {
    /// The slot's file id.
    id: FileId,
    /// The lazily loaded and incrementally updated source file.
    source: SlotCell<Source>,
    /// The lazily loaded raw byte buffer.
    file: SlotCell<Bytes>,
}

impl FileSlot {
    /// Create a new path slot.
    fn new(id: FileId) -> Self {
        Self {
            id,
            source: SlotCell::new(),
            file: SlotCell::new(),
        }
    }

    /// Retrieve the source for this file.
    fn source(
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
    fn file(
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
    pub fn reset(&mut self) {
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

/// Returns the local cache directory for a package, downloading it
/// first if it is not already present and downloading is enabled.
fn prepare_package(
    files: &VelystFiles,
    spec: &PackageSpec,
    download: &TypstPackageDownload,
) -> FileResult<PathBuf> {
    let package_dir = download
        .cache_dir
        .join(spec.namespace.as_str())
        .join(spec.name.as_str())
        .join(spec.version.to_string());

    if files.is_dir(&package_dir) {
        return Ok(package_dir);
    }

    if !download.enabled {
        return Err(FileError::Package(PackageError::Other(Some(
            eco_format!(
                "package downloading is disabled; \
             enable it via `TypstPackageDownload` or pre-cache {spec} \
             in \"{}\"",
                download.cache_dir.display()
            ),
        ))));
    }

    download_package(spec, &package_dir)?;
    Ok(package_dir)
}

/// Downloads a package from `packages.typst.org` and extracts it into
/// `dest`.
#[cfg(not(target_arch = "wasm32"))]
fn download_package(
    spec: &PackageSpec,
    dest: &Path,
) -> FileResult<PathBuf> {
    use std::io::Read;

    let url = format!(
        "https://packages.typst.org/{}/{}-{}.tar.gz",
        spec.namespace, spec.name, spec.version,
    );

    info!("Downloading typst package {spec} from {url}");

    let response = ureq::get(&url).call().map_err(|e| {
        FileError::Package(PackageError::NetworkFailed(Some(
            eco_format!("{e}"),
        )))
    })?;

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            FileError::Package(PackageError::Other(Some(
                eco_format!("{e}"),
            )))
        })?;
    }

    let mut body = Vec::new();
    response.into_reader().read_to_end(&mut body).map_err(|e| {
        FileError::Package(PackageError::NetworkFailed(Some(
            eco_format!("{e}"),
        )))
    })?;

    // Extract into a temp sibling dir and rename into place, so an
    // interrupted extraction never leaves a partial package at `dest`
    // for `prepare_package`'s existence check to mistake for
    // complete.
    let tmp_dest = dest.with_file_name(format!(
        ".{}.part",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("pkg"),
    ));
    let _ = std::fs::remove_dir_all(&tmp_dest);

    let decoder = flate2::read::GzDecoder::new(body.as_slice());
    tar::Archive::new(decoder).unpack(&tmp_dest).map_err(|e| {
        FileError::Package(PackageError::MalformedArchive(Some(
            eco_format!("{e}"),
        )))
    })?;

    std::fs::rename(&tmp_dest, dest).map_err(|e| {
        FileError::Package(PackageError::Other(Some(eco_format!(
            "{e}"
        ))))
    })?;

    Ok(dest.to_path_buf())
}

/// A browser has no folder to unpack a package into, so only packages
/// already in the cache folder are there.
#[cfg(target_arch = "wasm32")]
fn download_package(
    spec: &PackageSpec,
    _dest: &Path,
) -> FileResult<PathBuf> {
    Err(FileError::Package(PackageError::NetworkFailed(Some(
        eco_format!("{spec} can't be downloaded in a browser"),
    ))))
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

fn log_diagnostic(world: &VelystWorld, diagnostic: SourceDiagnostic) {
    let mut log_msg = String::new();
    log_msg.push('\n');
    log_msg.push_str(&diagnostic.message);
    log_msg.push('\n');

    let location = diagnostic.span.id().map(|id| {
        let line_col = world
            .source(id)
            .ok()
            .zip(world.range(diagnostic.span))
            .and_then(|(source, range)| {
                source.lines().byte_to_line_column(range.start)
            });
        match line_col {
            Some((line, col)) => {
                format!("In file: {:?}:{}:{}", id, line + 1, col + 1)
            }
            None => format!("In file: {:?}", id),
        }
    });
    log_msg.push_str(
        &location.unwrap_or_else(|| "In file: <unknown>".to_string()),
    );
    log_msg.push('\n');
    log_msg.push_str(&format!("Trace: {:?}", diagnostic.trace));
    log_msg.push('\n');
    log_msg.push_str(&format!(
        "Hints: {}",
        diagnostic
            .hints
            .iter()
            .map(|h| h.v.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    ));

    match diagnostic.severity {
        Severity::Error => error!("{log_msg}"),
        Severity::Warning => warn!("{log_msg}"),
    }
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::RunSystemOnce;
    use typst::syntax::{RootedPath, VirtualPath};

    use super::*;

    #[test]
    fn an_import_handed_over_is_evaluated() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, VelystWorldPlugin));
        let root = app.world().resource::<TypstRoot>().0.clone();
        app.world_mut().resource_mut::<VelystFiles>().insert(
            root.join("lib.typ"),
            Bytes::new(b"#let answer = 42"),
        );

        let module = app
            .world_mut()
            .run_system_once(|world: VelystWorld| {
                let id = FileId::new(RootedPath::new(
                    VirtualRoot::Project,
                    VirtualPath::new("main.typ").unwrap(),
                ));
                let source = Source::new(
                    id,
                    r#"#import "lib.typ": answer"#.into(),
                );
                world.eval_source(&source)
            })
            .unwrap()
            .expect("the source evaluates");
        assert!(module.scope().get("answer").is_some());
    }

    #[test]
    fn a_compile_reads_a_file_handed_over_after_the_last_one() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, VelystWorldPlugin));
        let main = || {
            Source::new(
                FileId::new(RootedPath::new(
                    VirtualRoot::Project,
                    VirtualPath::new("main.typ").unwrap(),
                )),
                r#"#import "lib.typ": answer"#.into(),
            )
        };
        let evaluates = |app: &mut App| {
            app.world_mut()
                .run_system_once(move |world: VelystWorld| {
                    world.eval_source(&main()).is_some()
                })
                .unwrap()
        };
        assert!(!evaluates(&mut app), "lib.typ isn't there yet");

        let root = app.world().resource::<TypstRoot>().0.clone();
        app.world_mut().resource_mut::<VelystFiles>().insert(
            root.join("lib.typ"),
            Bytes::new(b"#let answer = 42"),
        );
        assert!(evaluates(&mut app));
    }

    #[test]
    fn a_package_handed_over_is_imported_without_a_download() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, VelystWorldPlugin));
        app.world_mut()
            .resource_mut::<TypstPackageDownload>()
            .enabled = false;
        let cache = app
            .world()
            .resource::<TypstPackageDownload>()
            .cache_dir
            .join("preview/handed/0.1.0");
        let mut files = app.world_mut().resource_mut::<VelystFiles>();
        files.insert(
            cache.join("typst.toml"),
            Bytes::new(
                b"[package]\nname = \"handed\"\nversion = \"0.1.0\"\nentrypoint = \"lib.typ\"\n",
            ),
        );
        files.insert(
            cache.join("lib.typ"),
            Bytes::new(b"#let greeting = [hi]"),
        );

        let module = app
            .world_mut()
            .run_system_once(|world: VelystWorld| {
                let id = FileId::new(RootedPath::new(
                    VirtualRoot::Project,
                    VirtualPath::new("main.typ").unwrap(),
                ));
                let source = Source::new(
                    id,
                    r#"#import "@preview/handed:0.1.0": greeting"#
                        .into(),
                );
                world.eval_source(&source)
            })
            .unwrap()
            .expect("the package is imported");
        assert!(module.scope().get("greeting").is_some());
    }
}
