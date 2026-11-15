use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::app_icons;
use crate::config::ConfigStore;
use crate::device::{self, AndroidApp, Device};
use crate::error::{PhoneError, Result};
use crate::package::is_safe_package_id;

const APP_PREFIX: &str = "phone-sync-";
const MENU_FILE: &str = "phone-app-sync.menu";
const MANIFEST_VERSION: u32 = 1;
const MANIFEST_OWNER: &str = "riley-phone-management";
const GENERATED_MARKER: &str = "X-Phone-Management-Generated=true";
const MANIFEST_MARKER: &str = "\"generated_by\": \"riley-phone-management\"";

#[derive(Clone, Debug)]
struct DesktopSyncPaths {
    applications: PathBuf,
    directories: PathBuf,
    menu: PathBuf,
    manifest: PathBuf,
    phone_executable: PathBuf,
    general_icon: PathBuf,
}

impl DesktopSyncPaths {
    #[cfg(test)]
    fn under(home: &Path) -> Self {
        Self::with_config_root(home, &home.join(".config/phone"))
    }

    fn with_config_root(home: &Path, config_root: &Path) -> Self {
        Self {
            applications: home.join(".local/share/applications"),
            directories: home.join(".local/share/desktop-directories"),
            menu: home
                .join(".config/menus/applications-merged")
                .join(MENU_FILE),
            manifest: home
                .join(".local/share/phone")
                .join("desktop-app-sync.json"),
            phone_executable: home.join(".local/bin/phone"),
            general_icon: config_root.join("icons/fallback/phone-management.svg"),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct SyncManifest {
    generated_by: String,
    version: u32,
    devices: Vec<SyncedDevice>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct SyncedDevice {
    serial: String,
    key: String,
    label: String,
    packages: Vec<String>,
}

struct GeneratedFile {
    path: PathBuf,
    contents: String,
    marker: &'static str,
}

struct StagedFile {
    path: PathBuf,
    temporary_path: PathBuf,
}

pub async fn sync_device(device: Device) -> Result<()> {
    let apps = device::list_apps(&device).await?;
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| PhoneError::Config("HOME is not set".to_owned()))?;
    let config = ConfigStore::from_environment();
    let paths = DesktopSyncPaths::with_config_root(&home, config.root());
    let icons = app_icons::sync_device(&device, &apps, config.root()).await?;
    sync_inventory_with_icons(&paths, &device, &apps, &icons).await?;
    refresh_desktop_caches(&paths).await;
    Ok(())
}

pub async fn sync_ready_devices(serial: Option<&str>) -> Result<usize> {
    let ready = device::ready_devices().await?;
    let devices = if let Some(serial) = serial {
        vec![device::select_device(&ready, Some(serial)).await?]
    } else {
        ready
    };
    if devices.is_empty() {
        return Err(PhoneError::Device("no ready ADB devices found".to_owned()));
    }

    sync_device_batch(devices, sync_device).await
}

async fn sync_device_batch<F, Fut>(devices: Vec<Device>, mut sync: F) -> Result<usize>
where
    F: FnMut(Device) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let total = devices.len();
    let mut synced = 0;
    let mut failures = Vec::new();
    for device in devices {
        match sync(device.clone()).await {
            Ok(()) => synced += 1,
            Err(error) => failures.push(format!("{}: {error}", device.display_name())),
        }
    }
    if failures.is_empty() {
        Ok(synced)
    } else {
        Err(PhoneError::Device(format!(
            "synced {synced} of {total} phone(s); {}",
            failures.join("; ")
        )))
    }
}

#[cfg(test)]
async fn sync_inventory(
    paths: &DesktopSyncPaths,
    device: &Device,
    apps: &[AndroidApp],
) -> Result<()> {
    sync_inventory_with_icons(paths, device, apps, &BTreeMap::new()).await
}

async fn sync_inventory_with_icons(
    paths: &DesktopSyncPaths,
    device: &Device,
    apps: &[AndroidApp],
    icons: &BTreeMap<String, PathBuf>,
) -> Result<()> {
    let mut manifest = read_manifest(&paths.manifest).await?;
    validate_manifest(&manifest)?;

    let mut app_by_package = BTreeMap::new();
    for app in apps
        .iter()
        .filter(|app| !app.system && is_safe_package_id(&app.package))
    {
        app_by_package
            .entry(app.package.clone())
            .or_insert_with(|| app.clone());
    }

    let key = device_key(&device.serial);
    let record = SyncedDevice {
        serial: device.serial.clone(),
        key: key.clone(),
        label: device.display_name(),
        packages: app_by_package.keys().cloned().collect(),
    };
    if let Some(previous) = manifest
        .devices
        .iter_mut()
        .find(|previous| previous.serial == device.serial)
    {
        *previous = record;
    } else {
        manifest.devices.push(record);
    }
    manifest
        .devices
        .sort_by(|left, right| left.serial.cmp(&right.serial));

    let mut expected_files = BTreeSet::new();
    let mut generated_files = Vec::new();
    for app in app_by_package.values() {
        let filename = app_launcher_filename(device, &app.package);
        expected_files.insert(filename.clone());
        let icon = icons.get(&app.package).unwrap_or(&paths.general_icon);
        let contents = render_app_launcher(paths, device, app, icon)?;
        generated_files.push(GeneratedFile {
            path: paths.applications.join(filename),
            contents,
            marker: GENERATED_MARKER,
        });
    }

    let directory_filename = phone_directory_filename(&key);
    let directory_contents =
        render_phone_directory(&format!("Riley's phone - {}", device.display_name()));
    generated_files.push(GeneratedFile {
        path: paths.directories.join(directory_filename),
        contents: directory_contents,
        marker: GENERATED_MARKER,
    });

    let manifest_text = render_manifest(&manifest)?;
    let menu_text = render_menu(&manifest);
    generated_files.push(GeneratedFile {
        path: paths.manifest.clone(),
        contents: manifest_text,
        marker: MANIFEST_MARKER,
    });
    generated_files.push(GeneratedFile {
        path: paths.menu.clone(),
        contents: menu_text,
        marker: GENERATED_MARKER,
    });

    let stale_launchers = stale_launcher_paths(paths, &key, &expected_files).await?;
    write_generated_batch(generated_files, &stale_launchers).await?;
    for path in stale_launchers {
        remove_generated_file(&path, GENERATED_MARKER).await?;
    }
    Ok(())
}

async fn read_manifest(path: &Path) -> Result<SyncManifest> {
    match fs::read(path).await {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| PhoneError::Config(format!("invalid app-sync manifest: {error}"))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(SyncManifest {
            generated_by: MANIFEST_OWNER.to_owned(),
            version: MANIFEST_VERSION,
            devices: Vec::new(),
        }),
        Err(error) => Err(error.into()),
    }
}

fn validate_manifest(manifest: &SyncManifest) -> Result<()> {
    if manifest.generated_by != MANIFEST_OWNER || manifest.version != MANIFEST_VERSION {
        return Err(PhoneError::Config(
            "app-sync manifest is not owned by this version of Riley's Phone Manager".to_owned(),
        ));
    }
    for device in &manifest.devices {
        if device.key != device_key(&device.serial)
            || device
                .packages
                .iter()
                .any(|package| !is_safe_package_id(package))
        {
            return Err(PhoneError::Config(
                "app-sync manifest contains an invalid device or package ID".to_owned(),
            ));
        }
    }
    Ok(())
}

fn render_manifest(manifest: &SyncManifest) -> Result<String> {
    let mut text = serde_json::to_string_pretty(manifest)
        .map_err(|error| PhoneError::Config(format!("serialize app-sync manifest: {error}")))?;
    text.push('\n');
    Ok(text)
}

fn render_app_launcher(
    paths: &DesktopSyncPaths,
    device: &Device,
    app: &AndroidApp,
    icon: &Path,
) -> Result<String> {
    let executable = quote_exec_argument(&paths.phone_executable.to_string_lossy())?;
    let serial = quote_exec_argument(&device.serial)?;
    let package = quote_exec_argument(&app.package)?;
    let icon = escape_desktop_value(&icon.to_string_lossy());
    Ok(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={}\n\
         Comment={}\n\
         Exec={executable} --serial {serial} {package}\n\
         Terminal=false\n\
         Icon={icon}\n\
         {GENERATED_MARKER}\n",
        escape_desktop_value(&app.label),
        escape_desktop_value(&format!(
            "Launch {} on {}",
            app.label,
            device.display_name()
        )),
    ))
}

fn render_phone_directory(label: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Directory\n\
         Name={}\n\
         Icon=phone-management\n\
         {GENERATED_MARKER}\n",
        escape_desktop_value(label)
    )
}

