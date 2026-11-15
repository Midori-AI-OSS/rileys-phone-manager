use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::process::Output;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::sleep;

use crate::error::{PhoneError, Result, command_error};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub serial: String,
    pub state: String,
    pub transport: Option<String>,
    pub product: Option<String>,
    pub model: Option<String>,
    pub device: Option<String>,
}

impl Device {
    pub fn is_ready(&self) -> bool {
        self.state == "device"
    }

    pub fn display_name(&self) -> String {
        let friendly = self
            .model
            .clone()
            .or_else(|| self.product.clone())
            .unwrap_or_else(|| "Android phone".to_owned());
        format!("{friendly} ({})", serial_suffix(&self.serial))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AndroidApp {
    pub label: String,
    pub package: String,
    pub system: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DeviceCapabilities {
    pub virtual_display: bool,
    pub home_activity: bool,
    pub package_manager: bool,
    pub display_inventory: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RebootMode {
    Normal,
    Recovery,
    Bootloader,
}

pub async fn list_devices() -> Result<Vec<Device>> {
    let output = run_adb_raw(None, &["devices".to_owned(), "-l".to_owned()]).await?;
    Ok(parse_devices(&String::from_utf8_lossy(&output.stdout)))
}

pub fn parse_devices(text: &str) -> Vec<Device> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let serial = fields.next()?;
            if serial == "List" || serial == "*" || serial.is_empty() {
                return None;
            }
            let state = fields.next().unwrap_or("unknown").to_owned();
            let mut attributes = BTreeMap::new();
            for field in fields {
                if let Some((key, value)) = field.split_once(':') {
                    attributes.insert(key.to_owned(), value.to_owned());
                }
            }
            Some(Device {
                serial: serial.to_owned(),
                state,
                transport: attributes
                    .get("usb")
                    .cloned()
                    .or_else(|| attributes.get("transport_id").cloned()),
                product: attributes.get("product").cloned(),
                model: attributes.get("model").cloned(),
                device: attributes.get("device").cloned(),
            })
        })
        .collect()
}

pub async fn ready_devices() -> Result<Vec<Device>> {
    Ok(list_devices()
        .await?
        .into_iter()
        .filter(Device::is_ready)
        .collect())
}

pub async fn select_device(devices: &[Device], requested_serial: Option<&str>) -> Result<Device> {
    let ready: Vec<&Device> = devices.iter().filter(|device| device.is_ready()).collect();
    if let Some(serial) = requested_serial {
        return ready
            .into_iter()
            .find(|device| device.serial == serial)
            .cloned()
            .ok_or_else(|| PhoneError::Device(format!("ADB device `{serial}` is not ready")));
    }
    match ready.as_slice() {
        [] => Err(PhoneError::Device("no ready ADB devices found".to_owned())),
        [device] => Ok((*device).clone()),
        devices => {
            if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
                return Err(PhoneError::Device(
                    "multiple ready devices found; use --serial SERIAL".to_owned(),
                ));
            }
            let mut stdout = tokio::io::stdout();
            stdout
                .write_all(b"Multiple Android phones are ready:\n")
                .await?;
            for (index, device) in devices.iter().enumerate() {
                stdout
                    .write_all(
                        format!(
                            "  {}. {} [{}]\n",
                            index + 1,
                            device.display_name(),
                            device.serial
                        )
                        .as_bytes(),
                    )
                    .await?;
            }
            stdout.write_all(b"Choose a device: ").await?;
            stdout.flush().await?;
            let mut input = String::new();
            BufReader::new(tokio::io::stdin())
                .read_line(&mut input)
                .await?;
            let index: usize = input
                .trim()
                .parse()
                .map_err(|_| PhoneError::Device("device selection must be a number".to_owned()))?;
            devices
                .get(index.saturating_sub(1))
                .cloned()
                .cloned()
                .ok_or_else(|| PhoneError::Device("device selection was out of range".to_owned()))
        }
    }
}

pub async fn wait_for_ready_device(timeout: Duration) -> Result<Device> {
    let deadline = Instant::now() + timeout;
    loop {
        let devices = ready_devices().await?;
        if let Some(device) = devices.into_iter().next() {
            return Ok(device);
        }
        if Instant::now() >= deadline {
            return Err(PhoneError::Device(
                "no ready ADB device appeared before the timeout".to_owned(),
            ));
        }
        sleep(Duration::from_secs(2)).await;
    }
}

