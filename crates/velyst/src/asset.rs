use std::io;
use std::mem;
use std::path::{Component, Path};

use bevy::asset::io::Reader;
use bevy::asset::{AssetLoader, AsyncReadExt, LoadContext};
use bevy::platform::collections::HashMap;
use bevy::prelude::*;
use bevy::tasks::futures::check_ready;
use bevy::tasks::{AsyncComputeTaskPool, Task};
use typst::foundations::Module;
use typst::syntax::{FileId, RootedPath, Source, VirtualPath};

use velyst_world::VelystWorld;

use crate::VelystCompile;

pub struct TypstAssetPlugin;

impl Plugin for TypstAssetPlugin {
    fn build(&self, app: &mut App) {
        app.init_asset::<VelystSource>()
            .init_asset_loader::<VelystSourceLoader>()
            .init_resource::<VelystModules>()
            .init_resource::<VelystCompile>()
            .init_resource::<Evaluating>()
            .add_message::<VelystSourceEvaluated>()
            .add_systems(PreUpdate, eval_source);
    }
}

/// Sources pending evaluation, and the batch being evaluated
/// asynchronously. Only one batch runs at a time, so a source's
/// modules are applied in the order its changes occurred.
#[derive(Resource, Default)]
struct Evaluating {
    next: Vec<AssetId<VelystSource>>,
    running: Option<(Vec<AssetId<VelystSource>>, EvalTask)>,
}

type EvalTask = Task<Vec<(AssetId<VelystSource>, Option<Module>)>>;

fn eval_source(
    world: VelystWorld,
    compile: Res<VelystCompile>,
    mut evaluating: ResMut<Evaluating>,
    mut evr_asset_event: MessageReader<AssetEvent<VelystSource>>,
    mut modules: ResMut<VelystModules>,
    sources: Res<Assets<VelystSource>>,
    mut evaluated: MessageWriter<VelystSourceEvaluated>,
) {
    for asset_event in evr_asset_event.read() {
        match asset_event {
            AssetEvent::Added { id }
            | AssetEvent::Modified { id } => {
                if !evaluating.next.contains(id) {
                    evaluating.next.push(*id);
                }
            }
            AssetEvent::Removed { id }
            | AssetEvent::Unused { id } => {
                modules.remove(id);
            }
            AssetEvent::LoadedWithDependencies { .. } => {}
        }
    }
    // Any loaded source may import a file that was inserted or
    // removed.
    if world.files.is_changed() {
        evaluating.next = sources.ids().collect();
    }

    let mut keep = |id, module: Option<Module>| {
        // Skip sources removed while they were being evaluated.
        if let Some(module) = module
            && sources.contains(id)
        {
            modules.insert(id, module);
            evaluated.write(VelystSourceEvaluated(id));
        }
    };
    if let Some((ids, task)) = &mut evaluating.running {
        if let Some(batch) = check_ready(task) {
            evaluating.running = None;
            for (id, module) in batch {
                keep(id, module);
            }
        } else if *compile == VelystCompile::Synchronous {
            // Cancels the batch and evaluates its sources below,
            // ahead of those queued after it.
            let mut next = mem::take(ids);
            evaluating.running = None;
            for id in mem::take(&mut evaluating.next) {
                if !next.contains(&id) {
                    next.push(id);
                }
            }
            evaluating.next = next;
        } else {
            return;
        }
    }
    if evaluating.next.is_empty() {
        return;
    }

    let batch = mem::take(&mut evaluating.next)
        .into_iter()
        .filter_map(|id| Some((id, sources.get(id)?.0.clone())))
        .collect::<Vec<_>>();
    world.file_slots.reset();
    match *compile {
        VelystCompile::Synchronous => {
            for (id, source) in batch {
                keep(id, world.eval_source(&source));
            }
        }
        VelystCompile::Asynchronous => {
            let ids = batch.iter().map(|(id, _)| *id).collect();
            let world = world.to_owned_world();
            let task =
                AsyncComputeTaskPool::get().spawn(async move {
                    let world = world.as_world();
                    batch
                        .into_iter()
                        .map(|(id, source)| {
                            (id, world.eval_source(&source))
                        })
                        .collect()
                });
            evaluating.running = Some((ids, task));
        }
    }
}

/// A [`VelystSource`] evaluated into a new module.
#[derive(Message, Debug, Clone, Copy)]
pub struct VelystSourceEvaluated(pub AssetId<VelystSource>);

#[derive(Resource, Default, Deref, DerefMut)]
pub struct VelystModules(HashMap<AssetId<VelystSource>, Module>);

/// A Typst [`Source`]: a `.typ` file loaded as an asset, or one
/// created at runtime ([`VelystSource::new`]).
#[derive(Asset, TypePath, Deref)]
pub struct VelystSource(pub(super) Source);

