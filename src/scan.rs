use std::env;
use std::path::{Path, PathBuf};
use std::process::Output;

use apk_info::Apk;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::error::{PhoneError, Result};

const CLAMAV_IMAGE: &str = "clamav/clamav:latest";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ApkMetadata {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub package: String,
    pub main_activity: Option<String>,
    pub signer: String,
    pub permissions: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub metadata: Vec<ApkMetadata>,
    pub clamav_output: String,
}

pub async fn inspect_apk(path: &Path) -> Result<ApkMetadata> {
    if path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        != Some("apk".to_owned())
    {
        return Err(PhoneError::ScanBlocked(format!(
            "{} is not an APK file",
            path.display()
        )));
    }
    let metadata = fs::metadata(path).await?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(PhoneError::ScanBlocked(format!(
            "{} is empty or not a regular file",
            path.display()
        )));
    }
    let parse_path = path.to_owned();
    let (package, main_activity) = tokio::task::spawn_blocking(move || {
        let apk = Apk::new(&parse_path).map_err(|error| format!("{error:?}"))?;
        let package = apk
            .get_package_name()
            .ok_or_else(|| "has no package name".to_owned())?
            .to_owned();
        Ok::<_, String>((package, apk.get_main_activity().map(str::to_owned)))
    })
    .await
    .map_err(|error| PhoneError::ScanBlocked(format!("APK parser task failed: {error}")))?
    .map_err(|error| {
        PhoneError::ScanBlocked(format!(
            "{} is not a parseable APK: {error}",
            path.display()
        ))
    })?;
    if !is_package_id(&package) {
        return Err(PhoneError::ScanBlocked(format!(
            "{} contains an invalid Android package ID `{package}`",
            path.display()
        )));
    }
    let (sha256, signer, permissions) =
        tokio::join!(sha256(path), signer_summary(path), permissions(path));
    Ok(ApkMetadata {
        path: path.to_string_lossy().into_owned(),
        size: metadata.len(),
        sha256: sha256?,
        package,
        main_activity,
        signer: signer?,
        permissions,
    })
}

pub async fn inspect_all(paths: &[PathBuf]) -> Result<Vec<ApkMetadata>> {
    let mut metadata = Vec::with_capacity(paths.len());
    for path in paths {
        metadata.push(inspect_apk(path).await?);
    }
    Ok(metadata)
}

pub async fn scan_with_clamav(paths: &[PathBuf]) -> Result<String> {
    if paths.is_empty() {
        return Err(PhoneError::ScanBlocked(
            "no APK files were provided".to_owned(),
        ));
    }
    ensure_image().await?;
    let parent = paths[0]
        .parent()
        .ok_or_else(|| PhoneError::ScanBlocked("staged APK has no parent directory".to_owned()))?;
    let output = docker_output(&[
        "run".to_owned(),
        "--rm".to_owned(),
        "--cpus=1".to_owned(),
        "--network=bridge".to_owned(),
        "-v".to_owned(),
        format!("{}:/scan:ro", parent.display()),
        "--entrypoint".to_owned(),
        "sh".to_owned(),
        CLAMAV_IMAGE.to_owned(),
        "-c".to_owned(),
        "freshclam && clamscan --infected --no-summary /scan".to_owned(),
    ])
    .await?;
    let combined = combine_output(&output);
    if !output.status.success() {
        return Err(PhoneError::ScanBlocked(format!(
            "ClamAV rejected or could not scan the staged APKs: {}",
            combined.trim()
        )));
    }
    Ok(combined)
}

pub async fn scan_apks(paths: &[PathBuf]) -> Result<ScanReport> {
    let metadata = inspect_all(paths).await?;
    let clamav_output = scan_with_clamav(paths).await?;
    Ok(ScanReport {
        metadata,
        clamav_output,
    })
}

async fn sha256(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 1024 * 128];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

async fn signer_summary(path: &Path) -> Result<String> {
    let program = env::var_os("APKSIGNER").unwrap_or_else(|| "apksigner".into());
    let output = Command::new(&program)
        .args(["verify", "--print-certs"])
        .arg(path)
        .output()
        .await
        .map_err(|error| {
            PhoneError::ScanBlocked(format!(
                "APK signature verification is unavailable ({program:?}): {error}"
            ))
        })?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .unwrap_or("verified")
            .to_owned())
    } else {
        Err(PhoneError::ScanBlocked(format!(
            "verification failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

fn is_package_id(value: &str) -> bool {
    value.contains('.')
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
}

async fn permissions(path: &Path) -> Vec<String> {
    let Some(program) = env::var_os("AAPT").or_else(|| Some("aapt".into())) else {
        return Vec::new();
    };
    let Ok(output) = Command::new(&program)
        .args(["dump", "permissions"])
        .arg(path)
        .output()
        .await
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            line.split_once("name='")?
                .1
                .split_once('\'')
                .map(|(name, _)| name.to_owned())
        })
        .collect()
}

async fn ensure_image() -> Result<()> {
    let inspect = Command::new("docker")
        .args(["image", "inspect", CLAMAV_IMAGE])
        .output()
        .await;
    match inspect {
        Ok(output) if output.status.success() => Ok(()),
        Ok(_) => {
            let output = Command::new("docker")
                .args(["pull", CLAMAV_IMAGE])
                .output()
                .await?;
            if output.status.success() {
                Ok(())
            } else {
                Err(PhoneError::ScanBlocked(format!(
                    "unable to pull {CLAMAV_IMAGE}: {}",
                    combine_output(&output).trim()
                )))
            }
        }
        Err(error) => Err(PhoneError::ScanBlocked(format!(
            "Docker is unavailable: {error}"
        ))),
    }
}

async fn docker_output(args: &[String]) -> Result<Output> {
    let output = Command::new("docker")
        .args(args)
        .output()
        .await
        .map_err(|error| PhoneError::ScanBlocked(format!("Docker scan unavailable: {error}")))?;
    if output.status.code() == Some(125) {
        return Err(PhoneError::ScanBlocked(format!(
            "Docker could not start the ClamAV scan: {}",
            combine_output(&output).trim()
        )));
    }
    Ok(output)
}

fn combine_output(output: &Output) -> String {
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.stderr.is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    combined
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hashes_are_stable() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        temp.as_file().set_len(0).unwrap();
        fs::write(temp.path(), b"phone").await.unwrap();
        assert_eq!(
            sha256(temp.path()).await.unwrap(),
            "45569da57f4b7bf472d7a864ef4781451cae6383fee9fb0ae40c59aa1ce475b7"
        );
    }

    #[tokio::test]
    async fn rejects_non_apk_extension_before_parser() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        assert!(inspect_apk(temp.path()).await.is_err());
    }
}