pub async fn run_adb_raw(serial: Option<&str>, args: &[String]) -> Result<Output> {
    let program = env::var_os("ADB").unwrap_or_else(|| OsString::from("adb"));
    let mut command = Command::new(&program);
    if let Some(serial) = serial {
        command.args(["-s", serial]);
    }
    let output = command.args(args).output().await?;
    if !output.status.success() {
        return Err(command_error(
            &program.to_string_lossy(),
            output.status,
            &output.stderr,
        ));
    }
    Ok(output)
}

pub async fn adb_text(serial: Option<&str>, args: &[String]) -> Result<String> {
    let output = run_adb_raw(serial, args).await?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub async fn reboot(device: &Device, mode: RebootMode) -> Result<()> {
    let command = match mode {
        RebootMode::Normal => "reboot",
        RebootMode::Recovery => "reboot recovery",
        RebootMode::Bootloader => "reboot bootloader",
    };
    let args = vec![
        "shell".to_owned(),
        "reboot".to_owned(),
        command
            .strip_prefix("reboot ")
            .unwrap_or_default()
            .to_owned(),
    ];
    let args = if mode == RebootMode::Normal {
        vec!["reboot".to_owned()]
    } else {
        args
    };
    run_adb_raw(Some(&device.serial), &args).await.map(|_| ())
}

pub async fn shutdown(device: &Device) -> Result<()> {
    run_adb_raw(
        Some(&device.serial),
        &["shell".to_owned(), "reboot".to_owned(), "-p".to_owned()],
    )
    .await
    .map(|_| ())
}

pub async fn restart_adb_server() -> Result<()> {
    run_adb_raw(None, &["kill-server".to_owned()]).await?;
    run_adb_raw(None, &["start-server".to_owned()])
        .await
        .map(|_| ())
}

pub async fn run_scrcpy_raw(args: &[String]) -> Result<Output> {
    let program = env::var_os("SCRCPY").unwrap_or_else(|| OsString::from("scrcpy"));
    let output = Command::new(&program).args(args).output().await?;
    if !output.status.success() {
        return Err(command_error(
            &program.to_string_lossy(),
            output.status,
            &output.stderr,
        ));
    }
    Ok(output)
}

pub async fn scrcpy_help() -> Result<String> {
    let output = run_scrcpy_raw(&["--help".to_owned()]).await?;
    Ok(format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

pub async fn capabilities(device: &Device) -> DeviceCapabilities {
    let scrcpy_virtual_display = scrcpy_help()
        .await
        .map(|help| help.contains("--new-display"))
        .unwrap_or(false);
    let android_sdk = adb_text(
        Some(&device.serial),
        &[
            "shell".to_owned(),
            "getprop".to_owned(),
            "ro.build.version.sdk".to_owned(),
        ],
    )
    .await
    .ok()
    .and_then(|sdk| sdk.trim().parse::<u32>().ok());
    let display_help_mentions_virtual = adb_text(
        Some(&device.serial),
        &[
            "shell".to_owned(),
            "cmd".to_owned(),
            "display".to_owned(),
            "help".to_owned(),
        ],
    )
    .await
    .map(|help| help.to_ascii_lowercase().contains("virtual"))
    .unwrap_or(false);
    let virtual_display = scrcpy_virtual_display
        && (android_sdk.is_some_and(|sdk| sdk >= 29) || display_help_mentions_virtual);
    let home_activity = resolve_home(device).await.is_some();
    let display_inventory = adb_text(
        Some(&device.serial),
        &[
            "shell".to_owned(),
            "dumpsys".to_owned(),
            "display".to_owned(),
        ],
    )
    .await
    .is_ok();
    DeviceCapabilities {
        virtual_display,
        home_activity,
        package_manager: adb_text(
            Some(&device.serial),
            &[
                "shell".to_owned(),
                "pm".to_owned(),
                "path".to_owned(),
                "android".to_owned(),
            ],
        )
        .await
        .is_ok(),
        display_inventory,
    }
}

pub async fn resolve_home(device: &Device) -> Option<String> {
    let args = vec![
        "shell".to_owned(),
        "cmd".to_owned(),
        "package".to_owned(),
        "resolve-activity".to_owned(),
        "--brief".to_owned(),
        "-a".to_owned(),
        "android.intent.action.MAIN".to_owned(),
        "-c".to_owned(),
        "android.intent.category.HOME".to_owned(),
    ];
    let output = adb_text(Some(&device.serial), &args).await.ok()?;
    output
        .lines()
        .map(str::trim)
        .rev()
        .find(|line| line.contains('/') && !line.contains(' '))
        .and_then(|component| component.split('/').next())
        .map(str::to_owned)
}

pub async fn display_dump(device: &Device) -> Result<String> {
    adb_text(
        Some(&device.serial),
        &[
            "shell".to_owned(),
            "dumpsys".to_owned(),
            "display".to_owned(),
        ],
    )
    .await
}

pub async fn virtual_display_count(device: &Device) -> Result<usize> {
    Ok(parse_virtual_display_count(&display_dump(device).await?))
}

pub fn parse_virtual_display_count(text: &str) -> usize {
    let mut count = 0;
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        let type_marker = lower.contains("mtype=virtual")
            || lower.contains("type=virtual")
            || lower.contains("type: virtual");
        if type_marker {
            count += 1;
        }
    }
    count
}

pub async fn list_apps(device: &Device) -> Result<Vec<AndroidApp>> {
    let args = vec![
        "--list-apps".to_owned(),
        "-s".to_owned(),
        device.serial.clone(),
    ];
    let output = run_scrcpy_raw(&args).await?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(parse_scrcpy_apps(&combined))
}

pub fn parse_scrcpy_apps(text: &str) -> Vec<AndroidApp> {
    let mut apps = Vec::new();
    let mut pending: Option<(bool, String)> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('*') {
            pending = Some((true, rest.trim().to_owned()));
        } else if let Some(rest) = trimmed.strip_prefix('-') {
            pending = Some((false, rest.trim().to_owned()));
        } else if let Some((system, label)) = pending.take() {
            if is_package_name(trimmed) {
                apps.push(AndroidApp {
                    label: if label.is_empty() {
                        trimmed.to_owned()
                    } else {
                        label
                    },
                    package: trimmed.to_owned(),
                    system,
                });
                continue;
            }
            pending = Some((system, format!("{label} {trimmed}")));
        }

        if let Some((system, label)) = pending.take() {
            let mut words = label.split_whitespace().collect::<Vec<_>>();
            if let Some(package) = words.pop().filter(|word| is_package_name(word)) {
                apps.push(AndroidApp {
                    label: words.join(" "),
                    package: package.to_owned(),
                    system,
                });
            } else {
                pending = Some((system, label));
            }
        }
    }
    apps.sort_by_key(|app| app.label.to_lowercase());
    apps.dedup_by(|left, right| left.package == right.package);
    apps
}

fn is_package_name(value: &str) -> bool {
    value.contains('.')
        && !value.contains('/')
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
}

pub fn serial_suffix(serial: &str) -> String {
    let mut characters = serial.chars().rev().take(6).collect::<Vec<_>>();
    characters.reverse();
    characters.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ready_and_unavailable_devices() {
        let devices = parse_devices(
            "List of devices attached\nserial-a device usb:1-1 product:p model:Model device:d transport_id:1\nserial-b unauthorized usb:2-1\n",
        );
        assert_eq!(devices.len(), 2);
        assert!(devices[0].is_ready());
        assert_eq!(devices[0].model.as_deref(), Some("Model"));
        assert!(!devices[1].is_ready());
    }

    #[test]
    fn parses_wrapped_scrcpy_app_listing() {
        let apps = parse_scrcpy_apps(
            " * Live Transcribe & Sound Notifications\n                                  com.google.example\n - Honkai: Star Rail              com.HoYoverse.hkrpgoversea\n",
        );
        assert_eq!(apps.len(), 2);
        assert!(apps.iter().any(|app| app.package == "com.google.example"));
        assert!(
            apps.iter()
                .find(|app| app.package == "com.HoYoverse.hkrpgoversea")
                .is_some_and(|app| !app.system)
        );
    }

    #[test]
    fn counts_only_virtual_display_entries() {
        let dump = "DisplayDeviceInfo{built-in type=INTERNAL}\nDisplayDeviceInfo{scrcpy type=VIRTUAL}\nDisplayDeviceInfo{external type=EXTERNAL}\nmType=VIRTUAL\n";
        assert_eq!(parse_virtual_display_count(dump), 2);
    }

    #[test]
    fn resolves_component_package() {
        let package = "priority=0\ncom.example.launcher/.HomeActivity\n"
            .lines()
            .rev()
            .find(|line| line.contains('/') && !line.contains(' '))
            .and_then(|line| line.split('/').next());
        assert_eq!(package, Some("com.example.launcher"));
    }
}
