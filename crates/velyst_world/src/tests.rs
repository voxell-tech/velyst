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
    packages: TypstPackages,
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
            packages: TypstPackages {
                bundled: Vec::new(),
                cache: Some(PathBuf::from("packages")),
                download: false,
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

fn project_file(path: &str) -> FileId {
    FileId::new(RootedPath::new(
        VirtualRoot::Project,
        VirtualPath::new(path).unwrap(),
    ))
}

fn main_typ(text: &str) -> Source {
    Source::new(project_file("main.typ"), text.into())
}

fn imports_the_answer(world: &TypstWorld) -> bool {
    world
        .eval(&main_typ(r#"#import "lib.typ": answer"#))
        .output
        .is_ok_and(|module| module.scope().get("answer").is_some())
}

#[test]
fn an_inserted_import_is_evaluated() {
    assert!(imports_the_answer(&Pieces::new().world()));
}

fn insert_package(
    files: &mut VelystFiles,
    dir: &Path,
    greeting: &str,
) {
    files.insert(
        dir.join("typst.toml"),
        Bytes::new(
            b"[package]\nname = \"handed\"\nversion = \"0.1.0\"\nentrypoint = \"lib.typ\"\n",
        ),
    );
    files.insert(
        dir.join("lib.typ"),
        Bytes::new(
            format!("#let greeting = [{greeting}]").into_bytes(),
        ),
    );
}

fn greeting(world: &TypstWorld) -> String {
    let module = world
        .eval(&main_typ(
            r#"#import "@preview/handed:0.1.0": greeting"#,
        ))
        .output
        .expect("the package is imported");
    module
        .scope()
        .get("greeting")
        .expect("a greeting")
        .read()
        .clone()
        .display()
        .plain_text()
        .to_string()
}

#[test]
fn a_bundled_package_comes_before_the_cache() {
    let mut pieces = Pieces::new();
    pieces.packages.bundled = vec![PathBuf::from("bundled")];
    for (dir, greeting) in [
        ("packages/preview/handed/0.1.0", "cached"),
        ("bundled/preview/handed/0.1.0", "bundled"),
    ] {
        insert_package(&mut pieces.files, Path::new(dir), greeting);
    }
    assert_eq!(greeting(&pieces.world()), "bundled");
}

#[test]
fn an_inserted_package_is_imported_without_a_download() {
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
fn a_system_compile_reads_a_file_inserted_after_the_last_one() {
    use bevy_ecs::system::RunSystemOnce;

    let mut world = bevy_ecs::world::World::new();
    world.insert_resource(TypstRoot(PathBuf::from("project")));
    world.init_resource::<TypstLibrary>();
    world.init_resource::<TypstFonts>();
    world.init_resource::<VelystFiles>();
    world.init_resource::<TypstDateTime>();
    world.init_resource::<TypstFileSlots>();
    world.insert_resource(TypstPackages {
        bundled: Vec::new(),
        cache: Some(PathBuf::from("packages")),
        download: false,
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

#[test]
fn an_error_in_the_compiled_source_is_on_its_line() {
    let pieces = Pieces::new();
    let errors = pieces
        .world()
        .eval(&main_typ("#let x = 1\n#let y = (1 +"))
        .output
        .expect_err("the source has an error");
    let location = errors[0].location.as_ref().expect("a location");
    assert_eq!(location.file, main_typ("").id());
    assert_eq!(location.line, 2);
    assert_eq!(location.text, "#let y = (1 +");
    assert_eq!(errors[0].raised_in, None);
}

#[test]
fn an_error_in_a_package_is_on_the_line_calling_it() {
    let mut pieces = Pieces::new();
    let package = Path::new("packages/preview/boom/0.1.0");
    pieces.files.insert(
        package.join("typst.toml"),
        Bytes::new(
            b"[package]\nname = \"boom\"\nversion = \"0.1.0\"\nentrypoint = \"lib.typ\"\n",
        ),
    );
    pieces.files.insert(
        package.join("lib.typ"),
        Bytes::new(b"#let boom(why) = panic(why)"),
    );
    let errors = pieces
        .world()
        .eval(&main_typ(
            "#import \"@preview/boom:0.1.0\": boom\n\n#boom(\"bad\")",
        ))
        .output
        .expect_err("the package panics");
    let location = errors[0].location.as_ref().expect("a location");
    assert_eq!(location.line, 3);
    assert_eq!(location.text, "#boom(\"bad\")");
    let raised_in =
        errors[0].raised_in.as_ref().expect("raised elsewhere");
    assert!(matches!(raised_in.file.root(), VirtualRoot::Package(_)));
}

#[test]
fn a_layout_error_is_on_the_line_of_the_source_compiled_before() {
    let pieces = Pieces::new();
    let world = pieces.world();
    let module = world
        .eval(&main_typ("Hello\n#context panic(\"late\")"))
        .output
        .expect("the source evaluates");
    let region = Region::new(
        typst::layout::Size::splat(typst::layout::Abs::pt(100.0)),
        typst::layout::Axes::splat(false),
    );
    let compiled = world.layout(&module.content(), region);
    // The frame is laid out without the context, whose error Typst
    // delays.
    assert!(compiled.output.is_ok());
    let error = &compiled.diagnostics[0];
    assert_eq!(error.severity, Severity::Error);
    assert_eq!(error.location.as_ref().expect("a location").line, 2);
}

#[test]
fn an_error_after_a_lone_carriage_return_has_its_line() {
    let pieces = Pieces::new();
    let errors = pieces
        .world()
        .eval(&main_typ("#let x = 1\r#let y = (1 +"))
        .output
        .expect_err("the source has an error");
    let location = errors[0].location.as_ref().expect("a location");
    assert_eq!(location.line, 2);
    assert_eq!(location.text, "#let y = (1 +");
}

#[test]
fn a_file_evaluated_before_is_imported_as_it_is_now() {
    let mut pieces = Pieces::new();
    let lib = Source::new(
        FileId::new(RootedPath::new(
            VirtualRoot::Project,
            VirtualPath::new("lib.typ").unwrap(),
        )),
        "#let answer = 42".into(),
    );
    assert!(pieces.world().eval(&lib).output.is_ok());

    pieces
        .files
        .insert("project/lib.typ", Bytes::new(b"#let answer = 99"));
    pieces.slots.reset();
    let module = pieces
        .world()
        .eval(&main_typ(r#"#import "lib.typ": answer"#))
        .output
        .expect("lib.typ is imported");
    assert_eq!(
        *module.scope().get("answer").unwrap().read(),
        typst::foundations::Value::Int(99)
    );
}

#[test]
fn threads_compiling_one_file_each_read_their_own_version() {
    let pieces = Pieces::new();
    std::thread::scope(|scope| {
        for thread in 0..8 {
            let pieces = &pieces;
            scope.spawn(move || {
                let line = format!("#let y{thread} = (1 +");
                for _ in 0..25 {
                    let errors = pieces
                        .world()
                        .eval(&main_typ(&format!(
                            "#let x = 1\n{line}"
                        )))
                        .output
                        .expect_err("the source has an error");
                    let location = errors[0]
                        .location
                        .as_ref()
                        .expect("a location");
                    assert_eq!(location.text, line);
                }
            });
        }
    });
}

#[test]
fn a_document_s_files_come_before_the_world_s() {
    let pieces = Pieces::new();
    let mut document = TypstDocument::new(main_typ(
        "#import \"lib.typ\": answer
#assert.eq(answer, 7)
#assert.eq(json(\"state.json\").count, 3)",
    ));
    document.files.insert(
        project_file("lib.typ"),
        Bytes::new(b"#let answer = 7"),
    );
    document.files.insert(
        project_file("state.json"),
        Bytes::new(br#"{"count": 3}"#),
    );
    let compiled = pieces.world().compile(&document);
    assert!(compiled.output.is_ok(), "{:?}", compiled.output.err());
}

/// Serves `#let answer = 9` for every file.
struct Nines;

impl FileResolver for Nines {
    fn file(&self, _: FileId) -> Option<FileResult<Bytes>> {
        Some(Ok(Bytes::new(b"#let answer = 9")))
    }
}

#[test]
fn the_resolver_reads_only_files_the_world_lacks() {
    let pieces = Pieces::new();
    let mut document = TypstDocument::new(main_typ(
        "#import \"lib.typ\": answer as world
#import \"/user/data.typ\": answer as resolved
#assert.eq((world, resolved), (42, 9))",
    ));
    document.resolver = Some(Arc::new(Nines));
    let compiled = pieces.world().compile(&document);
    assert!(compiled.output.is_ok(), "{:?}", compiled.output.err());
}

/// Serves no file.
struct Nothing;

impl FileResolver for Nothing {
    fn file(&self, _: FileId) -> Option<FileResult<Bytes>> {
        None
    }
}

#[test]
fn a_file_the_resolver_does_not_serve_keeps_the_world_s_error() {
    let pieces = Pieces::new();
    let mut document =
        TypstDocument::new(main_typ("#import \"missing.typ\""));
    document.resolver = Some(Arc::new(Nothing));
    let errors = pieces
        .world()
        .compile(&document)
        .output
        .expect_err("missing.typ is missing");
    let searched = pieces.root.join("missing.typ");
    assert!(
        errors[0].message.contains(&searched.display().to_string()),
        "{}",
        errors[0].message
    );
}

#[test]
fn an_error_in_a_document_s_file_is_on_its_line() {
    let pieces = Pieces::new();
    let mut document =
        TypstDocument::new(main_typ("#include \"obj.typ\""));
    document.files.insert(
        project_file("obj.typ"),
        Bytes::new(b"Hello\n#let y = (1 +"),
    );
    let errors = pieces
        .world()
        .compile(&document)
        .output
        .expect_err("obj.typ has an error");
    let location = errors[0].location.as_ref().expect("a location");
    assert_eq!(location.file, project_file("obj.typ"));
    assert_eq!(location.line, 2);
    assert_eq!(location.text, "#let y = (1 +");
    assert_eq!(
        errors[0].typst.span.id(),
        Some(project_file("obj.typ"))
    );
}
