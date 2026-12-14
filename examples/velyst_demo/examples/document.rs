use bevy::prelude::*;
use velyst::bevy_vello::prelude::*;
use velyst::prelude::*;
use velyst::typst::foundations::Bytes;
use velyst::typst::syntax::{
    FileId, RootedPath, Source, VirtualPath, VirtualRoot,
};

fn main() {
    App::new()
        .add_plugins((
            DefaultPlugins,
            bevy_vello::VelloPlugin::default(),
            velyst::VelystPlugin,
            VelystDocumentPlugin::<FirstPage>::default(),
        ))
        .add_systems(Startup, setup)
        .add_systems(Update, count_seconds)
        .run();
}

/// Shows the first page of each compile, or logs its errors.
#[derive(Clone)]
struct FirstPage;

impl ProcessDocument for FirstPage {
    type Output = VelystFrame;

    fn process(
        self,
        _: &TypstDocument,
        compiled: Compiled<PagedDocument>,
    ) -> VelystFrame {
        match compiled.output {
            Ok(document) => VelystFrame(
                document
                    .pages()
                    .first()
                    .map(|page| page.frame.clone()),
            ),
            Err(errors) => {
                for error in errors {
                    error!("{error}");
                }
                VelystFrame(None)
            }
        }
    }
}

fn file(path: &str) -> FileId {
    FileId::new(RootedPath::new(
        VirtualRoot::Project,
        VirtualPath::new(path).unwrap(),
    ))
}

fn setup(mut commands: Commands) {
    commands.spawn((
        Camera2d,
        Camera {
            clear_color: Color::BLACK.into(),
            ..default()
        },
        VelloView,
    ));

    let mut document = TypstDocument::new(Source::new(
        file("main.typ"),
        r#"#set page(width: auto, height: auto, margin: 1em, fill: none)
#set text(size: 48pt, fill: white)
#import "greeting.typ": greeting
#greeting #json("state.json").seconds s"#
            .into(),
    ));
    document.files.insert(
        file("greeting.typ"),
        Bytes::new(b"#let greeting = [Hello from a document,]"),
    );
    commands.spawn((
        VelystDocument {
            document,
            input: FirstPage,
        },
        WorldScene::default().with_anchor(Vec2::splat(0.5)),
    ));
}

/// Serves the elapsed seconds as `state.json`, which compiles the
/// document again once per second.
fn count_seconds(
    mut q_documents: Query<&mut VelystDocument<FirstPage>>,
    time: Res<Time>,
    mut shown: Local<Option<u64>>,
) {
    let seconds = time.elapsed_secs() as u64;
    if *shown == Some(seconds) {
        return;
    }
    *shown = Some(seconds);
    for mut document in q_documents.iter_mut() {
        document.document.files.insert(
            file("state.json"),
            Bytes::from_string(format!("{{\"seconds\": {seconds}}}")),
        );
    }
}
