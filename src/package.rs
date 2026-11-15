use std::env;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tokio::fs;

use crate::config::{BuiltinCatalog, Config};
use crate::device::{self, Device};
use crate::error::{PhoneError, Result};
use crate::scan::{ApkMetadata, inspect_all, scan_with_clamav};

#[derive(Clone, Debug)]
pub struct InstallReport {
    pub packages: Vec<ApkMetadata>,
    pub output: String,
}

pub struct PreparedInstall {
    pub staged: StagedApks,
    pub packages: Vec<ApkMetadata>,
    pub clamav_output: String,
}

#[derive(Clone, Debug)]
pub struct PackageInfo {
    pub package: String,
    pub version_name: Option<String>,
    pub version_code: Option<String>,
    pub permissions: Vec<String>,
    pub raw: String,
}

pub struct StagedApks {
    pub root: PathBuf,
    pub files: Vec<PathBuf>,
}

impl StagedApks {
    pub async fn cleanup(self) -> Result<()> {
        if fs::try_exists(&self.root).await? {
            fs::remove_dir_all(self.root).await?;
        }
        Ok(())
    }
}

pub async fn collect_apks(path: &Path) -> Result<Vec<PathBuf>> {
    let metadata = fs::metadata(path).await.map_err(|error| {
        PhoneError::ScanBlocked(format!("cannot read APK input {}: {error}", path.display()))
    })?;
    let mut files = if metadata.is_file() {
        vec![path.to_owned()]
    } else if metadata.is_dir() {
        let mut entries = fs::read_dir(path).await?;
        let mut files = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("apk"))
            {
                files.push(path);
            }
        }
        files
    } else {
        Vec::new()
    };
    files.sort_by_key(|file| {
        if file.file_name().and_then(|name| name.to_str()) == Some("base.apk") {
            0
        } else {
            1
        }
    });
    if files.is_empty() {
        return Err(PhoneError::ScanBlocked(format!(
            "{} contains no APK files",
            path.display()
        )));
    }
    Ok(files)
}

pub async fn stage_apks(paths: &[PathBuf]) -> Result<StagedApks> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let root = env::temp_dir().join(format!("phone-apk-{}-{stamp}", std::process::id()));
    if fs::try_exists(&root).await? {
        return Err(PhoneError::ScanBlocked(format!(
            "refusing to reuse staging directory {}",
            root.display()
        )));
    }
    fs::create_dir_all(&root).await?;
    fs::set_permissions(&root, Permissions::from_mode(0o700)).await?;
    let mut staged = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                PhoneError::ScanBlocked(format!("invalid APK filename {}", path.display()))
            })?;
        let destination = root.join(format!("{index:03}-{name}"));
        fs::copy(path, &destination).await?;
        staged.push(destination);
    }
    Ok(StagedApks {
        root,
        files: staged,
    })
}

pub async fn scan_input(path: &Path) -> Result<(StagedApks, Vec<ApkMetadata>, String)> {
    let inputs = collect_apks(path).await?;
    let staged = stage_apks(&inputs).await?;
    let metadata = match inspect_all(&staged.files).await {
        Ok(metadata) => metadata,
        Err(error) => {
            let _ = staged.cleanup().await;
            return Err(error);
        }
    };
    let clamav = match scan_with_clamav(&staged.files).await {
        Ok(output) => output,
        Err(error) => {
            let _ = staged.cleanup().await;
            return Err(error);
        }
    };
    Ok((staged, metadata, clamav))
}

pub async fn prepare_install(path: &Path) -> Result<PreparedInstall> {
    let (staged, packages, clamav_output) = scan_input(path).await?;
    Ok(PreparedInstall {
        staged,
        packages,
        clamav_output,
    })
}

pub async fn install_prepared(device: &Device, prepared: PreparedInstall) -> Result<InstallReport> {
    let mut args = if prepared.staged.files.len() == 1 {
        vec!["install".to_owned(), "-r".to_owned()]
    } else {
        vec!["install-multiple".to_owned(), "-r".to_owned()]
    };
    args.extend(
        prepared
            .staged
            .files
            .iter()
            .map(|file| file.to_string_lossy().into_owned()),
    );
    let output = device::run_adb_raw(Some(&device.serial), &args).await?;
    let report = InstallReport {
        packages: prepared.packages.clone(),
        output: String::from_utf8_lossy(&output.stdout).trim().to_owned(),
    };
    prepared.staged.cleanup().await?;
    Ok(report)
}

pub async fn install_path(device: &Device, path: &Path) -> Result<InstallReport> {
    let prepared = prepare_install(path).await?;
    install_prepared(device, prepared).await
}