fn render_menu(manifest: &SyncManifest) -> String {
    let mut menu = format!(
        "<!-- {GENERATED_MARKER} -->\n\
         <!DOCTYPE Menu PUBLIC \"-//freedesktop//DTD Menu 1.0//EN\"\n\
         \"http://www.freedesktop.org/standards/menu-spec/1.0/menu.dtd\">\n\
         <Menu>\n  <Name>Applications</Name>\n"
    );
    for device in &manifest.devices {
        menu.push_str(&format!(
            concat!(
                "  <Menu>\n",
                "    <Name>{}{}</Name>\n",
                "    <Directory>{}</Directory>\n",
                "    <Include>\n",
            ),
            APP_PREFIX,
            device.key,
            phone_directory_filename(&device.key)
        ));
        for package in &device.packages {
            menu.push_str(&format!(
                "      <Filename>{}</Filename>\n",
                app_launcher_filename_from_key(&device.key, package)
            ));
        }
        menu.push_str("    </Include>\n  </Menu>\n");
    }
    menu.push_str("</Menu>\n");
    menu
}

fn escape_desktop_value(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\t' => escaped.push_str("\\t"),
            '\r' => escaped.push_str("\\r"),
            character => escaped.push(character),
        }
    }
    escaped
}

fn quote_exec_argument(value: &str) -> Result<String> {
    if value.chars().any(char::is_control) {
        return Err(PhoneError::Config(
            "desktop shortcut argument contains a control character".to_owned(),
        ));
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        match character {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '`' => quoted.push_str("\\`"),
            '$' => quoted.push_str("\\$"),
            '%' => quoted.push_str("%%"),
            character => quoted.push(character),
        }
    }
    quoted.push('"');
    Ok(quoted)
}

