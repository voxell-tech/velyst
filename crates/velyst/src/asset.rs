use std::io;
use std::path::{Component, Path};

use bevy::asset::io::Reader;
use bevy::asset::{AssetLoader, AsyncReadExt, LoadContext};
use bevy::platform::collections::HashMap;
use bevy::prelude::*;
use typst::foundations::Module;
use typst::syntax::{FileId, RootedPath, Source, VirtualPath};

use crate::world::VelystWorld;

pub struct TypstAssetPlugin;

impl Plugin for TypstAssetPlugin {
    fn build(&self, app: &mut App) {
        app.init_asset::<VelystSource>()
            .init_asset_loader::<VelystSourceLoader>()
            .init_resource::<VelystModules>()
            .add_systems(PreUpdate, eval_source);
    }
}

fn eval_source(
    world: VelystWorld,
    mut evr_asset_event: MessageReader<AssetEvent<VelystSource>>,
    mut modules: ResMut<VelystModules>,
    sources: Res<Assets<VelystSource>>,
    mut files_seen: Local<u64>,
) {
    let mut changed = Vec::new();
    for asset_event in evr_asset_event.read() {
        match asset_event {
            AssetEvent::Added { id }
            | AssetEvent::Modified { id } => {
                if !changed.contains(id) {
                    changed.push(*id);
                }
            }
            AssetEvent::Removed { id }
            | AssetEvent::Unused { id } => {
                modules.remove(id);
            }
            AssetEvent::LoadedWithDependencies { .. } => {}
        }
    }
    // A file handed over or taken back can change what any loaded
    // source imports, so then every one is evaluated again.
    let files_changed = *files_seen != world.files.changes();
    *files_seen = world.files.changes();
    if files_changed {
        changed = sources.ids().collect();
    }
    if changed.is_empty() {
        return;
    }

    // What was read for the last compilation may be out of date.
    for slot in world.file_slots.lock().unwrap().values_mut() {
        slot.reset()
    }
    for id in changed {
        let Some(source) = sources.get(id) else {
            continue;
        };
        if let Some(module) = world.eval_source(&source.0) {
            modules.insert(id, module);
        }
    }
}

#[derive(Resource, Default, Deref, DerefMut)]
pub struct VelystModules(HashMap<AssetId<VelystSource>, Module>);

/// A Typst [`Source`] file loaded from disk.
#[derive(Asset, TypePath, Deref)]
pub struct VelystSource(pub(super) Source);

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

        let path = typst_path(load_context.path().path())?;
        let source = Source::new(
            FileId::new(RootedPath::new(
                typst::syntax::VirtualRoot::Project,
                VirtualPath::new(&path).map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidInput, e)
                })?,
            )),
            text,
        );

        Ok(VelystSource(source))
    }

    fn extensions(&self) -> &[&str] {
        &["typ"]
    }
}

/// The Typst path of an asset: its components joined with `/`.
///
/// Splitting by components follows the platform's separators, so a
/// Windows path such as `typst\ui.typ` (as the file watcher reports
/// it on hot reload) gives `typst/ui.typ`, the same path as the first
/// load. Elsewhere a backslash stays part of the name, and Typst
/// rejects it. The asset source and label are not part of the path.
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
    use crate::world::files::VelystFiles;
    use crate::world::{TypstRoot, VelystWorldPlugin};

    #[test]
    fn a_source_is_evaluated_again_once_its_import_is_handed_over() {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            VelystWorldPlugin,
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
        app.update();
        assert!(
            !app.world()
                .resource::<VelystModules>()
                .contains_key(&id),
            "lib.typ isn't there yet"
        );

        let root = app.world().resource::<TypstRoot>().to_path_buf();
        app.world().resource::<VelystFiles>().insert(
            root.join("lib.typ"),
            b"#let answer = 42".to_vec(),
        );
        app.update();
        let modules = app.world().resource::<VelystModules>();
        assert!(modules[&id].scope().get("answer").is_some());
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
