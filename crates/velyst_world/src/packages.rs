#[cfg(not(target_arch = "wasm32"))]
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use bevy_ecs::resource::Resource;
use ecow::eco_format;
use typst::diag::{FileError, FileResult, PackageError};
use typst::syntax::package::PackageSpec;

use crate::VelystFiles;

/// Where Typst packages are resolved from, each stored as
/// `<namespace>/<name>/<version>`: the bundled directories, in order,
/// then the cache. With `download` enabled, missing `@preview`
/// packages are downloaded from Typst Universe into the cache.
#[derive(Resource, Debug, Clone, Default)]
pub struct TypstPackages {
    pub bundled: Vec<PathBuf>,
    pub cache: Option<PathBuf>,
    pub download: bool,
}

/// The directory of package `spec`, downloading it first if it is in
/// none of the directories and can be downloaded.
pub(crate) fn package_dir(
    files: &VelystFiles,
    spec: &PackageSpec,
    packages: &TypstPackages,
) -> FileResult<PathBuf> {
    let relative = Path::new(spec.namespace.as_str())
        .join(spec.name.as_str())
        .join(spec.version.to_string());
    let found = packages
        .bundled
        .iter()
        .chain(&packages.cache)
        .map(|dir| dir.join(&relative))
        .find(|dir| files.is_dir(dir));
    if let Some(dir) = found {
        return Ok(dir);
    }

    let not_found =
        || FileError::Package(PackageError::NotFound(spec.clone()));
    let Some(cache) = &packages.cache else {
        return Err(not_found());
    };
    // Typst Universe serves the `preview` namespace only.
    if spec.namespace != "preview" {
        return Err(not_found());
    }
    if !packages.download {
        return Err(FileError::Package(PackageError::Other(Some(
            eco_format!(
                "{spec} isn't bundled or cached, and downloading is off \
                 (`TypstPackages::download`)"
            ),
        ))));
    }
    let dir = cache.join(relative);
    // Downloads are serialized so two compiles never extract the same
    // package into the same directory. A thread that waited finds the
    // package already extracted.
    let _one_at_a_time =
        DOWNLOADING.lock().unwrap_or_else(PoisonError::into_inner);
    if !files.is_dir(&dir) {
        download_package(spec, &dir)?;
    }
    Ok(dir)
}

static DOWNLOADING: Mutex<()> = Mutex::new(());

/// The largest package download accepted.
#[cfg(not(target_arch = "wasm32"))]
const MAX_PACKAGE_BYTES: u64 = 64 * 1024 * 1024;

/// How long a package download waits to connect to Typst Universe.
#[cfg(not(target_arch = "wasm32"))]
const CONNECT_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(30);

/// Downloads a package from `packages.typst.org` and extracts it into
/// `dest`.
#[cfg(not(target_arch = "wasm32"))]
fn download_package(
    spec: &PackageSpec,
    dest: &Path,
) -> FileResult<()> {
    use std::io::Read;

    let url = format!(
        "https://packages.typst.org/{}/{}-{}.tar.gz",
        spec.namespace, spec.name, spec.version,
    );

    tracing::info!("Downloading typst package {spec} from {url}");

    let failed = |e: &dyn std::fmt::Display| {
        PackageError::NetworkFailed(Some(eco_format!("{e}")))
    };
    let response = match ureq::get(&url)
        .config()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .build()
        .call()
    {
        Ok(response) => response,
        Err(ureq::Error::StatusCode(404)) => {
            return Err(FileError::Package(PackageError::NotFound(
                spec.clone(),
            )));
        }
        Err(e) => return Err(FileError::Package(failed(&e))),
    };

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            FileError::Package(PackageError::Other(Some(
                eco_format!("{e}"),
            )))
        })?;
    }

    let mut body = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_PACKAGE_BYTES)
        .read_to_end(&mut body)
        .map_err(|e| FileError::Package(failed(&e)))?;

    // Extract into a temp sibling dir and rename into place, so an
    // interrupted extraction never leaves a partial package at `dest`
    // for `package_dir`'s existence check to mistake for complete.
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
    })
}

/// Browsers have no filesystem to extract a package into.
#[cfg(target_arch = "wasm32")]
fn download_package(
    spec: &PackageSpec,
    _dest: &Path,
) -> FileResult<()> {
    Err(FileError::Package(PackageError::NetworkFailed(Some(
        eco_format!("{spec} can't be downloaded in a browser"),
    ))))
}