fn app_launcher_filename(device: &Device, package: &str) -> String {
    app_launcher_filename_from_key(&device_key(&device.serial), package)
}

fn app_launcher_filename_from_key(key: &str, package: &str) -> String {
    format!("{APP_PREFIX}{key}-{package}.desktop")
}

fn phone_directory_filename(key: &str) -> String {
    format!("{APP_PREFIX}{key}.directory")
}

fn device_key(serial: &str) -> String {
    let digest = Sha256::digest(serial.as_bytes());
    let mut key = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = write!(key, "{byte:02x}");
    }
    key
}

async fn write_generated_batch(files: Vec<GeneratedFile>, stale: &[PathBuf]) -> Result<()> {
    for file in &files {
        ensure_generated_or_absent(&file.path, file.marker).await?;
    }
    for path in stale {
        ensure_generated_or_absent(path, GENERATED_MARKER).await?;
    }

    let mut staged = Vec::with_capacity(files.len());
    for file in &files {
        match stage_generated_file(file).await {
            Ok(staged_file) => staged.push(staged_file),
            Err(error) => {
                cleanup_staged_files(&staged).await;
                return Err(error);
            }
        }
    }

    for (index, file) in staged.iter().enumerate() {
        if let Err(error) = fs::rename(&file.temporary_path, &file.path).await {
            cleanup_staged_files(&staged[index..]).await;
            return Err(error.into());
        }
    }
    Ok(())
}