pub async fn resolve_exact_target(
    device: &Device,
    config: &Config,
    catalog: &BuiltinCatalog,
    target: &str,
) -> Result<String> {
    if target.contains('.') && is_safe_package_id(target) {
        return Ok(target.to_owned());
    }
    if let Some(package) = config.aliases.get(target) {
        if !is_safe_package_id(package) {
            return Err(PhoneError::Config(format!(
                "configured alias `{target}` does not contain a valid package ID"
            )));
        }
        return Ok(package.clone());
    }
    if let Some(builtin) = catalog.apps.iter().find(|app| app.alias == target) {
        let installed = device::list_apps(device).await?;
        if let Some(package) = builtin
            .package_candidates
            .iter()
            .find(|candidate| installed.iter().any(|app| &app.package == *candidate))
        {
            return Ok(package.clone());
        }
        return Err(PhoneError::Device(format!(
            "{} is not installed on {}",
            builtin.label,
            device.display_name()
        )));
    }
    Err(PhoneError::Device(format!(
        "package target `{target}` must be an exact package ID or configured alias"
    )))
}

pub async fn inspect_package(device: &Device, package: &str) -> Result<PackageInfo> {
    if !is_safe_package_id(package) {
        return Err(PhoneError::Device(format!(
            "invalid package ID `{package}`"
        )));
    }
    let raw = device::adb_text(
        Some(&device.serial),
        &[
            "shell".to_owned(),
            "dumpsys".to_owned(),
            "package".to_owned(),
            package.to_owned(),
        ],
    )
    .await?;
    let mut version_name = None;
    let mut version_code = None;
    let mut permissions = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if version_name.is_none() {
            version_name = trimmed
                .split_once("versionName=")
                .map(|(_, value)| value.split_whitespace().next().unwrap_or(value).to_owned());
        }
        if version_code.is_none() {
            version_code = trimmed
                .split_once("versionCode=")
                .map(|(_, value)| value.split_whitespace().next().unwrap_or(value).to_owned());
        }
        if let Some(permission) = trimmed.strip_prefix("android.permission.") {
            permissions.push(format!("android.permission.{permission}"));
        }
        if trimmed.starts_with("android.permission.") {
            permissions.push(trimmed.to_owned());
        }
    }
    permissions.sort();
    permissions.dedup();
    Ok(PackageInfo {
        package: package.to_owned(),
        version_name,
        version_code,
        permissions,
        raw,
    })
}

pub async fn uninstall(device: &Device, package: &str) -> Result<String> {
    run_package_command(device, &["uninstall", "--user", "0", package]).await
}

pub async fn clear_data(device: &Device, package: &str) -> Result<String> {
    run_package_command(device, &["clear", package]).await
}

pub async fn grant(device: &Device, package: &str, permission: &str) -> Result<String> {
    validate_permission(permission)?;
    run_package_command(device, &["grant", package, permission]).await
}

pub async fn revoke(device: &Device, package: &str, permission: &str) -> Result<String> {
    validate_permission(permission)?;
    run_package_command(device, &["revoke", package, permission]).await
}

async fn run_package_command(device: &Device, command: &[&str]) -> Result<String> {
    let mut args = vec!["shell".to_owned(), "pm".to_owned()];
    args.extend(command.iter().map(|value| (*value).to_owned()));
    let output = device::run_adb_raw(Some(&device.serial), &args).await?;
    Ok(format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .trim()
    .to_owned())
}

fn validate_permission(permission: &str) -> Result<()> {
    if permission.is_empty()
        || !permission.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '.'
        })
    {
        return Err(PhoneError::Device(format!(
            "invalid permission `{permission}`"
        )));
    }
    Ok(())
}

pub fn is_safe_package_id(package: &str) -> bool {
    package.contains('.')
        && package.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
}

pub async fn is_system_package(device: &Device, package: &str) -> Result<bool> {
    if let Some(app) = device::list_apps(device)
        .await?
        .into_iter()
        .find(|app| app.package == package)
    {
        return Ok(app.system);
    }
    let raw = device::adb_text(
        Some(&device.serial),
        &[
            "shell".to_owned(),
            "dumpsys".to_owned(),
            "package".to_owned(),
            package.to_owned(),
        ],
    )
    .await?;
    Ok(raw.lines().any(|line| {
        let Some(path) = line.trim().strip_prefix("codePath=") else {
            return false;
        };
        ["/system/", "/system_ext/", "/product/", "/vendor/", "/odm/"]
            .iter()
            .any(|prefix| path.starts_with(prefix))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn collects_and_orders_split_apks() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("config.apk"), b"x")
            .await
            .unwrap();
        fs::write(temp.path().join("base.apk"), b"x").await.unwrap();
        let files = collect_apks(temp.path()).await.unwrap();
        assert_eq!(files[0].file_name().unwrap(), "base.apk");
    }

    #[test]
    fn rejects_ambiguous_management_targets() {
        assert!(!is_safe_package_id("star"));
        assert!(is_safe_package_id("com.example.app"));
    }

    #[test]
    fn validates_permission_names() {
        assert!(validate_permission("android.permission.CAMERA").is_ok());
        assert!(validate_permission("permission;rm").is_err());
    }
}
