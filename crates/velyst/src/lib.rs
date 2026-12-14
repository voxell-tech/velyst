#![doc = include_str!("../README.md")]

use asset::TypstAssetPlugin;
use bevy::prelude::*;
use bevy::ui::UiSystems;
use renderer::VelystRendererPlugin;
use velyst_world::{TypstPackages, VelystWorldPlugin};

pub use bevy_vello;
pub use imaging;
pub use kanva;
pub use typst;
pub use velyst_world;

pub mod prelude {
    pub use crate::asset::{VelystModules, VelystSource};
    pub use crate::document::{
        ProcessDocument, VelystDocument, VelystDocumentPlugin,
    };
    pub use crate::ext::{ScopeError, ScopeExt, UnitExt};
    pub use crate::func::{
        TypstFunc, TypstFuncAppExt, TypstValue, VelystContent,
        VelystFunc, VelystSourceReady,
    };
    pub use crate::renderer::{
        UiScene, VelystFrame, VelystKanva, WorldScene,
    };
    pub use crate::typst_func;
    pub use crate::{VelystCompile, VelystSet};
    pub use typst::foundations::Content;
    pub use typst::foundations::NativeElement;
    pub use typst::layout::Abs;
    pub use typst::visualize as viz;
    pub use velyst_world::{
        Compiled, PagedDocument, TypstDocument, TypstFonts,
        VelystFiles, VelystWorld,
    };
}

pub mod asset;
pub mod document;
pub mod ext;
pub mod func;
pub mod renderer;
#[cfg(test)]
mod testing;

/// Plugin for loading and rendering [Typst][typst] content.
pub struct VelystPlugin;

impl Plugin for VelystPlugin {
    fn build(&self, app: &mut App) {
        app.configure_sets(
            PostUpdate,
            (
                VelystSet::PrepareFunc,
                VelystSet::Compile,
                VelystSet::Layout.in_set(UiSystems::PostLayout),
                VelystSet::PostLayout,
                VelystSet::Render,
            )
                .chain(),
        );

        let assets =
            asset_base().join(AssetPlugin::default().file_path);
        app.add_plugins((
            TypstAssetPlugin,
            VelystWorldPlugin {
                packages: TypstPackages {
                    bundled: Vec::new(),
                    cache: Some(assets.join("typst_packages")),
                    download: cfg!(debug_assertions),
                },
                root: assets,
            },
            VelystRendererPlugin,
        ));
    }
}

/// The folder Bevy's assets are read from: next to the executable (or
/// the crate, under Cargo). A browser has no such folder, so its
/// paths stay relative.
fn asset_base() -> std::path::PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    {
        bevy::asset::io::file::FileAssetReader::get_base_path()
    }
    #[cfg(target_arch = "wasm32")]
    {
        std::path::PathBuf::new()
    }
}

/// Where Velyst evaluates sources and lays out content. The resource
/// can be changed at runtime.
#[derive(Resource, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VelystCompile {
    /// As tasks on Bevy's async compute task pool, so a slow compile
    /// does not block the frame. Results appear one or more frames
    /// later. On wasm, tasks run on the main thread between frames.
    #[default]
    Asynchronous,
    /// In the frame that requests it.
    Synchronous,
}

/// Velyst rendering pipeline.
#[derive(SystemSet, Debug, Clone, Copy, Eq, PartialEq, Hash)]
pub enum VelystSet {
    /// Custom data preparation before compilation should happen here.
    PrepareFunc,
    /// Compile [`func::VelystFunc`] into [`func::VelystContent`], and
    /// [`document::VelystDocument`]s into their outputs.
    ///
    /// One system per registered [`func::TypstFunc`] type runs here.
    Compile,
    /// Layout [`func::VelystContent`] and render into
    /// [`UiVelloScene`][bevy_vello::prelude::UiVelloScene] or
    /// [`VelloScene2d`][bevy_vello::prelude::VelloScene2d]. With
    /// [`VelystCompile::Asynchronous`], this spawns layout tasks and
    /// applies the results of finished ones.
    Layout,
    /// Post-layout hook for downstream systems.
    PostLayout,
    /// Hook for downstream rendering systems.
    Render,
}