impl VelystSource {
    /// A source with `text` at `path` in the project, identified the
    /// same way as a loaded file. `path` is a plain relative path
    /// such as `typst/ui.typ`.
    pub fn new(
        path: impl AsRef<Path>,
        text: impl Into<String>,
    ) -> io::Result<Self> {
        let path = typst_path(path.as_ref())?;
        let id = FileId::new(RootedPath::new(
            typst::syntax::VirtualRoot::Project,
            VirtualPath::new(&path).map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidInput, e)
            })?,
        ));
        Ok(Self(Source::new(id, text.into())))
    }

    /// Replaces the text. When modified through
    /// [`Assets::get_mut`](bevy::asset::Assets::get_mut), the source is
    /// re-evaluated and functions from it are recompiled.
    pub fn set_text(&mut self, text: &str) {
        self.0.replace(text);
    }
}

#[derive(Default, TypePath)]
pub struct VelystSourceLoader;

impl AssetLoader for VelystSourceLoader {
    type Asset = VelystSource;

    type Settings = ();

    type Error = std::io::Error;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _settings: &Self::Settings,
        load_context: &mut LoadContext<'_>,
    ) -> Result<Self::Asset, Self::Error> {
        let mut text = String::new();
        reader.read_to_string(&mut text).await?;
        VelystSource::new(load_context.path().path(), text)
    }

    fn extensions(&self) -> &[&str] {
        &["typ"]
    }
}

