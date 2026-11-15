use std::collections::BTreeMap;
use std::env;
use std::io::Cursor;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use apk_info::Apk;
use image::{DynamicImage, ImageFormat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::AsyncWriteExt;

use crate::device::{self, AndroidApp, Device};
use crate::error::{PhoneError, Result};
use crate::package::is_safe_package_id;

const CACHE_VERSION: u32 = 1;
const APK_LIST_ARGS: [&str; 6] = ["shell", "pm", "list", "packages", "-3", "-f"];

#[derive(Clone, Debug)]
struct IconPaths {
    ripped: PathBuf,
    fallback: PathBuf,
    manifest: PathBuf,
}

impl IconPaths {
    fn under(config_root: &Path) -> Self {
        let root = config_root.join("icons");
        Self {
            ripped: root.join("ripped"),
            fallback: root.join("fallback"),
            manifest: root.join("cache.json"),
        }
    }

    fn ripped_icon(&self, package: &str) -> PathBuf {
        self.ripped.join(format!("{package}.png"))
    }

    fn general_fallback(&self) -> PathBuf {
        self.fallback.join("phone-management.svg")
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct IconManifest {
    version: u32,
    apps: BTreeMap<String, CachedIcon>,
}

impl Default for IconManifest {
    fn default() -> Self {
        Self {
            version: CACHE_VERSION,
            apps: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct CachedIcon {
    version_code: u64,
    status: CachedIconStatus,
    sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum CachedIconStatus {
    Ripped,
    Unsupported,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct InstalledPackage {
    version_code: u64,
}

pub(crate) async fn sync_device(
    device: &Device,
    apps: &[AndroidApp],
    config_root: &Path,
) -> Result<BTreeMap<String, PathBuf>> {
    let paths = IconPaths::under(config_root);
    fs::create_dir_all(&paths.ripped).await?;
    fs::create_dir_all(&paths.fallback).await?;

    let mut manifest = read_manifest(&paths.manifest).await?;
    validate_manifest(&manifest)?;
    let installed = package_versions(device).await.ok();
    let mut manifest_changed = false;
    let mut choices = BTreeMap::new();

    for app in apps
        .iter()
        .filter(|app| !app.system && is_safe_package_id(&app.package))
    {
        let installed_version = installed
            .as_ref()
            .and_then(|packages| packages.get(&app.package))
            .map(|package| package.version_code);
        let cached = manifest.apps.get(&app.package).cloned();

        if let Some(version_code) = installed_version
            && should_extract(&paths, &app.package, version_code, cached.as_ref()).await
        {
            match pull_and_extract_icon(device, &app.package).await {
                Ok(Some(png)) => {
                    let digest = sha256(&png);
                    store_icon(&paths.ripped_icon(&app.package), &png, &digest).await?;
                    manifest.apps.insert(
                        app.package.clone(),
                        CachedIcon {
                            version_code,
                            status: CachedIconStatus::Ripped,
                            sha256: Some(digest),
                        },
                    );
                    manifest_changed = true;
                }
                Ok(None) => {
                    manifest.apps.insert(
                        app.package.clone(),
                        CachedIcon {
                            version_code,
                            status: CachedIconStatus::Unsupported,
                            sha256: None,
                        },
                    );
                    manifest_changed = true;
                }
                Err(_) => {
                    // A transient ADB or APK read failure is retried on the next sync.
                }
            }
        }

        let cached = manifest.apps.get(&app.package);
        let choice = resolve_icon(&paths, &app.package, installed_version, cached).await;
        choices.insert(app.package.clone(), choice);
    }

    if manifest_changed {
        write_manifest(&paths.manifest, &manifest).await?;
    }

    Ok(choices)
}

async fn package_versions(device: &Device) -> Result<BTreeMap<String, InstalledPackage>> {
    let mut args = APK_LIST_ARGS.map(str::to_owned).to_vec();
    args.push("--show-versioncode".to_owned());
    let output = device::adb_text(Some(&device.serial), &args).await?;
    Ok(parse_package_versions(&output))
}

fn parse_package_versions(text: &str) -> BTreeMap<String, InstalledPackage> {
    let mut packages = BTreeMap::new();
    for line in text.lines() {
        let Some((_, details)) = line
            .trim()
            .strip_prefix("package:")
            .and_then(|s| s.rsplit_once('='))
        else {
            continue;
        };
        let mut fields = details.split_whitespace();
        let Some(package) = fields.next().filter(|package| is_safe_package_id(package)) else {
            continue;
        };
        let Some(version_code) = fields
            .filter_map(|field| field.strip_prefix("versionCode:"))
            .find_map(|version| version.parse::<u64>().ok())
        else {
            continue;
        };

        let installed = InstalledPackage { version_code };
        packages
            .entry(package.to_owned())
            .and_modify(|existing: &mut InstalledPackage| {
                existing.version_code = existing.version_code.max(version_code);
            })
            .or_insert(installed);
    }
    packages
}

async fn should_extract(
    paths: &IconPaths,
    package: &str,
    installed_version: u64,
    cached: Option<&CachedIcon>,
) -> bool {
    let Some(cached) = cached else {
        return true;
    };
    if installed_version > cached.version_code {
        return true;
    }
    if installed_version < cached.version_code || cached.status == CachedIconStatus::Unsupported {
        return false;
    }

    let Some(expected_digest) = cached.sha256.as_deref() else {
        return true;
    };
    match fs::read(paths.ripped_icon(package)).await {
        Ok(bytes) => sha256(&bytes) != expected_digest,
        Err(_) => true,
    }
}

async fn resolve_icon(
    paths: &IconPaths,
    package: &str,
    installed_version: Option<u64>,
    cached: Option<&CachedIcon>,
) -> PathBuf {
    if let Some(cached) = cached
        && cached.status == CachedIconStatus::Ripped
        && installed_version.is_none_or(|version| cached.version_code >= version)
        && let Some(expected_digest) = cached.sha256.as_deref()
        && let Ok(bytes) = fs::read(paths.ripped_icon(package)).await
        && sha256(&bytes) == expected_digest
    {
        return paths.ripped_icon(package);
    }

    let curated = paths.fallback.join(format!("{package}.svg"));
    if fs::try_exists(&curated).await.unwrap_or(false) {
        curated
    } else {
        paths.general_fallback()
    }
}

async fn pull_and_extract_icon(device: &Device, package: &str) -> Result<Option<Vec<u8>>> {
    let output = device::adb_text(
        Some(&device.serial),
        &[
            "shell".to_owned(),
            "pm".to_owned(),
            "path".to_owned(),
            package.to_owned(),
        ],
    )
    .await?;
    let apk_paths = parse_apk_paths(&output);
    if apk_paths.is_empty() {
        return Err(PhoneError::Device(format!(
            "ADB returned no APK paths for {package}"
        )));
    }

    let root = temporary_icon_directory(package);
    fs::create_dir(&root).await?;
    let result = async {
        fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).await?;
        pull_and_extract_files(device, &apk_paths, &root).await
    }
    .await;
    let _ = fs::remove_dir_all(root).await;
    result
}

fn parse_apk_paths(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("package:"))
        .map(str::trim)
        .filter(|path| path.starts_with('/') && path.ends_with(".apk"))
        .map(str::to_owned)
        .collect()
}

fn temporary_icon_directory(package: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    env::temp_dir().join(format!(
        "phone-icon-{}-{package}-{stamp}",
        std::process::id()
    ))
}

async fn pull_and_extract_files(
    device: &Device,
    apk_paths: &[String],
    root: &Path,
) -> Result<Option<Vec<u8>>> {
    let mut local_paths = Vec::with_capacity(apk_paths.len());
    for (index, remote) in apk_paths.iter().enumerate() {
        let filename = Path::new(remote)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .ok_or_else(|| PhoneError::Device("ADB returned an invalid APK path".to_owned()))?;
        let local = root.join(format!("{index:03}-{filename}"));
        device::run_adb_raw(
            Some(&device.serial),
            &[
                "pull".to_owned(),
                remote.clone(),
                local.to_string_lossy().into_owned(),
            ],
        )
        .await?;
        local_paths.push(local);
    }

    tokio::task::spawn_blocking(move || extract_png_from_apks(&local_paths))
        .await
        .map_err(|error| PhoneError::Device(format!("APK icon parser task failed: {error}")))
}

fn extract_png_from_apks(apks: &[PathBuf]) -> Option<Vec<u8>> {
    for path in apks {
        let Ok(apk) = Apk::new(path) else {
            continue;
        };
        let Some(icon) = apk.get_application_icon() else {
            continue;
        };
        let icon_path = apk.get_resource_value(&icon).unwrap_or(icon);
        let Ok((bytes, _compression)) = apk.read(&icon_path) else {
            continue;
        };
        if let Some(png) = normalize_png(&bytes) {
            return Some(png);
        }
    }
    None
}

fn normalize_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory(bytes).ok()?;
    encode_png(image).ok()
}

fn encode_png(image: DynamicImage) -> std::result::Result<Vec<u8>, image::ImageError> {
    let mut cursor = Cursor::new(Vec::new());
    image.write_to(&mut cursor, ImageFormat::Png)?;
    Ok(cursor.into_inner())
}

async fn store_icon(path: &Path, png: &[u8], digest: &str) -> Result<bool> {
    if let Ok(existing) = fs::read(path).await
        && sha256(&existing) == digest
    {
        return Ok(false);
    }

    let parent = path
        .parent()
        .ok_or_else(|| PhoneError::Config(format!("no parent for {}", path.display())))?;
    fs::create_dir_all(parent).await?;
    let temporary = temporary_sibling(path);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .await?;
    let result = async {
        file.write_all(png).await?;
        file.flush().await?;
        fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o644)).await?;
        fs::rename(&temporary, path).await
    }
    .await;
    if let Err(error) = result {
        let _ = fs::remove_file(temporary).await;
        return Err(error.into());
    }
    Ok(true)
}

fn temporary_sibling(path: &Path) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let filename = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".{filename}.tmp-{}-{stamp}", std::process::id()))
}

