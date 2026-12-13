use typst::syntax::{RootedPath, VirtualPath, VirtualRoot};

use super::*;

/// A world's pieces, kept together as a worker thread could keep
/// them.
struct Pieces {
    root: PathBuf,
    library: TypstLibrary,
    fonts: TypstFonts,
    files: VelystFiles,
    slots: TypstFileSlots,
    packages: TypstPackageDownload,
}

impl Pieces {
    fn new() -> Self {
        let mut files = VelystFiles::default();
        files.insert(
            "project/lib.typ",
            Bytes::new(b"#let answer = 42"),
        );
        Self {
            root: PathBuf::from("project"),
            library: TypstLibrary::default(),
            fonts: TypstFonts::default(),
            files,
            slots: TypstFileSlots::default(),
            packages: TypstPackageDownload {
                enabled: false,
                cache_dir: PathBuf::from("packages"),
            },
        }
    }

    fn world(&self) -> TypstWorld<'_> {
        TypstWorld {
            root: &self.root,
            library: &self.library,
            fonts: &self.fonts,
            files: &self.files,
            slots: &self.slots,
            packages: &self.packages,
            now: Local::now(),
        }
    }
}

fn main_typ(text: &str) -> Source {
    let id = FileId::new(RootedPath::new(
        VirtualRoot::Project,
        VirtualPath::new("main.typ").unwrap(),
    ));
    Source::new(id, text.into())
}

fn imports_the_answer(world: &TypstWorld) -> bool {
    world
        .eval(&main_typ(r#"#import "lib.typ": answer"#))
        .output
        .is_ok_and(|module| module.scope().get("answer").is_some())
}

#[test]
fn an_import_handed_over_is_evaluated() {
    assert!(imports_the_answer(&Pieces::new().world()));
}

#[test]
fn a_package_handed_over_is_imported_without_a_download() {
    let mut pieces = Pieces::new();
    let package = Path::new("packages/preview/handed/0.1.0");
    pieces.files.insert(
        package.join("typst.toml"),
        Bytes::new(
            b"[package]\nname = \"handed\"\nversion = \"0.1.0\"\nentrypoint = \"lib.typ\"\n",
        ),
    );
    pieces.files.insert(
        package.join("lib.typ"),
        Bytes::new(b"#let greeting = [hi]"),
    );
    let module = pieces
        .world()
        .eval(&main_typ(
            r#"#import "@preview/handed:0.1.0": greeting"#,
        ))
        .output
        .expect("the package is imported");
    assert!(module.scope().get("greeting").is_some());
}

#[test]
fn a_worker_thread_compiles_with_pieces_of_its_own() {
    let worker = std::thread::spawn(|| {
        imports_the_answer(&Pieces::new().world())
    });
    assert!(worker.join().unwrap());
}

#[test]
fn worker_threads_compile_with_borrowed_pieces() {
    let pieces = Pieces::new();
    std::thread::scope(|scope| {
        let workers = (0..4)
            .map(|_| {
                scope.spawn(|| imports_the_answer(&pieces.world()))
            })
            .collect::<Vec<_>>();
        for worker in workers {
            assert!(worker.join().unwrap());
        }
    });
}

#[test]
fn a_system_compile_reads_a_file_handed_over_after_the_last_one() {
    use bevy_ecs::system::RunSystemOnce;

    let mut world = bevy_ecs::world::World::new();
    world.insert_resource(TypstRoot(PathBuf::from("project")));
    world.init_resource::<TypstLibrary>();
    world.init_resource::<TypstFonts>();
    world.init_resource::<VelystFiles>();
    world.init_resource::<TypstDateTime>();
    world.init_resource::<TypstFileSlots>();
    world.insert_resource(TypstPackageDownload {
        enabled: false,
        cache_dir: PathBuf::from("packages"),
    });
    let evaluates = |world: &mut bevy_ecs::world::World| {
        world
            .run_system_once(|velyst: VelystWorld| {
                velyst
                    .eval_source(&main_typ(
                        r#"#import "lib.typ": answer"#,
                    ))
                    .is_some()
            })
            .unwrap()
    };
    assert!(!evaluates(&mut world), "lib.typ isn't there yet");

    world
        .resource_mut::<VelystFiles>()
        .insert("project/lib.typ", Bytes::new(b"#let answer = 42"));
    assert!(evaluates(&mut world));
}
