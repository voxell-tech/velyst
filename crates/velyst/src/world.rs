use std::path::PathBuf;
use std::time::Duration;

use bevy::prelude::*;
use bevy::time::common_conditions::on_timer;
use velyst_world::{
    TypstDateTime, TypstFileSlots, TypstFonts, TypstLibrary,
    TypstPackageDownload, TypstRoot, VelystFiles,
};

/// Puts [`velyst_world`]'s pieces in the app, with Bevy's asset
/// folder as the root, and keeps the clock.
pub struct VelystWorldPlugin;

impl Plugin for VelystWorldPlugin {
    fn build(&self, app: &mut App) {
        let assets =
            asset_base().join(AssetPlugin::default().file_path);
        if !app.world().contains_resource::<TypstRoot>() {
            app.insert_resource(TypstRoot(assets.clone()));
        }
        if !app.world().contains_resource::<TypstPackageDownload>() {
            app.insert_resource(TypstPackageDownload {
                enabled: cfg!(debug_assertions),
                cache_dir: assets.join("typst_packages"),
            });
        }
        app.init_resource::<TypstLibrary>()
            .init_resource::<TypstFonts>()
            .init_resource::<VelystFiles>()
            .init_resource::<TypstDateTime>()
            .init_resource::<TypstFileSlots>();

        app.add_systems(
            Update,
            // Date time only goes down to the second,
            // so we don't need to update every frame.
            update_date_time.run_if(on_timer(Duration::from_secs(1))),
        );
    }
}

fn update_date_time(mut date_time: ResMut<TypstDateTime>) {
    *date_time = TypstDateTime::default();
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
