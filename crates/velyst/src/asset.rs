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
) {
    let mut reset = false;

    for asset_event in evr_asset_event.read() {
        match asset_event {
            AssetEvent::Added { id }
            | AssetEvent::Modified { id } => {
                let Some(source) = sources.get(*id) else {
                    continue;
                };

                // Reset the file slots if this is the first
                // compilation in this frame.
                if !reset {
                    let mut file_slots =
                        world.file_slots.lock().unwrap();
                    for slot in file_slots.values_mut() {
                        slot.reset()
                    }
                    reset = true;
                }

                if let Some(module) = world.eval_source(&source.0) {
                    modules.insert(*id, module);
                }
            }
            AssetEvent::Removed { id }
            | AssetEvent::Unused { id } => {
                modules.remove(id);
            }
            AssetEvent::LoadedWithDependencies { .. } => {}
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

    use super::typst_path;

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
