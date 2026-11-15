use std::env;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::fs;
use tokio::process::Command;
use tokio::time::sleep;

use crate::cli::Cli;
use crate::config::{
    BuiltinCatalog, Config, ConfigStore, DEFAULT_DISPLAY_HEIGHT, DEFAULT_DISPLAY_WIDTH, LaunchMode,
    Settings,
};
use crate::device::{self, Device};
use crate::error::{PhoneError, Result};
use crate::process::process_alive;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchDisplay {
    Virtual,
    Physical,
}

impl LaunchDisplay {
    fn is_virtual(self) -> bool {
        matches!(self, Self::Virtual)
    }
}

#[derive(Clone, Debug, Default)]
pub struct LaunchOverrides {
    pub overres: bool,
    pub oversize: bool,
    pub max_fps: Option<u16>,
    pub video_bitrate: Option<String>,
    pub max_size: Option<u32>,
    pub fullscreen: bool,
    pub always_on_top: bool,
}

impl From<&Cli> for LaunchOverrides {
    fn from(cli: &Cli) -> Self {
        Self {
            overres: cli.overres,
            oversize: cli.oversize,
            max_fps: cli.max_fps,
            video_bitrate: cli.video_bitrate.clone(),
            max_size: cli.max_size,
            fullscreen: cli.fullscreen,
            always_on_top: cli.always_on_top,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LaunchTarget {
    pub package: Option<String>,
    pub start_app: Option<String>,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct LaunchRequest {
    pub device: Device,
    pub display: LaunchDisplay,
    pub target: LaunchTarget,
    pub settings: Settings,
    pub record: bool,
}

pub struct AppLaunchOptions<'a> {
    pub config_store: &'a ConfigStore,
    pub config: &'a Config,
    pub catalog: &'a BuiltinCatalog,
    pub query: &'a str,
    pub physical: bool,
    pub launch_mode: Option<LaunchMode>,
    pub cli_overrides: &'a LaunchOverrides,
    pub record: bool,
}

pub async fn start_mirror(
    device: &Device,
    config: &Config,
    cli_overrides: &LaunchOverrides,
) -> Result<()> {
    run_attached(&mirror_request(device, config, cli_overrides)).await
}

pub async fn start_mirror_detached(
    device: &Device,
    config: &Config,
    cli_overrides: &LaunchOverrides,
) -> Result<String> {
    launch_detached(mirror_request(device, config, cli_overrides)).await
}

fn clear_virtual_display_settings(settings: &mut Settings) {
    settings.display.width = DEFAULT_DISPLAY_WIDTH;
    settings.display.height = DEFAULT_DISPLAY_HEIGHT;
    settings.display.overres = false;
    settings.display.oversize = false;
    settings.scrcpy.window_width = None;
    settings.scrcpy.window_height = None;
}

fn mirror_request(
    device: &Device,
    config: &Config,
    cli_overrides: &LaunchOverrides,
) -> LaunchRequest {
    let target = LaunchTarget {
        package: None,
        start_app: None,
        label: "Phone mirror".to_owned(),
    };
    let mut settings = config.settings.clone();
    clear_virtual_display_settings(&mut settings);
    LaunchRequest {
        device: device.clone(),
        display: LaunchDisplay::Physical,
        target,
        settings: apply_overrides(settings, cli_overrides),
        record: false,
    }
}

pub async fn launch_home(
    device: &Device,
    config: &Config,
    cli_overrides: &LaunchOverrides,
    record: bool,
) -> Result<String> {
    let home_package = device::resolve_home(device).await.ok_or_else(|| {
        PhoneError::Unsupported(format!(
            "{} has no resolvable Android HOME activity",
            device.display_name()
        ))
    })?;
    let mut settings = config.settings.clone();
    settings = apply_overrides(settings, cli_overrides);
    settings.launch_mode = LaunchMode::StartOnHome;
    let request = LaunchRequest {
        device: device.clone(),
        display: LaunchDisplay::Virtual,
        target: LaunchTarget {
            package: Some(home_package.clone()),
            start_app: Some(home_package),
            label: "Android HOME".to_owned(),
        },
        settings,
        record,
    };
    launch_detached(request).await
}

pub async fn launch_app(device: &Device, options: AppLaunchOptions<'_>) -> Result<String> {
    let target = resolve_target(device, options.config, options.catalog, options.query).await?;
    let package = target.package.clone();
    let app_overrides = match package.as_deref() {
        Some(package) => options.config_store.load_app(package).await?,
        None => Default::default(),
    };
    let app_defaults = package
        .as_deref()
        .and_then(|package| options.catalog.app_settings.get(package));
    let mut settings = options
        .config
        .settings
        .with_app_settings(app_defaults, &app_overrides);
    if options.physical {
        clear_virtual_display_settings(&mut settings);
    }
    settings = apply_overrides(settings, options.cli_overrides);
    if let Some(launch_mode) = options.launch_mode {
        settings.launch_mode = launch_mode;
    }
    if options.physical && (settings.display.overres || settings.display.oversize) {
        return Err(PhoneError::Invalid(
            "--overres and --oversize are virtual-display-only settings".to_owned(),
        ));
    }
    let request = LaunchRequest {
        device: device.clone(),
        display: if options.physical {
            LaunchDisplay::Physical
        } else {
            LaunchDisplay::Virtual
        },
        target,
        settings,
        record: options.record,
    };
    launch_detached(request).await
}

pub async fn resolve_target(
    device: &Device,
    config: &Config,
    catalog: &BuiltinCatalog,
    query: &str,
) -> Result<LaunchTarget> {
    if let Some(prefix) = query.strip_prefix('?') {
        if prefix.trim().is_empty() {
            return Err(PhoneError::Invalid("app prefix cannot be empty".to_owned()));
        }
        return Ok(LaunchTarget {
            package: None,
            start_app: Some(query.to_owned()),
            label: format!("App matching `{prefix}`"),
        });
    }
    if let Some(package) = config.aliases.get(query) {
        if !is_package_id(package) {
            return Err(PhoneError::Config(format!(
                "configured alias `{query}` does not contain a valid package ID"
            )));
        }
        return Ok(LaunchTarget {
            package: Some(package.clone()),
            start_app: Some(package.clone()),
            label: query.to_owned(),
        });
    }
    if let Some(builtin) = catalog.apps.iter().find(|app| app.alias == query) {
        let installed = device::list_apps(device).await?;
        let package = builtin
            .package_candidates
            .iter()
            .find(|candidate| installed.iter().any(|app| &app.package == *candidate))
            .cloned();
        if let Some(package) = package {
            return Ok(LaunchTarget {
                package: Some(package.clone()),
                start_app: Some(package),
                label: builtin.label.clone(),
            });
        }
        return Err(PhoneError::Device(format!(
            "{} is not installed on {}",
            builtin.label,
            device.display_name()
        )));
    }
    if is_package_id(query) {
        let label = device::list_apps(device)
            .await
            .ok()
            .and_then(|apps| {
                apps.into_iter()
                    .find(|app| app.package == query)
                    .map(|app| app.label)
            })
            .unwrap_or_else(|| query.to_owned());
        return Ok(LaunchTarget {
            package: Some(query.to_owned()),
            start_app: Some(query.to_owned()),
            label,
        });
    }
    Err(PhoneError::Device(format!(
        "unknown app alias or package `{query}`; use an alias, package ID, or ?prefix"
    )))
}

pub fn apply_overrides(mut settings: Settings, overrides: &LaunchOverrides) -> Settings {
    if overrides.overres {
        settings.display.overres = true;
    }
    if overrides.oversize {
        settings.display.oversize = true;
    }
    if let Some(value) = overrides.max_fps {
        settings.scrcpy.max_fps = Some(value);
    }
    if let Some(value) = &overrides.video_bitrate {
        settings.scrcpy.video_bitrate = Some(value.clone());
    }
    if let Some(value) = overrides.max_size {
        settings.scrcpy.max_size = Some(value);
    }
    if overrides.fullscreen {
        settings.scrcpy.fullscreen = true;
    }
    if overrides.always_on_top {
        settings.scrcpy.always_on_top = true;
    }
    settings
}

pub fn build_scrcpy_args(
    request: &LaunchRequest,
    record_path: Option<&str>,
) -> Result<Vec<String>> {
    if matches!(request.display, LaunchDisplay::Physical)
        && (request.settings.display.overres || request.settings.display.oversize)
    {
        return Err(PhoneError::Invalid(
            "virtual display switches cannot be used on the physical display".to_owned(),
        ));
    }
    let mut args = vec!["--serial".to_owned(), request.device.serial.clone()];
    if request.display.is_virtual() {
        let (width, height, dpi) = request.settings.display.dimensions()?;
        args.push(format!("--new-display={width}x{height}/{dpi}"));
        if request.settings.launch_mode == LaunchMode::StartAsProgram {
            args.push("--no-vd-system-decorations".to_owned());
        }
    }
    if let Some(start_app) = &request.target.start_app {
        args.push(format!("--start-app={start_app}"));
    }
    let scrcpy = &request.settings.scrcpy;
    if scrcpy.stay_awake {
        args.push("--stay-awake".to_owned());
    }
    if scrcpy.show_touches {
        args.push("--show-touches".to_owned());
    }
    if scrcpy.turn_screen_off {
        args.push("--turn-screen-off".to_owned());
    }
    if let Some(timeout) = scrcpy.screen_off_timeout {
        args.push(format!("--screen-off-timeout={timeout}"));
    }
    if let Some(max_fps) = scrcpy.max_fps {
        args.push(format!("--max-fps={max_fps}"));
    }
    if let Some(bitrate) = &scrcpy.video_bitrate {
        args.push(format!("--video-bit-rate={bitrate}"));
    }
    if let Some(max_size) = scrcpy.max_size {
        args.push(format!("--max-size={max_size}"));
    }
    if let Some(codec) = &scrcpy.video_codec {
        args.push(format!("--video-codec={codec}"));
    }
    if scrcpy.fullscreen {
        args.push("--fullscreen".to_owned());
    }
    if scrcpy.always_on_top {
        args.push("--always-on-top".to_owned());
    }
    if request.display.is_virtual() {
        if let Some(width) = scrcpy.window_width {
            args.push(format!("--window-width={width}"));
        }
        if let Some(height) = scrcpy.window_height {
            args.push(format!("--window-height={height}"));
        }
    }
    if !scrcpy.audio {
        args.push("--no-audio".to_owned());
    } else {
        if scrcpy.audio_source != "output" {
            args.push(format!("--audio-source={}", scrcpy.audio_source));
        }
        if scrcpy.require_audio {
            args.push("--require-audio".to_owned());
        }
    }
    args.push(format!("--keyboard={}", scrcpy.keyboard));
    args.push(format!("--mouse={}", scrcpy.mouse));
    args.push(format!("--gamepad={}", scrcpy.gamepad));
    if !scrcpy.clipboard_sync {
        args.push("--no-clipboard-autosync".to_owned());
    }
    if let Some(record_path) = record_path {
        args.push(format!("--record={record_path}"));
    }
    args.push(format!("--window-title=Phone - {}", request.target.label));
    Ok(args)
}

pub async fn launch_detached(request: LaunchRequest) -> Result<String> {
    let record_path = if request.record {
        Some(
            recording_path(
                &request.target.label,
                &request.settings.scrcpy.recording_format,
            )
            .await?,
        )
    } else {
        None
    };
    let args = build_scrcpy_args(&request, record_path.as_deref())?;
    let program = env::var_os("SCRCPY").unwrap_or_else(|| "scrcpy".into());
    let child =
        spawn_detached(&program, &args, request.settings.scrcpy.host_nice_increment).await?;
    let Some(pid) = child.id() else {
        return Err(PhoneError::Device(format!(
            "scrcpy did not expose a process ID for {}",
            request.target.label
        )));
    };
    sleep(Duration::from_millis(250)).await;
    if !process_alive(pid).await {
        return Err(PhoneError::Device(format!(
            "scrcpy exited before {} could be established",
            request.target.label
        )));
    }
    let _ = pid;
    Ok(request.target.label)
}

pub async fn run_attached(request: &LaunchRequest) -> Result<()> {
    let args = build_scrcpy_args(request, None)?;
    let program = env::var_os("SCRCPY").unwrap_or_else(|| "scrcpy".into());
    let (launch_program, launch_args) =
        nice_invocation(&program, &args, request.settings.scrcpy.host_nice_increment);
    let status = Command::new(launch_program)
        .args(launch_args)
        .status()
        .await?;
    if status.success() {
        Ok(())
    } else {
        Err(PhoneError::Device(format!("scrcpy exited with {status}")))
    }
}

async fn spawn_detached(
    program: &OsStr,
    args: &[String],
    nice_increment: u8,
) -> Result<tokio::process::Child> {
    let (launch_program, launch_args) = nice_invocation(program, args, nice_increment);
    Ok(Command::new("setsid")
        .arg(launch_program)
        .args(launch_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?)
}

fn nice_invocation(program: &OsStr, args: &[String], increment: u8) -> (OsString, Vec<OsString>) {
    if increment == 0 {
        return (
            program.to_owned(),
            args.iter()
                .map(|argument| OsString::from(argument.as_str()))
                .collect(),
        );
    }

    let mut launch_args = vec![
        OsString::from("-n"),
        OsString::from(increment.to_string()),
        OsString::from("--"),
        program.to_owned(),
    ];
    launch_args.extend(
        args.iter()
            .map(|argument| OsString::from(argument.as_str())),
    );
    (OsString::from("nice"), launch_args)
}

pub async fn recording_path(label: &str, format: &str) -> Result<String> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| PhoneError::Config("HOME is not set".to_owned()))?;
    let folder = home.join("Videos").join("phone").join(sanitize_name(label));
    fs::create_dir_all(&folder).await?;
    let extension = match format.to_ascii_lowercase().as_str() {
        "mkv" => "mkv",
        _ => "mp4",
    };
    Ok(folder
        .join(format!(
            "{}-{}.{}",
            sanitize_name(label),
            unix_now(),
            extension
        ))
        .to_string_lossy()
        .into_owned())
}

pub fn sanitize_name(value: &str) -> String {
    let mut result = String::new();
    for character in value.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
            result.push(character.to_ascii_lowercase());
        } else if character.is_whitespace() && !result.ends_with('-') {
            result.push('-');
        }
    }
    let result = result.trim_matches('-').to_owned();
    if result.is_empty() {
        "app".to_owned()
    } else {
        result
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

fn is_package_id(value: &str) -> bool {
    value.contains('.')
        && !value.contains(char::is_whitespace)
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;

    fn request(display: LaunchDisplay) -> LaunchRequest {
        LaunchRequest {
            device: Device {
                serial: "serial".to_owned(),
                state: "device".to_owned(),
                transport: None,
                product: None,
                model: Some("Phone".to_owned()),
                device: None,
            },
            display,
            target: LaunchTarget {
                package: Some("com.example.app".to_owned()),
                start_app: Some("com.example.app".to_owned()),
                label: "Example App".to_owned(),
            },
            settings: Settings::default(),
            record: false,
        }
    }

    #[test]
    fn builds_virtual_display_and_app_arguments() {
        let args = build_scrcpy_args(&request(LaunchDisplay::Virtual), None).unwrap();
        assert!(args.iter().any(|arg| arg == "--new-display=1920x1080/160"));
        assert!(args.iter().any(|arg| arg == "--no-vd-system-decorations"));
        assert!(args.iter().any(|arg| arg == "--start-app=com.example.app"));
        assert!(args.iter().any(|arg| arg == "--max-fps=60"));
    }

    #[test]
    fn walmart_builtin_profile_produces_tuned_portrait_arguments() {
        let catalog = crate::config::builtins().expect("embedded app defaults");
        let mut request = request(LaunchDisplay::Virtual);
        request.target.package = Some("com.walmart.android".to_owned());
        request.target.start_app = Some("com.walmart.android".to_owned());
        request.target.label = "Walmart".to_owned();
        request.settings = Settings::default().with_app_settings(
            catalog.app_settings.get("com.walmart.android"),
            &crate::config::AppOverrides::default(),
        );

        let args = build_scrcpy_args(&request, None).expect("Walmart arguments");

        assert!(args.iter().any(|arg| arg == "--new-display=900x1600/380"));
        assert!(args.iter().any(|arg| arg == "--no-vd-system-decorations"));
        assert!(
            args.iter()
                .any(|arg| arg == "--start-app=com.walmart.android")
        );
        assert!(args.iter().any(|arg| arg == "--max-fps=60"));
    }

    #[test]
    fn portrait_preset_sets_virtual_display_and_window_dimensions() {
        let mut request = request(LaunchDisplay::Virtual);
        request.settings.display.width = 1080;
        request.settings.display.height = 1920;
        request.settings.scrcpy.window_width = Some(1080);
        request.settings.scrcpy.window_height = Some(1920);

        let args = build_scrcpy_args(&request, None).expect("portrait preset arguments");

        assert!(args.iter().any(|arg| arg == "--new-display=1080x1920/160"));
        assert!(args.iter().any(|arg| arg == "--window-width=1080"));
        assert!(args.iter().any(|arg| arg == "--window-height=1920"));
    }

    #[test]
    fn over_resolution_scales_virtual_display_but_keeps_preset_window_size() {
        let mut request = request(LaunchDisplay::Virtual);
        request.settings.display.width = 1080;
        request.settings.display.height = 1920;
        request.settings.display.overres = true;
        request.settings.scrcpy.window_width = Some(1080);
        request.settings.scrcpy.window_height = Some(1920);

        let args = build_scrcpy_args(&request, None).expect("over-resolution arguments");

        assert!(args.iter().any(|arg| arg == "--new-display=2160x3840/160"));
        assert!(args.iter().any(|arg| arg == "--window-width=1080"));
        assert!(args.iter().any(|arg| arg == "--window-height=1920"));
    }

    #[test]
    fn selected_dpi_applies_only_to_virtual_display_density() {
        let mut request = request(LaunchDisplay::Virtual);
        request.settings.display.width = 1080;
        request.settings.display.height = 1920;
        request.settings.display.oversize = true;
        request.settings.display.dpi = 480;
        request.settings.scrcpy.window_width = Some(1080);
        request.settings.scrcpy.window_height = Some(1920);

        let args = build_scrcpy_args(&request, None).expect("oversized DPI arguments");

        assert!(args.iter().any(|arg| arg == "--new-display=1080x1920/480"));
        assert!(args.iter().any(|arg| arg == "--window-width=1080"));
        assert!(args.iter().any(|arg| arg == "--window-height=1920"));
    }

    #[test]
    fn video_bitrate_flag_is_omitted_for_default_and_added_for_preset() {
        let mut request = request(LaunchDisplay::Virtual);
        let default_args = build_scrcpy_args(&request, None).unwrap();
        assert!(
            !default_args
                .iter()
                .any(|arg| arg.starts_with("--video-bit-rate="))
        );

        request.settings.scrcpy.video_bitrate = Some("8M".to_owned());
        let preset_args = build_scrcpy_args(&request, None).unwrap();
        assert!(preset_args.iter().any(|arg| arg == "--video-bit-rate=8M"));
    }

    #[test]
    fn decorated_virtual_launch_keeps_system_decorations() {
        let mut request = request(LaunchDisplay::Virtual);
        request.settings.launch_mode = LaunchMode::StartOnHome;
        let args = build_scrcpy_args(&request, None).unwrap();
        assert!(!args.iter().any(|arg| arg == "--no-vd-system-decorations"));
    }

    #[test]
    fn physical_launch_never_disables_system_decorations() {
        let args = build_scrcpy_args(&request(LaunchDisplay::Physical), None).unwrap();
        assert!(!args.iter().any(|arg| arg == "--no-vd-system-decorations"));
    }

    #[test]
    fn control_phone_mirror_targets_the_physical_phone_without_starting_an_app() {
        let device = Device {
            serial: "usb:1234".to_owned(),
            state: "device".to_owned(),
            transport: None,
            product: None,
            model: Some("Pixel 9".to_owned()),
            device: None,
        };
        let mut config = Config::default();
        config.settings.display.width = 1280;
        config.settings.display.height = 720;
        config.settings.display.overres = true;
        config.settings.display.oversize = true;
        config.settings.scrcpy.window_width = Some(1280);
        config.settings.scrcpy.window_height = Some(720);
        let request = mirror_request(&device, &config, &LaunchOverrides::default());

        let args = build_scrcpy_args(&request, None).expect("mirror arguments");

        assert!(args.iter().any(|arg| arg == "--serial"));
        assert!(args.iter().any(|arg| arg == "usb:1234"));
        assert!(!args.iter().any(|arg| arg.starts_with("--start-app=")));
        assert!(!args.iter().any(|arg| arg.starts_with("--new-display=")));
        assert!(!args.iter().any(|arg| arg.starts_with("--window-width=")));
        assert!(!args.iter().any(|arg| arg.starts_with("--window-height=")));
    }

    #[test]
    fn physical_launch_ignores_saved_virtual_size_and_scaling_settings() {
        let mut config = Config::default();
        config.settings.display.width = 1280;
        config.settings.display.height = 720;
        config.settings.display.overres = true;
        config.settings.display.oversize = true;
        config.settings.scrcpy.window_width = Some(1280);
        config.settings.scrcpy.window_height = Some(720);
        let app_overrides = crate::config::AppOverrides {
            display: crate::config::DisplayOverrides {
                overres: Some(true),
                oversize: Some(true),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut settings = config.settings.with_app_overrides(&app_overrides);
        clear_virtual_display_settings(&mut settings);
        assert_eq!(
            (settings.display.width, settings.display.height),
            (DEFAULT_DISPLAY_WIDTH, DEFAULT_DISPLAY_HEIGHT)
        );
        assert!(!settings.display.overres);
        assert!(!settings.display.oversize);
        assert_eq!(settings.scrcpy.window_width, None);
        assert_eq!(settings.scrcpy.window_height, None);
        let mut request = request(LaunchDisplay::Physical);
        request.settings = settings;

        let args = build_scrcpy_args(&request, None).expect("physical launch arguments");

        assert!(!args.iter().any(|arg| arg.starts_with("--new-display=")));
        assert!(!args.iter().any(|arg| arg.starts_with("--window-width=")));
        assert!(!args.iter().any(|arg| arg.starts_with("--window-height=")));
    }

    #[test]
    fn physical_launch_rejects_virtual_switches() {
        let mut request = request(LaunchDisplay::Physical);
        request.settings.display.overres = true;
        assert!(build_scrcpy_args(&request, None).is_err());
    }

    #[test]
    fn host_nice_increment_wraps_scrcpy_without_a_shell() {
        let (program, args) = nice_invocation(
            OsStr::new("/usr/bin/scrcpy"),
            &["--serial".to_owned(), "usb:1234".to_owned()],
            4,
        );

        assert_eq!(program, OsStr::new("nice"));
        assert_eq!(
            args,
            vec![
                OsString::from("-n"),
                OsString::from("4"),
                OsString::from("--"),
                OsString::from("/usr/bin/scrcpy"),
                OsString::from("--serial"),
                OsString::from("usb:1234"),
            ]
        );
    }

    #[test]
    fn zero_host_nice_increment_keeps_direct_scrcpy_invocation() {
        let (program, args) = nice_invocation(
            OsStr::new("scrcpy"),
            &["--serial".to_owned(), "serial".to_owned()],
            0,
        );

        assert_eq!(program, OsStr::new("scrcpy"));
        assert_eq!(
            args,
            vec![OsString::from("--serial"), OsString::from("serial")]
        );
    }

    #[test]
    fn sanitizes_recording_names() {
        assert_eq!(sanitize_name("Honkai: Star Rail"), "honkai-star-rail");
        assert_eq!(sanitize_name("!!!"), "app");
    }
}