async fn stage_generated_file(file: &GeneratedFile) -> Result<StagedFile> {
    let parent = file
        .path
        .parent()
        .ok_or_else(|| PhoneError::Config(format!("no parent for {}", file.path.display())))?;
    fs::create_dir_all(parent).await?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let temporary_path = parent.join(format!(
        ".{}.tmp-{}-{stamp}",
        file.path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    let mut temporary_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary_path)
        .await?;
    let write_result = async {
        temporary_file.write_all(file.contents.as_bytes()).await?;
        temporary_file.flush().await?;
        fs::set_permissions(&temporary_path, std::fs::Permissions::from_mode(0o644)).await?;
        Ok::<(), std::io::Error>(())
    }
    .await;
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary_path).await;
        return Err(error.into());
    }
    Ok(StagedFile {
        path: file.path.clone(),
        temporary_path,
    })
}

async fn cleanup_staged_files(files: &[StagedFile]) {
    for file in files {
        let _ = fs::remove_file(&file.temporary_path).await;
    }
}

async fn ensure_generated_or_absent(path: &Path, marker: &str) -> Result<()> {
    let metadata = match fs::symlink_metadata(path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(PhoneError::Config(format!(
            "refusing to replace non-regular generated path {}",
            path.display()
        )));
    }
    let contents = fs::read_to_string(path).await?;
    if !contents.contains(marker) {
        return Err(PhoneError::Config(format!(
            "refusing to replace unowned file {}",
            path.display()
        )));
    }
    Ok(())
}

async fn remove_generated_file(path: &Path, marker: &str) -> Result<()> {
    match fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(PhoneError::Config(format!(
                "refusing to remove non-regular generated path {}",
                path.display()
            )))
        }
        Ok(_) => {
            let contents = fs::read_to_string(path).await?;
            if !contents.contains(marker) {
                return Err(PhoneError::Config(format!(
                    "refusing to remove unowned file {}",
                    path.display()
                )));
            }
            fs::remove_file(path).await?;
            Ok(())
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

async fn stale_launcher_paths(
    paths: &DesktopSyncPaths,
    device_key: &str,
    expected_files: &BTreeSet<String>,
) -> Result<Vec<PathBuf>> {
    let mut entries = match fs::read_dir(&paths.applications).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let prefix = format!("{APP_PREFIX}{device_key}-");
    let mut stale = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let filename = entry.file_name().to_string_lossy().into_owned();
        if filename.starts_with(&prefix)
            && filename.ends_with(".desktop")
            && !expected_files.contains(&filename)
        {
            stale.push(entry.path());
        }
    }
    Ok(stale)
}