async fn read_manifest(path: &Path) -> Result<IconManifest> {
    match fs::read(path).await {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| PhoneError::Config(format!("invalid icon cache manifest: {error}"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(IconManifest::default()),
        Err(error) => Err(error.into()),
    }
}

fn validate_manifest(manifest: &IconManifest) -> Result<()> {
    if manifest.version != CACHE_VERSION
        || manifest
            .apps
            .keys()
            .any(|package| !is_safe_package_id(package))
        || manifest.apps.values().any(|cached| {
            matches!(cached.status, CachedIconStatus::Ripped) != cached.sha256.is_some()
        })
    {
        return Err(PhoneError::Config(
            "icon cache manifest is not valid for this version of Riley's Phone Manager".to_owned(),
        ));
    }
    Ok(())
}

async fn write_manifest(path: &Path, manifest: &IconManifest) -> Result<()> {
    let mut contents = serde_json::to_vec_pretty(manifest)
        .map_err(|error| PhoneError::Config(format!("serialize icon cache: {error}")))?;
    contents.push(b'\n');
    let parent = path
        .parent()
        .ok_or_else(|| PhoneError::Config(format!("no parent for {}", path.display())))?;
    fs::create_dir_all(parent).await?;
    let temporary = temporary_sibling(path);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .await?;
    let result = async {
        file.write_all(&contents).await?;
        file.flush().await?;
        fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600)).await?;
        fs::rename(&temporary, path).await
    }
    .await;
    if let Err(error) = result {
        let _ = fs::remove_file(temporary).await;
        return Err(error.into());
    }
    Ok(())
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
#[path = "app_icons/tests.rs"]
mod tests;
