#[cfg(not(target_arch = "wasm32"))]
use std::fs;
use std::path::{Path, PathBuf};

use bevy_ecs::resource::Resource;
use ecow::eco_format;
use typst::diag::{FileError, FileResult, PackageError};
use typst::syntax::package::PackageSpec;

use crate::VelystFiles;

/// Whether Typst packages can be downloaded from the internet, and
/// the folder they are kept in, as `<namespace>/<name>/<version>`.
#[derive(Resource, Debug, Clone)]
pub struct TypstPackageDownload {
    pub enabled: bool,
    pub cache_dir: PathBuf,
}

/// Returns the local cache directory for a package, downloading it
/// first if it is not already present and downloading is enabled.
pub(crate) fn prepare_package(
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

    tracing::info!("Downloading typst package {spec} from {url}");

    let response = ureq::get(&url).call().map_err(|e| {
        FileError::Package(PackageError::NetworkFailed(Some(
            eco_format!("{e}"),
        )))
    })?;

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| {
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
    let _ = fs::remove_dir_all(&tmp_dest);

    let decoder = flate2::read::GzDecoder::new(body.as_slice());
    tar::Archive::new(decoder).unpack(&tmp_dest).map_err(|e| {
        FileError::Package(PackageError::MalformedArchive(Some(
            eco_format!("{e}"),
        )))
    })?;

    fs::rename(&tmp_dest, dest).map_err(|e| {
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