async fn refresh_desktop_caches(paths: &DesktopSyncPaths) {
    let _ = Command::new("update-desktop-database")
        .arg(&paths.applications)
        .status()
        .await;
    let _ = Command::new("kbuildsycoca6").status().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{AndroidApp, Device};

    fn device(serial: &str, model: &str) -> Device {
        Device {
            serial: serial.to_owned(),
            state: "device".to_owned(),
            transport: None,
            product: None,
            model: Some(model.to_owned()),
            device: None,
        }
    }

    fn app(label: &str, package: &str, system: bool) -> AndroidApp {
        AndroidApp {
            label: label.to_owned(),
            package: package.to_owned(),
            system,
        }
    }

    #[tokio::test]
    async fn batch_sync_keeps_attempting_phones_after_a_failure() {
        let phones = vec![
            device("failed-1234", "First phone"),
            device("ready-5678", "Second phone"),
        ];
        let mut attempted = Vec::new();

        let result = sync_device_batch(phones, |phone| {
            attempted.push(phone.serial.clone());
            async move {
                if phone.serial.starts_with("failed-") {
                    Err(PhoneError::Device("offline".to_owned()))
                } else {
                    Ok(())
                }
            }
        })
        .await;

        assert_eq!(attempted, ["failed-1234", "ready-5678"]);
        assert!(result.unwrap_err().to_string().contains("synced 1 of 2"));
    }

    #[tokio::test]
    async fn sync_writes_serial_pinned_launchers_and_a_top_level_phone_folder() {
        let home = tempfile::tempdir().expect("temporary home");
        let paths = DesktopSyncPaths::under(home.path());
        let phone = device("usb:1234", "Pixel 9 & Fold");

        sync_inventory(
            &paths,
            &phone,
            &[
                app("Messages & Chat", "org.example.chat", false),
                app("Android Settings", "com.android.settings", true),
            ],
        )
        .await
        .expect("sync inventory");

        let launcher = paths
            .applications
            .join(app_launcher_filename(&phone, "org.example.chat"));
        let entry = tokio::fs::read_to_string(launcher)
            .await
            .expect("generated launcher");
        let menu = tokio::fs::read_to_string(&paths.menu)
            .await
            .expect("generated merged menu");
        let directory = tokio::fs::read_to_string(
            paths
                .directories
                .join(phone_directory_filename(&device_key(&phone.serial))),
        )
        .await
        .expect("generated phone folder");

        assert!(entry.contains("Name=Messages & Chat"));
        assert!(entry.contains("--serial \"usb:1234\" \"org.example.chat\""));
        assert!(entry.contains(&format!("Icon={}", paths.general_icon.display())));
        assert!(!entry.contains("com.android.settings"));
        assert!(!entry.contains("Categories=Utility;"));
        let key = device_key(&phone.serial);
        assert!(menu.contains(&format!(
            "  <Menu>\n    <Name>{APP_PREFIX}{key}</Name>\n    <Directory>{}</Directory>\n    <Include>\n      <Filename>{}</Filename>\n",
            phone_directory_filename(&key),
            app_launcher_filename(&phone, "org.example.chat")
        )));
        assert!(!menu.contains("<Name>rileys-laptop</Name>"));
        assert!(directory.contains(&format!("Name=Riley's phone - {}", phone.display_name())));
    }

    #[tokio::test]
    async fn launcher_uses_the_resolved_package_icon_path() {
        let home = tempfile::tempdir().expect("temporary home");
        let paths = DesktopSyncPaths::under(home.path());
        let phone = device("usb:1234", "Pixel 9");
        let app = app("Muse", "com.facebook.aura", false);
        let icon = home
            .path()
            .join(".config/phone/icons/ripped/com.facebook.aura.png");
        let icons = BTreeMap::from([(app.package.clone(), icon.clone())]);

        sync_inventory_with_icons(&paths, &phone, &[app], &icons)
            .await
            .expect("sync inventory with app icon");

        let entry = tokio::fs::read_to_string(
            paths
                .applications
                .join(app_launcher_filename(&phone, "com.facebook.aura")),
        )
        .await
        .expect("generated launcher");
        assert!(entry.contains(&format!("Icon={}", icon.display())));
    }

    #[tokio::test]
    async fn sync_prunes_missing_apps_only_for_the_target_phone() {
        let home = tempfile::tempdir().expect("temporary home");
        let paths = DesktopSyncPaths::under(home.path());
        let first_phone = device("serial-first-1234", "Pixel 9");
        let second_phone = device("serial-second-5678", "Galaxy S26");
        let first_present = app("Chat", "org.example.chat", false);
        let first_removed = app("Maps", "org.example.maps", false);
        let second_app = app("Music", "org.example.music", false);

        sync_inventory(
            &paths,
            &first_phone,
            &[first_present.clone(), first_removed.clone()],
        )
        .await
        .expect("initial first-phone sync");
        sync_inventory(&paths, &second_phone, std::slice::from_ref(&second_app))
            .await
            .expect("second-phone sync");

        let removed_path = paths
            .applications
            .join(app_launcher_filename(&first_phone, &first_removed.package));
        let second_path = paths
            .applications
            .join(app_launcher_filename(&second_phone, &second_app.package));
        let unrelated = paths.applications.join("user-created.desktop");
        tokio::fs::write(&unrelated, "user content")
            .await
            .expect("write unrelated launcher");

        sync_inventory(&paths, &first_phone, std::slice::from_ref(&first_present))
            .await
            .expect("updated first-phone sync");

        assert!(
            !tokio::fs::try_exists(removed_path)
                .await
                .expect("check removed app launcher")
        );
        assert!(
            tokio::fs::try_exists(second_path)
                .await
                .expect("check second phone launcher")
        );
        assert_eq!(
            tokio::fs::read_to_string(unrelated)
                .await
                .expect("read unrelated launcher"),
            "user content"
        );
        let menu = tokio::fs::read_to_string(&paths.menu)
            .await
            .expect("read generated menu");
        let first_key = device_key(&first_phone.serial);
        let second_key = device_key(&second_phone.serial);
        assert!(menu.contains(&format!(
            "  <Menu>\n    <Name>{APP_PREFIX}{first_key}</Name>\n    <Directory>{}</Directory>\n    <Include>\n      <Filename>{}</Filename>\n",
            phone_directory_filename(&first_key),
            app_launcher_filename(&first_phone, &first_present.package)
        )));
        assert!(menu.contains(&format!(
            "  <Menu>\n    <Name>{APP_PREFIX}{second_key}</Name>\n    <Directory>{}</Directory>\n    <Include>\n      <Filename>{}</Filename>\n",
            phone_directory_filename(&second_key),
            app_launcher_filename(&second_phone, &second_app.package)
        )));
        assert!(!menu.contains("<Name>rileys-laptop</Name>"));
        assert!(!menu.contains("org.example.maps"));
    }

    #[tokio::test]
    async fn invalid_sync_state_leaves_existing_launchers_untouched() {
        let home = tempfile::tempdir().expect("temporary home");
        let paths = DesktopSyncPaths::under(home.path());
        let phone = device("usb:1234", "Pixel 9");
        let old_app = app("Old", "org.example.old", false);
        let new_app = app("New", "org.example.new", false);

        sync_inventory(&paths, &phone, std::slice::from_ref(&old_app))
            .await
            .expect("initial sync");
        tokio::fs::write(&paths.manifest, "not valid sync state")
            .await
            .expect("corrupt sync state");

        assert!(
            sync_inventory(&paths, &phone, std::slice::from_ref(&new_app))
                .await
                .is_err()
        );

        assert!(
            tokio::fs::try_exists(
                paths
                    .applications
                    .join(app_launcher_filename(&phone, &old_app.package))
            )
            .await
            .expect("check old launcher")
        );
        assert!(
            !tokio::fs::try_exists(
                paths
                    .applications
                    .join(app_launcher_filename(&phone, &new_app.package))
            )
            .await
            .expect("check new launcher")
        );
    }

    #[tokio::test]
    async fn unowned_output_conflict_leaves_all_existing_shortcuts_untouched() {
        let home = tempfile::tempdir().expect("temporary home");
        let paths = DesktopSyncPaths::under(home.path());
        let phone = device("usb:1234", "Pixel 9");
        let old_app = app("Old", "org.example.old", false);
        let removed_app = app("Removed", "org.example.removed", false);

        sync_inventory(&paths, &phone, &[old_app.clone(), removed_app.clone()])
            .await
            .expect("initial sync");
        let old_launcher = paths
            .applications
            .join(app_launcher_filename(&phone, &old_app.package));
        let original_contents = tokio::fs::read_to_string(&old_launcher)
            .await
            .expect("read old launcher");
        tokio::fs::write(&paths.menu, "user-owned menu")
            .await
            .expect("replace generated menu with a user file");

        assert!(
            sync_inventory(
                &paths,
                &phone,
                &[
                    app("Renamed", "org.example.old", false),
                    app("New", "org.example.new", false),
                ],
            )
            .await
            .is_err()
        );

        assert_eq!(
            tokio::fs::read_to_string(old_launcher)
                .await
                .expect("read preserved launcher"),
            original_contents
        );
        assert!(
            tokio::fs::try_exists(
                paths
                    .applications
                    .join(app_launcher_filename(&phone, "org.example.removed"))
            )
            .await
            .expect("check preserved stale launcher")
        );
        assert!(
            !tokio::fs::try_exists(
                paths
                    .applications
                    .join(app_launcher_filename(&phone, "org.example.new"))
            )
            .await
            .expect("check absent new launcher")
        );
        assert_eq!(
            tokio::fs::read_to_string(paths.menu)
                .await
                .expect("read user-owned menu"),
            "user-owned menu"
        );
    }
}