/// The Typst path of an asset: its components joined with `/`.
///
/// Components are split on the platform's separators, so a Windows
/// path such as `typst\ui.typ` (as the file watcher reports it on hot
/// reload) maps to `typst/ui.typ`, matching the path from the initial
/// load. On other platforms a backslash is part of the file name, and
/// Typst rejects it. The asset source and label are excluded.
fn typst_path(path: &Path) -> io::Result<String> {
    let invalid = |msg: &str| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{msg}: {}", path.display()),
        )
    };
    path.components()
        .filter(|c| *c != Component::CurDir)
        .map(|c| match c {
            Component::Normal(s) => s
                .to_str()
                .ok_or_else(|| invalid("asset path is not UTF-8")),
            _ => Err(invalid(
                "asset path is not a plain relative path",
            )),
        })
        .collect::<io::Result<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use typst::foundations::Bytes;

    use bevy::ecs::system::RunSystemOnce;
    use typst::layout::{Abs, Axes, Region, Size};
    use velyst_world::{
        TypstRoot, VelystFiles, VelystWorld, VelystWorldPlugin,
    };

    use crate::func::{TypstFuncAppExt, VelystContent, VelystFunc};
    use crate::testing::{text_of, update_until};

    crate::typst_func!("main", struct MainFunc {});

    #[test]
    fn a_function_shows_what_a_changed_import_gives() {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            VelystWorldPlugin::default(),
            TypstAssetPlugin,
        ))
        .register_typst_func::<MainFunc>();
        let root = app.world().resource::<TypstRoot>().to_path_buf();
        let hand_over = |app: &mut App, label: &str| {
            app.world_mut().resource_mut::<VelystFiles>().insert(
                root.join("lib.typ"),
                Bytes::new(
                    format!("#let label = [{label}]").into_bytes(),
                ),
            );
        };
        hand_over(&mut app, "old");
        let main = Source::new(
            FileId::new(RootedPath::new(
                typst::syntax::VirtualRoot::Project,
                VirtualPath::new("main.typ").unwrap(),
            )),
            "#import \"lib.typ\": label\n#let main() = label".into(),
        );
        let handle = app
            .world_mut()
            .resource_mut::<Assets<VelystSource>>()
            .add(VelystSource(main));
        let shown = app
            .world_mut()
            .spawn((
                VelystFunc::new(handle, MainFunc {}),
                Visibility::default(),
            ))
            .id();
        update_until(&mut app, |app| {
            laid_out_text(app, shown) == "old"
        });

        hand_over(&mut app, "new");
        update_until(&mut app, |app| {
            laid_out_text(app, shown) == "new"
        });
    }

    #[test]
    fn a_function_shows_a_source_written_while_the_app_runs() {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            VelystWorldPlugin::default(),
            TypstAssetPlugin,
        ))
        .register_typst_func::<MainFunc>();
        let handle = app
            .world_mut()
            .resource_mut::<Assets<VelystSource>>()
            .add(
                VelystSource::new(
                    "written.typ",
                    "#let main() = [one]",
                )
                .unwrap(),
            );
        let shown = app
            .world_mut()
            .spawn((
                VelystFunc::new(handle.clone(), MainFunc {}),
                Visibility::default(),
            ))
            .id();
        update_until(&mut app, |app| {
            laid_out_text(app, shown) == "one"
        });

        app.world_mut()
            .resource_mut::<Assets<VelystSource>>()
            .get_mut(&handle)
            .unwrap()
            .set_text("#let main() = [two]");
        update_until(&mut app, |app| {
            laid_out_text(app, shown) == "two"
        });
    }

    /// The text of the function on `shown`, laid out.
    fn laid_out_text(app: &mut App, shown: Entity) -> String {
        let content = app
            .world()
            .get::<VelystContent>(shown)
            .unwrap()
            .0
            .clone();
        app.world_mut()
            .run_system_once(move |world: VelystWorld| {
                let region = Region::new(
                    Size::splat(Abs::pt(200.0)),
                    Axes::splat(false),
                );
                text_of(
                    &world.layout_frame(&content, region).unwrap(),
                )
            })
            .unwrap()
    }

    #[test]
    fn a_source_is_evaluated_again_once_its_import_is_handed_over() {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            VelystWorldPlugin::default(),
            TypstAssetPlugin,
        ));
        let main = Source::new(
            FileId::new(RootedPath::new(
                typst::syntax::VirtualRoot::Project,
                VirtualPath::new("main.typ").unwrap(),
            )),
            r#"#import "lib.typ": answer"#.into(),
        );
        // Held, so the source stays loaded.
        let handle = app
            .world_mut()
            .resource_mut::<Assets<VelystSource>>()
            .add(VelystSource(main));
        let id = handle.id();
        app.update();
        update_until(&mut app, |app| {
            let evaluating = app.world().resource::<Evaluating>();
            evaluating.running.is_none() && evaluating.next.is_empty()
        });
        assert!(
            !app.world()
                .resource::<VelystModules>()
                .contains_key(&id),
            "lib.typ isn't there yet"
        );

        let root = app.world().resource::<TypstRoot>().to_path_buf();
        app.world_mut().resource_mut::<VelystFiles>().insert(
            root.join("lib.typ"),
            Bytes::new(b"#let answer = 42"),
        );
        update_until(&mut app, |app| {
            app.world()
                .resource::<VelystModules>()
                .get(&id)
                .is_some_and(|module| {
                    module.scope().get("answer").is_some()
                })
        });
    }

    #[test]
    fn a_synchronous_update_does_not_wait_for_an_asynchronous_batch()
    {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            VelystWorldPlugin::default(),
            TypstAssetPlugin,
        ));
        let add = |app: &mut App, path: &str, text: &str| {
            app.world_mut()
                .resource_mut::<Assets<VelystSource>>()
                .add(VelystSource::new(path, text).unwrap())
        };
        let slow = add(
            &mut app,
            "slow.typ",
            "#for _ in range(5000000) {}\n#let done = true",
        );
        app.update();
        app.update();
        assert!(
            app.world().resource::<Evaluating>().running.is_some(),
            "evaluating the slow source"
        );

        app.insert_resource(VelystCompile::Synchronous);
        let fast = add(&mut app, "fast.typ", "#let answer = 42");
        app.update();
        app.update();
        let modules = app.world().resource::<VelystModules>();
        assert!(modules.contains_key(&fast.id()));
        assert!(modules.contains_key(&slow.id()));
    }

    #[test]
    fn forward_slashes_are_kept() {
        let path = Path::new("typst/client/in_lobby.typ");
        assert_eq!(
            typst_path(path).unwrap(),
            "typst/client/in_lobby.typ"
        );
    }

    #[cfg(windows)]
    #[test]
    fn backslashes_become_forward_slashes() {
        let path = Path::new(r"typst\client\in_lobby.typ");
        assert_eq!(
            typst_path(path).unwrap(),
            "typst/client/in_lobby.typ"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn backslash_stays_in_the_name() {
        let path = Path::new(r"typst\in_lobby.typ");
        assert_eq!(typst_path(path).unwrap(), r"typst\in_lobby.typ");
    }

    #[test]
    fn current_dir_is_skipped() {
        let path = Path::new("./typst/in_lobby.typ");
        assert_eq!(typst_path(path).unwrap(), "typst/in_lobby.typ");
    }

    #[test]
    fn parent_and_absolute_paths_are_rejected() {
        assert!(typst_path(Path::new("../outside.typ")).is_err());
        assert!(typst_path(Path::new("/abs/main.typ")).is_err());
    }
}

// /// An arbitrary file required by Typst compiler,
// /// stored in [`Bytes`] format.
// #[derive(Asset, TypePath, Deref)]
// pub struct TypstFile(Bytes);

// #[derive(Default)]
// pub struct TypstFileLoader;

// impl AssetLoader for TypstFileLoader {
//     type Asset = TypstFile;

//     type Settings = ();

//     type Error = std::io::Error;

//     async fn load(
//         &self,
//         reader: &mut dyn Reader,
//         _settings: &Self::Settings,
//         _load_context: &mut LoadContext<'_>,
//     ) -> Result<Self::Asset, Self::Error> {
//         let mut bytes = Vec::new();
//         reader.read_to_end(&mut bytes).await?;

//         let source = Bytes::new(bytes);

//         Ok(TypstFile(source))
//     }
// }
