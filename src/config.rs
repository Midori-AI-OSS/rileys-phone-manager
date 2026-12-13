use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::fs;

use crate::error::{PhoneError, Result};

pub const CONFIG_VERSION: u32 = 4;
pub const APP_CONFIG_VERSION: u32 = 2;
pub const VIDEO_BITRATE_PRESETS: &[&str] = &["2M", "4M", "8M", "16M"];
pub const DEFAULT_DISPLAY_WIDTH: u32 = 1920;
pub const DEFAULT_DISPLAY_HEIGHT: u32 = 1080;
pub const DEFAULT_DISPLAY_DPI: u32 = 160;
pub const DEFAULT_DPI_OVERRIDE: u32 = 420;
pub const DPI_PRESETS: &[u32] = &[120, 160, 240, 320, 420, 480];
pub const DISPLAY_SIZE_PRESETS: &[(u32, u32)] = &[
    (1280, 720),
    (1600, 900),
    (1920, 1080),
    (720, 1280),
    (900, 1600),
    (1080, 1920),
];
pub const DEFAULT_APPS_TOML: &str = include_str!("../defaults/apps.toml");
include!(concat!(env!("OUT_DIR"), "/app_settings.rs"));

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct BuiltinCatalog {
    pub version: u32,
    #[serde(default)]
    pub apps: Vec<BuiltinApp>,
    #[serde(skip)]
    pub app_settings: BTreeMap<String, AppSettingsDefaults>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct BuiltinApp {
    pub alias: String,
    pub label: String,
    #[serde(default)]
    pub package_candidates: Vec<String>,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub system_ui_warning: bool,
}

pub fn builtins() -> Result<BuiltinCatalog> {
    let mut catalog: BuiltinCatalog = toml::from_str(DEFAULT_APPS_TOML)
        .map_err(|error| PhoneError::Config(format!("embedded app defaults: {error}")))?;
    for (package, contents) in EMBEDDED_APP_SETTINGS {
        validate_app_key(package)?;
        let settings = toml::from_str(contents).map_err(|error| {
            PhoneError::Config(format!("embedded app settings for `{package}`: {error}"))
        })?;
        catalog.app_settings.insert((*package).to_owned(), settings);
    }
    Ok(catalog)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    pub favorites: Vec<String>,
    pub aliases: BTreeMap<String, String>,
    pub show_system_apps: bool,
    pub settings: Settings,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            favorites: Vec::new(),
            aliases: BTreeMap::new(),
            show_system_apps: false,
            settings: Settings::default(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub launch_mode: LaunchMode,
    pub display: DisplaySettings,
    pub scrcpy: ScrcpySettings,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchMode {
    #[default]
    StartAsProgram,
    StartOnHome,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct DisplaySettings {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub overres: bool,
    pub oversize: bool,
}

impl Default for DisplaySettings {
    fn default() -> Self {
        Self {
            width: DEFAULT_DISPLAY_WIDTH,
            height: DEFAULT_DISPLAY_HEIGHT,
            dpi: DEFAULT_DPI_OVERRIDE,
            overres: false,
            oversize: false,
        }
    }
}

impl DisplaySettings {
    pub fn dimensions(&self) -> Result<(u32, u32, u32)> {
        let width = if self.overres {
            self.width
                .checked_mul(2)
                .ok_or_else(|| PhoneError::Config("virtual display width overflow".to_owned()))?
        } else {
            self.width
        };
        let height = if self.overres {
            self.height
                .checked_mul(2)
                .ok_or_else(|| PhoneError::Config("virtual display height overflow".to_owned()))?
        } else {
            self.height
        };
        let dpi = if self.oversize {
            self.dpi
        } else {
            DEFAULT_DISPLAY_DPI
        };
        Ok((width, height, dpi))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct ScrcpySettings {
    pub host_nice_increment: u8,
    pub max_fps: Option<u16>,
    pub video_bitrate: Option<String>,
    pub max_size: Option<u32>,
    pub video_codec: Option<String>,
    pub fullscreen: bool,
    pub always_on_top: bool,
    pub window_width: Option<u32>,
    pub window_height: Option<u32>,
    pub stay_awake: bool,
    pub show_touches: bool,
    pub turn_screen_off: bool,
    pub screen_off_timeout: Option<u64>,
    pub audio: bool,
    pub audio_source: String,
    pub require_audio: bool,
    pub keyboard: String,
    pub mouse: String,
    pub gamepad: String,
    pub clipboard_sync: bool,
    pub recording_format: String,
}

impl Default for ScrcpySettings {
    fn default() -> Self {
        Self {
            host_nice_increment: 4,
            max_fps: Some(60),
            video_bitrate: None,
            max_size: None,
            video_codec: None,
            fullscreen: false,
            always_on_top: false,
            window_width: None,
            window_height: None,
            stay_awake: true,
            show_touches: true,
            turn_screen_off: false,
            screen_off_timeout: None,
            audio: true,
            audio_source: "output".to_owned(),
            require_audio: false,
            keyboard: "sdk".to_owned(),
            mouse: "sdk".to_owned(),
            gamepad: "disabled".to_owned(),
            clipboard_sync: true,
            recording_format: "mp4".to_owned(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AppOverrides {
    pub version: u32,
    pub launch_mode: Option<LaunchMode>,
    pub display: DisplayOverrides,
    pub scrcpy: ScrcpyOverrides,
    pub use_global: BTreeSet<AppSettingKey>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppSettingKey {
    LaunchMode,
    OverResolution,
    OversizedDpi,
    Dpi,
    WindowSize,
    StayAwake,
    ShowTouches,
    Audio,
    Fullscreen,
    AlwaysOnTop,
    HostNice,
    KeyboardInput,
    MouseInput,
    GamepadInput,
    MaxFps,
    VideoBitrate,
    MaxCaptureSize,
    VideoCodec,
    ScreenOff,
    ScreenOffTimeout,
    ClipboardSync,
    RecordingFormat,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AppSettingsDefaults {
    pub launch_mode: Option<LaunchMode>,
    pub display: DisplayOverrides,
    pub scrcpy: ScrcpyOverrides,
}

impl AppSettingsDefaults {
    pub fn has_setting(&self, key: AppSettingKey) -> bool {
        match key {
            AppSettingKey::LaunchMode => self.launch_mode.is_some(),
            AppSettingKey::OverResolution => self.display.overres.is_some(),
            AppSettingKey::OversizedDpi => self.display.oversize.is_some(),
            AppSettingKey::Dpi => self.display.dpi.is_some(),
            AppSettingKey::WindowSize => {
                self.display.width.is_some()
                    || self.display.height.is_some()
                    || self.scrcpy.virtual_display_size_default
                    || self.scrcpy.window_width.is_some()
                    || self.scrcpy.window_height.is_some()
            }
            AppSettingKey::StayAwake => self.scrcpy.stay_awake.is_some(),
            AppSettingKey::ShowTouches => self.scrcpy.show_touches.is_some(),
            AppSettingKey::Audio => {
                self.scrcpy.audio.is_some()
                    || self.scrcpy.audio_source.is_some()
                    || self.scrcpy.require_audio.is_some()
            }
            AppSettingKey::Fullscreen => self.scrcpy.fullscreen.is_some(),
            AppSettingKey::AlwaysOnTop => self.scrcpy.always_on_top.is_some(),
            AppSettingKey::HostNice => self.scrcpy.host_nice_increment.is_some(),
            AppSettingKey::KeyboardInput => self.scrcpy.keyboard.is_some(),
            AppSettingKey::MouseInput => self.scrcpy.mouse.is_some(),
            AppSettingKey::GamepadInput => self.scrcpy.gamepad.is_some(),
            AppSettingKey::MaxFps => self.scrcpy.max_fps.is_some(),
            AppSettingKey::VideoBitrate => {
                self.scrcpy.video_bitrate.is_some() || self.scrcpy.video_bitrate_default
            }
            AppSettingKey::MaxCaptureSize => self.scrcpy.max_size.is_some(),
            AppSettingKey::VideoCodec => self.scrcpy.video_codec.is_some(),
            AppSettingKey::ScreenOff => self.scrcpy.turn_screen_off.is_some(),
            AppSettingKey::ScreenOffTimeout => self.scrcpy.screen_off_timeout.is_some(),
            AppSettingKey::ClipboardSync => self.scrcpy.clipboard_sync.is_some(),
            AppSettingKey::RecordingFormat => self.scrcpy.recording_format.is_some(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct DisplayOverrides {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub dpi: Option<u32>,
    pub overres: Option<bool>,
    pub oversize: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ScrcpyOverrides {
    pub host_nice_increment: Option<u8>,
    pub max_fps: Option<u16>,
    pub video_bitrate: Option<String>,
    pub video_bitrate_default: bool,
    pub max_size: Option<u32>,
    pub video_codec: Option<String>,
    pub fullscreen: Option<bool>,
    pub always_on_top: Option<bool>,
    pub window_width: Option<u32>,
    pub window_height: Option<u32>,
    pub virtual_display_size_default: bool,
    pub stay_awake: Option<bool>,
    pub show_touches: Option<bool>,
    pub turn_screen_off: Option<bool>,
    pub screen_off_timeout: Option<u64>,
    pub audio: Option<bool>,
    pub audio_source: Option<String>,
    pub require_audio: Option<bool>,
    pub keyboard: Option<String>,
    pub mouse: Option<String>,
    pub gamepad: Option<String>,
    pub clipboard_sync: Option<bool>,
    pub recording_format: Option<String>,
}

impl Settings {
    pub fn with_app_overrides(&self, overrides: &AppOverrides) -> Self {
        self.with_app_settings(None, overrides)
    }

    pub fn with_app_settings(
        &self,
        defaults: Option<&AppSettingsDefaults>,
        overrides: &AppOverrides,
    ) -> Self {
        let mut settings = self.clone();
        if let Some(defaults) = defaults {
            settings.apply_app_values(defaults.launch_mode, &defaults.display, &defaults.scrcpy);
        }
        settings.apply_app_values(overrides.launch_mode, &overrides.display, &overrides.scrcpy);
        for key in &overrides.use_global {
            settings.restore_global_setting(self, *key);
        }
        settings
    }

    fn apply_app_values(
        &mut self,
        launch_mode: Option<LaunchMode>,
        display: &DisplayOverrides,
        scrcpy: &ScrcpyOverrides,
    ) {
        if let Some(value) = launch_mode {
            self.launch_mode = value;
        }
        if scrcpy.virtual_display_size_default {
            self.display.width = DEFAULT_DISPLAY_WIDTH;
            self.display.height = DEFAULT_DISPLAY_HEIGHT;
            self.scrcpy.window_width = None;
            self.scrcpy.window_height = None;
        } else {
            if let Some(value) = display.width {
                self.display.width = value;
            }
            if let Some(value) = display.height {
                self.display.height = value;
            }
        }
        if let Some(value) = display.dpi {
            self.display.dpi = value;
        }
        if let Some(value) = display.overres {
            self.display.overres = value;
        }
        if let Some(value) = display.oversize {
            self.display.oversize = value;
        }

        if let Some(value) = scrcpy.host_nice_increment {
            self.scrcpy.host_nice_increment = value;
        }
        if let Some(value) = scrcpy.max_fps {
            self.scrcpy.max_fps = Some(value);
        }
        if scrcpy.video_bitrate_default {
            self.scrcpy.video_bitrate = None;
        } else if let Some(value) = &scrcpy.video_bitrate {
            self.scrcpy.video_bitrate = Some(value.clone());
        }
        if let Some(value) = scrcpy.max_size {
            self.scrcpy.max_size = Some(value);
        }
        if let Some(value) = &scrcpy.video_codec {
            self.scrcpy.video_codec = Some(value.clone());
        }
        if let Some(value) = scrcpy.fullscreen {
            self.scrcpy.fullscreen = value;
        }
        if let Some(value) = scrcpy.always_on_top {
            self.scrcpy.always_on_top = value;
        }
        if !scrcpy.virtual_display_size_default {
            if let Some(value) = scrcpy.window_width {
                self.scrcpy.window_width = Some(value);
            }
            if let Some(value) = scrcpy.window_height {
                self.scrcpy.window_height = Some(value);
            }
        }
        if let Some(value) = scrcpy.stay_awake {
            self.scrcpy.stay_awake = value;
        }
        if let Some(value) = scrcpy.show_touches {
            self.scrcpy.show_touches = value;
        }
        if let Some(value) = scrcpy.turn_screen_off {
            self.scrcpy.turn_screen_off = value;
        }
        if let Some(value) = scrcpy.screen_off_timeout {
            self.scrcpy.screen_off_timeout = Some(value);
        }
        if let Some(value) = scrcpy.audio {
            self.scrcpy.audio = value;
        }
        if let Some(value) = &scrcpy.audio_source {
            self.scrcpy.audio_source = value.clone();
        }
        if let Some(value) = scrcpy.require_audio {
            self.scrcpy.require_audio = value;
        }
        if let Some(value) = &scrcpy.keyboard {
            self.scrcpy.keyboard = value.clone();
        }
        if let Some(value) = &scrcpy.mouse {
            self.scrcpy.mouse = value.clone();
        }
        if let Some(value) = &scrcpy.gamepad {
            self.scrcpy.gamepad = value.clone();
        }
        if let Some(value) = scrcpy.clipboard_sync {
            self.scrcpy.clipboard_sync = value;
        }
        if let Some(value) = &scrcpy.recording_format {
            self.scrcpy.recording_format = value.clone();
        }
    }

    fn restore_global_setting(&mut self, global: &Self, key: AppSettingKey) {
        match key {
            AppSettingKey::LaunchMode => self.launch_mode = global.launch_mode,
            AppSettingKey::OverResolution => self.display.overres = global.display.overres,
            AppSettingKey::OversizedDpi => self.display.oversize = global.display.oversize,
            AppSettingKey::Dpi => self.display.dpi = global.display.dpi,
            AppSettingKey::WindowSize => {
                self.display.width = global.display.width;
                self.display.height = global.display.height;
                self.scrcpy.window_width = global.scrcpy.window_width;
                self.scrcpy.window_height = global.scrcpy.window_height;
            }
            AppSettingKey::StayAwake => self.scrcpy.stay_awake = global.scrcpy.stay_awake,
            AppSettingKey::ShowTouches => self.scrcpy.show_touches = global.scrcpy.show_touches,
            AppSettingKey::Audio => {
                self.scrcpy.audio = global.scrcpy.audio;
                self.scrcpy.audio_source = global.scrcpy.audio_source.clone();
                self.scrcpy.require_audio = global.scrcpy.require_audio;
            }
            AppSettingKey::Fullscreen => self.scrcpy.fullscreen = global.scrcpy.fullscreen,
            AppSettingKey::AlwaysOnTop => self.scrcpy.always_on_top = global.scrcpy.always_on_top,
            AppSettingKey::HostNice => {
                self.scrcpy.host_nice_increment = global.scrcpy.host_nice_increment
            }
            AppSettingKey::KeyboardInput => self.scrcpy.keyboard = global.scrcpy.keyboard.clone(),
            AppSettingKey::MouseInput => self.scrcpy.mouse = global.scrcpy.mouse.clone(),
            AppSettingKey::GamepadInput => self.scrcpy.gamepad = global.scrcpy.gamepad.clone(),
            AppSettingKey::MaxFps => self.scrcpy.max_fps = global.scrcpy.max_fps,
            AppSettingKey::VideoBitrate => {
                self.scrcpy.video_bitrate = global.scrcpy.video_bitrate.clone()
            }
            AppSettingKey::MaxCaptureSize => self.scrcpy.max_size = global.scrcpy.max_size,
            AppSettingKey::VideoCodec => {
                self.scrcpy.video_codec = global.scrcpy.video_codec.clone()
            }
            AppSettingKey::ScreenOff => self.scrcpy.turn_screen_off = global.scrcpy.turn_screen_off,
            AppSettingKey::ScreenOffTimeout => {
                self.scrcpy.screen_off_timeout = global.scrcpy.screen_off_timeout
            }
            AppSettingKey::ClipboardSync => {
                self.scrcpy.clipboard_sync = global.scrcpy.clipboard_sync
            }
            AppSettingKey::RecordingFormat => {
                self.scrcpy.recording_format = global.scrcpy.recording_format.clone()
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConfigStore {
    root: PathBuf,
}

impl ConfigStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn from_environment() -> Self {
        let root = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("phone");
        Self::new(root)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn global_path(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    pub fn apps_path(&self) -> PathBuf {
        self.root.join("apps")
    }

    pub async fn load(&self) -> Result<Config> {
        let path = self.global_path();
        if !fs::try_exists(&path).await? {
            let legacy_default = DisplaySettings {
                dpi: DEFAULT_DISPLAY_DPI,
                ..DisplaySettings::default()
            };
            self.migrate_app_configs(&legacy_default).await?;
            return Ok(Config::default());
        }
        let text = fs::read_to_string(&path).await?;
        let document: toml::Value = toml::from_str(&text)
            .map_err(|error| PhoneError::Config(format!("{}: {error}", path.display())))?;
        let mut config: Config = document
            .clone()
            .try_into()
            .map_err(|error| PhoneError::Config(format!("{}: {error}", path.display())))?;
        if config.version < CONFIG_VERSION {
            config.settings.display.dpi = document
                .get("settings")
                .and_then(|settings| settings.get("display"))
                .and_then(|display| display.get("dpi"))
                .and_then(toml::Value::as_integer)
                .and_then(|dpi| u32::try_from(dpi).ok())
                .unwrap_or(DEFAULT_DISPLAY_DPI);
            let legacy_display = config.settings.display.clone();
            self.migrate_app_configs(&legacy_display).await?;
            migrate_legacy_display_density(&mut config.settings.display)?;
            if config.version == 1 && config.settings.scrcpy.max_fps == Some(65) {
                config.settings.scrcpy.max_fps = Some(60);
            }
            normalize_global_video_bitrate(&mut config.settings.scrcpy.video_bitrate);
            config.version = CONFIG_VERSION;
            self.save(&config).await?;
        }
        Ok(config)
    }

    pub async fn load_app(&self, package: &str) -> Result<AppOverrides> {
        let _config = self.load().await?;
        validate_app_key(package)?;
        let path = self.apps_path().join(format!("{package}.toml"));
        if !fs::try_exists(&path).await? {
            return Ok(AppOverrides::default());
        }
        let text = fs::read_to_string(&path).await?;
        let mut overrides: AppOverrides = toml::from_str(&text)
            .map_err(|error| PhoneError::Config(format!("{}: {error}", path.display())))?;
        let mut changed = false;
        if overrides.version < APP_CONFIG_VERSION {
            overrides.version = APP_CONFIG_VERSION;
            changed = true;
        }
        if normalize_app_video_bitrate(&mut overrides.scrcpy) {
            changed = true;
        }
        if changed {
            self.save_app(package, &overrides).await?;
        }
        Ok(overrides)
    }

    pub async fn save(&self, config: &Config) -> Result<()> {
        let mut normalized = config.clone();
        normalized.version = CONFIG_VERSION;
        let text = toml::to_string_pretty(&normalized)
            .map_err(|error| PhoneError::Config(format!("serialize config: {error}")))?;
        write_atomic(&self.global_path(), &text).await
    }

    pub async fn save_app(&self, package: &str, overrides: &AppOverrides) -> Result<()> {
        validate_app_key(package)?;
        let mut normalized = overrides.clone();
        normalized.version = APP_CONFIG_VERSION;
        let text = toml::to_string_pretty(&normalized)
            .map_err(|error| PhoneError::Config(format!("serialize app config: {error}")))?;
        write_atomic(&self.apps_path().join(format!("{package}.toml")), &text).await
    }

    async fn migrate_app_configs(&self, legacy_global: &DisplaySettings) -> Result<()> {
        let apps_path = self.apps_path();
        if !fs::try_exists(&apps_path).await? {
            return Ok(());
        }
        let migrated_global = migrated_legacy_display_density(legacy_global)?;
        let mut entries = fs::read_dir(&apps_path).await?;
        while let Some(entry) = entries.next_entry().await? {
            if !entry.file_type().await?.is_file() {
                continue;
            }
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("toml") {
                continue;
            }
            let Some(package) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            validate_app_key(package)?;
            let text = fs::read_to_string(&path).await?;
            let mut overrides: AppOverrides = toml::from_str(&text)
                .map_err(|error| PhoneError::Config(format!("{}: {error}", path.display())))?;
            if overrides.version >= APP_CONFIG_VERSION {
                continue;
            }
            migrate_legacy_app_density(&mut overrides, legacy_global, &migrated_global)?;
            normalize_app_video_bitrate(&mut overrides.scrcpy);
            overrides.version = APP_CONFIG_VERSION;
            self.save_app(package, &overrides).await?;
        }
        Ok(())
    }

    pub async fn reset_all(&self) -> Result<()> {
        remove_owned(&self.global_path()).await?;
        remove_owned(&self.apps_path()).await?;
        Ok(())
    }
}

fn migrated_legacy_display_density(display: &DisplaySettings) -> Result<DisplaySettings> {
    let mut migrated = display.clone();
    migrate_legacy_display_density(&mut migrated)?;
    Ok(migrated)
}

fn migrate_legacy_display_density(display: &mut DisplaySettings) -> Result<()> {
    let was_enabled = display.oversize;
    let effective_dpi = if was_enabled {
        display.dpi.checked_mul(2).ok_or_else(|| {
            PhoneError::Config("virtual display DPI overflow during migration".to_owned())
        })?
    } else {
        display.dpi
    };
    if !was_enabled && effective_dpi == DEFAULT_DISPLAY_DPI {
        display.dpi = DEFAULT_DPI_OVERRIDE;
        display.oversize = false;
    } else {
        display.dpi = effective_dpi;
        display.oversize = true;
    }
    Ok(())
}

fn migrate_legacy_app_density(
    overrides: &mut AppOverrides,
    legacy_global: &DisplaySettings,
    migrated_global: &DisplaySettings,
) -> Result<()> {
    let had_dpi_override = overrides.display.dpi.is_some();
    let had_oversize_override = overrides.display.oversize.is_some();
    let legacy_dpi = overrides.display.dpi.unwrap_or(legacy_global.dpi);
    let legacy_oversize = overrides.display.oversize.unwrap_or(legacy_global.oversize);
    let effective_dpi = if legacy_oversize {
        legacy_dpi.checked_mul(2).ok_or_else(|| {
            PhoneError::Config("app virtual display DPI overflow during migration".to_owned())
        })?
    } else {
        legacy_dpi
    };
    let migrated_oversize = legacy_oversize || effective_dpi != DEFAULT_DISPLAY_DPI;
    let migrated_dpi = if migrated_oversize {
        effective_dpi
    } else {
        DEFAULT_DPI_OVERRIDE
    };

    if had_oversize_override || migrated_oversize != migrated_global.oversize {
        overrides.display.oversize = Some(migrated_oversize);
    }
    if had_dpi_override || (migrated_oversize && migrated_dpi != migrated_global.dpi) {
        overrides.display.dpi = Some(migrated_dpi);
    } else {
        overrides.display.dpi = None;
    }
    Ok(())
}

fn is_listed_video_bitrate(value: &str) -> bool {
    VIDEO_BITRATE_PRESETS.contains(&value)
}

fn normalize_global_video_bitrate(video_bitrate: &mut Option<String>) {
    if video_bitrate
        .as_deref()
        .is_some_and(|value| !is_listed_video_bitrate(value))
    {
        *video_bitrate = None;
    }
}

fn normalize_app_video_bitrate(overrides: &mut ScrcpyOverrides) -> bool {
    if overrides.video_bitrate_default {
        let changed = overrides.video_bitrate.take().is_some();
        return changed;
    }
    if overrides
        .video_bitrate
        .as_deref()
        .is_some_and(|value| !is_listed_video_bitrate(value))
    {
        overrides.video_bitrate = None;
        overrides.video_bitrate_default = true;
        return true;
    }
    false
}

fn validate_app_key(package: &str) -> Result<()> {
    if package.is_empty()
        || !package.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
    {
        return Err(PhoneError::Config(format!(
            "invalid app configuration key `{package}`"
        )));
    }
    Ok(())
}

async fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| PhoneError::Config(format!("no parent for {}", path.display())))?;
    fs::create_dir_all(parent).await?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let temp = parent.join(format!(
        ".{}.tmp-{}-{}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        stamp
    ));
    fs::write(&temp, text).await?;
    fs::set_permissions(&temp, Permissions::from_mode(0o600)).await?;
    fs::rename(&temp, path).await?;
    Ok(())
}

async fn remove_owned(path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() {
        return Err(PhoneError::Config(format!(
            "refusing to remove symlink {}",
            path.display()
        )));
    }
    if metadata.is_dir() {
        fs::remove_dir_all(path).await?;
    } else {
        fs::remove_file(path).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_parse_and_include_five_optional_apps() {
        let catalog = builtins().expect("embedded defaults parse");
        assert_eq!(catalog.version, 1);
        assert_eq!(catalog.apps.len(), 5);
        assert!(catalog.apps.iter().all(|app| app.optional));
        assert!(
            catalog
                .apps
                .iter()
                .find(|app| app.alias == "starrail")
                .expect("Star Rail entry")
                .system_ui_warning
        );
        assert!(
            !catalog
                .apps
                .iter()
                .find(|app| app.alias == "games")
                .expect("Google Play Games entry")
                .system_ui_warning
        );
        assert!(
            catalog
                .apps
                .iter()
                .any(|app| app.alias == "chatgpt")
        );
    }

    #[test]
    fn embedded_walmart_profile_is_keyed_by_package_id() {
        let catalog = builtins().expect("embedded app defaults parse");
        let walmart = catalog
            .apps
            .iter()
            .find(|app| app.alias == "walmart")
            .expect("Walmart alias");
        assert_eq!(walmart.package_candidates, ["com.walmart.android"]);

        let profile = catalog
            .app_settings
            .get("com.walmart.android")
            .expect("embedded Walmart profile");
        assert_eq!(profile.launch_mode, Some(LaunchMode::StartAsProgram));
        assert_eq!(profile.display.width, Some(900));
        assert_eq!(profile.display.height, Some(1600));
        assert_eq!(profile.display.dpi, Some(300));
        assert_eq!(profile.display.oversize, Some(true));
        assert_eq!(profile.scrcpy.max_fps, None);
    }

    #[test]
    fn embedded_chatgpt_profile_is_keyed_by_package_id() {
        let catalog = builtins().expect("embedded app defaults parse");
        let chatgpt = catalog
            .apps
            .iter()
            .find(|app| app.alias == "chatgpt")
            .expect("ChatGPT alias");
        assert_eq!(chatgpt.package_candidates, ["com.openai.chatgpt"]);

        let profile = catalog
            .app_settings
            .get("com.openai.chatgpt")
            .expect("embedded ChatGPT profile");
        assert_eq!(profile.launch_mode, Some(LaunchMode::StartAsProgram));
        assert_eq!(profile.display.width, Some(900));
        assert_eq!(profile.display.height, Some(1600));
        assert_eq!(profile.display.dpi, Some(300));
        assert_eq!(profile.display.oversize, Some(true));
    }

    #[test]
    fn bundled_app_defaults_fill_gaps_while_user_choices_take_precedence() {
        let global = Settings {
            launch_mode: LaunchMode::StartOnHome,
            display: DisplaySettings {
                width: 1920,
                height: 1080,
                dpi: 240,
                ..Default::default()
            },
            scrcpy: ScrcpySettings {
                max_fps: Some(45),
                ..Default::default()
            },
        };

        let defaults = AppSettingsDefaults {
            launch_mode: Some(LaunchMode::StartAsProgram),
            display: DisplayOverrides {
                width: Some(900),
                height: Some(1600),
                dpi: Some(380),
                oversize: Some(true),
                ..Default::default()
            },
            ..Default::default()
        };
        let overrides = AppOverrides {
            display: DisplayOverrides {
                dpi: Some(420),
                ..Default::default()
            },
            use_global: BTreeSet::from([AppSettingKey::LaunchMode]),
            ..Default::default()
        };

        let effective = global.with_app_settings(Some(&defaults), &overrides);

        assert_eq!(effective.launch_mode, LaunchMode::StartOnHome);
        assert_eq!(effective.display.width, 900);
        assert_eq!(effective.display.height, 1600);
        assert_eq!(effective.display.dpi, 420);
        assert!(effective.display.oversize);
        assert_eq!(effective.scrcpy.max_fps, Some(45));
    }

    #[test]
    fn explicit_global_choice_bypasses_bundled_app_default() {
        let global = Settings {
            display: DisplaySettings {
                dpi: 240,
                ..Default::default()
            },
            ..Default::default()
        };
        let defaults = AppSettingsDefaults {
            display: DisplayOverrides {
                dpi: Some(380),
                oversize: Some(true),
                ..Default::default()
            },
            ..Default::default()
        };
        let overrides = AppOverrides {
            use_global: BTreeSet::from([AppSettingKey::Dpi]),
            ..Default::default()
        };

        let effective = global.with_app_settings(Some(&defaults), &overrides);

        assert_eq!(effective.display.dpi, 240);
        assert!(effective.display.oversize);
    }

    #[test]
    fn audio_global_choice_bypasses_all_bundled_audio_defaults() {
        let global = Settings {
            scrcpy: ScrcpySettings {
                audio: false,
                audio_source: "mic".to_owned(),
                require_audio: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let defaults = AppSettingsDefaults {
            scrcpy: ScrcpyOverrides {
                audio_source: Some("output".to_owned()),
                require_audio: Some(false),
                ..Default::default()
            },
            ..Default::default()
        };
        let overrides = AppOverrides {
            use_global: BTreeSet::from([AppSettingKey::Audio]),
            ..Default::default()
        };

        assert!(defaults.has_setting(AppSettingKey::Audio));
        let effective = global.with_app_settings(Some(&defaults), &overrides);

        assert!(!effective.scrcpy.audio);
        assert_eq!(effective.scrcpy.audio_source, "mic");
        assert!(effective.scrcpy.require_audio);
    }

    #[test]
    fn display_switches_double_independently() {
        let mut display = DisplaySettings::default();
        assert_eq!(display.dimensions().unwrap(), (1920, 1080, 160));
        display.overres = true;
        assert_eq!(display.dimensions().unwrap(), (3840, 2160, 160));
        display.oversize = true;
        assert_eq!(display.dimensions().unwrap(), (3840, 2160, 420));
        display.dpi = 320;
        assert_eq!(display.dimensions().unwrap(), (3840, 2160, 320));
        display.oversize = false;
        assert_eq!(display.dimensions().unwrap(), (3840, 2160, 160));
    }

    #[test]
    fn app_overrides_merge_without_losing_global_defaults() {
        let settings = Settings::default();
        let overrides = AppOverrides {
            version: APP_CONFIG_VERSION,
            launch_mode: Some(LaunchMode::StartOnHome),
            display: DisplayOverrides {
                overres: Some(true),
                ..Default::default()
            },
            scrcpy: ScrcpyOverrides {
                max_fps: Some(120),
                ..Default::default()
            },
            use_global: BTreeSet::new(),
        };
        let effective = settings.with_app_overrides(&overrides);
        assert_eq!(effective.launch_mode, LaunchMode::StartOnHome);
        assert!(effective.display.overres);
        assert_eq!(effective.scrcpy.max_fps, Some(120));
        assert!(effective.scrcpy.stay_awake);
    }

    #[test]
    fn app_bitrate_default_overrides_a_global_preset() {
        let mut settings = Settings::default();
        settings.scrcpy.video_bitrate = Some("16M".to_owned());
        let overrides = AppOverrides {
            scrcpy: ScrcpyOverrides {
                video_bitrate_default: true,
                ..Default::default()
            },
            ..Default::default()
        };

        assert_eq!(
            settings.with_app_overrides(&overrides).scrcpy.video_bitrate,
            None
        );
    }

    #[test]
    fn app_virtual_display_default_overrides_global_and_stored_sizes() {
        let mut settings = Settings::default();
        settings.display.width = 1280;
        settings.display.height = 720;
        settings.scrcpy.window_width = Some(1280);
        settings.scrcpy.window_height = Some(720);
        let overrides = AppOverrides {
            display: DisplayOverrides {
                width: Some(1600),
                height: Some(900),
                ..Default::default()
            },
            scrcpy: ScrcpyOverrides {
                window_width: Some(1600),
                window_height: Some(900),
                virtual_display_size_default: true,
                ..Default::default()
            },
            ..Default::default()
        };

        let effective = settings.with_app_overrides(&overrides);

        assert_eq!(
            (effective.display.width, effective.display.height),
            (DEFAULT_DISPLAY_WIDTH, DEFAULT_DISPLAY_HEIGHT)
        );
        assert_eq!(effective.scrcpy.window_width, None);
        assert_eq!(effective.scrcpy.window_height, None);
    }

    #[test]
    fn legacy_app_size_overrides_load_without_default_marker() {
        let overrides: AppOverrides = toml::from_str(
            "[display]\nwidth = 1280\nheight = 720\n\n[scrcpy]\nwindow_width = 1280\nwindow_height = 720\n",
        )
        .expect("legacy app settings parse");

        assert!(!overrides.scrcpy.virtual_display_size_default);
        let effective = Settings::default().with_app_overrides(&overrides);
        assert_eq!(
            (effective.display.width, effective.display.height),
            (1280, 720)
        );
        assert_eq!(effective.scrcpy.window_width, Some(1280));
        assert_eq!(effective.scrcpy.window_height, Some(720));
    }

    #[test]
    fn launch_mode_defaults_to_start_as_program() {
        assert_eq!(Settings::default().launch_mode, LaunchMode::StartAsProgram);
    }

    #[test]
    fn scrcpy_fps_defaults_to_sixty() {
        assert_eq!(Settings::default().scrcpy.max_fps, Some(60));
    }

    #[test]
    fn host_nice_increment_defaults_to_four() {
        assert_eq!(Settings::default().scrcpy.host_nice_increment, 4);
    }

    #[test]
    fn legacy_config_without_launch_mode_uses_program_default() {
        let config: Config = toml::from_str("version = 1\n").expect("legacy config parses");
        assert_eq!(config.settings.launch_mode, LaunchMode::StartAsProgram);
    }

    #[tokio::test]
    async fn config_round_trips_in_a_temporary_root() {
        let root = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(root.path().join("phone"));
        let mut config = Config::default();
        config.favorites.push("starrail".to_owned());
        config.settings.launch_mode = LaunchMode::StartOnHome;
        store.save(&config).await.unwrap();
        let loaded = store.load().await.unwrap();
        assert_eq!(loaded.favorites, vec!["starrail"]);
        assert_eq!(loaded.settings.launch_mode, LaunchMode::StartOnHome);
        store.reset_all().await.unwrap();
        assert!(!tokio::fs::try_exists(store.global_path()).await.unwrap());
    }

    #[tokio::test]
    async fn loading_v1_config_migrates_saved_default_fps_to_sixty() {
        let root = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(root.path().join("phone"));
        tokio::fs::create_dir_all(store.root()).await.unwrap();
        tokio::fs::write(
            store.global_path(),
            "version = 1\n\n[settings.scrcpy]\nmax_fps = 65\n",
        )
        .await
        .unwrap();

        let config = store.load().await.unwrap();

        assert_eq!(config.version, CONFIG_VERSION);
        assert_eq!(config.settings.scrcpy.max_fps, Some(60));
        let saved = tokio::fs::read_to_string(store.global_path())
            .await
            .unwrap();
        assert!(saved.contains("version = 4"));
        assert!(saved.contains("max_fps = 60"));
    }

    #[tokio::test]
    async fn loading_v1_config_preserves_nondefault_fps() {
        let root = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(root.path().join("phone"));
        tokio::fs::create_dir_all(store.root()).await.unwrap();
        tokio::fs::write(
            store.global_path(),
            "version = 1\n\n[settings.scrcpy]\nmax_fps = 75\n",
        )
        .await
        .unwrap();

        let config = store.load().await.unwrap();

        assert_eq!(config.version, CONFIG_VERSION);
        assert_eq!(config.settings.scrcpy.max_fps, Some(75));
    }

    #[tokio::test]
    async fn loading_v2_config_migrates_unlisted_bitrate_to_default() {
        let root = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(root.path().join("phone"));
        tokio::fs::create_dir_all(store.root()).await.unwrap();
        tokio::fs::write(
            store.global_path(),
            "version = 2\n\n[settings.scrcpy]\nvideo_bitrate = \"5M\"\n",
        )
        .await
        .unwrap();

        let config = store.load().await.unwrap();

        assert_eq!(config.version, CONFIG_VERSION);
        assert_eq!(config.settings.scrcpy.video_bitrate, None);
        assert_eq!(config.settings.scrcpy.host_nice_increment, 4);
        assert_eq!(config.settings.display.dpi, DEFAULT_DPI_OVERRIDE);
        assert!(!config.settings.display.oversize);
        let saved = tokio::fs::read_to_string(store.global_path())
            .await
            .unwrap();
        assert!(saved.contains("version = 4"));
        assert!(!saved.contains("video_bitrate = \"5M\""));
    }

    #[tokio::test]
    async fn loading_v3_config_migrates_global_and_app_dpi_to_final_density() {
        let root = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(root.path().join("phone"));
        tokio::fs::create_dir_all(store.apps_path()).await.unwrap();
        tokio::fs::write(
            store.global_path(),
            "version = 3\n\n[settings.display]\ndpi = 160\noversize = true\n",
        )
        .await
        .unwrap();
        tokio::fs::write(
            store.apps_path().join("com.example.app.toml"),
            "[display]\ndpi = 140\n",
        )
        .await
        .unwrap();

        let config = store.load().await.unwrap();
        let overrides = store.load_app("com.example.app").await.unwrap();

        assert_eq!(config.settings.display.dpi, 320);
        assert!(config.settings.display.oversize);
        assert_eq!(config.settings.display.dimensions().unwrap().2, 320);
        assert_eq!(overrides.version, APP_CONFIG_VERSION);
        let app_settings = config.settings.with_app_overrides(&overrides);
        assert_eq!(app_settings.display.dpi, 280);
        assert_eq!(app_settings.display.dimensions().unwrap().2, 280);
    }

    #[tokio::test]
    async fn loading_v3_app_density_override_can_disable_global_dpi_override() {
        let root = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(root.path().join("phone"));
        tokio::fs::create_dir_all(store.apps_path()).await.unwrap();
        tokio::fs::write(
            store.global_path(),
            "version = 3\n\n[settings.display]\ndpi = 160\noversize = true\n",
        )
        .await
        .unwrap();
        tokio::fs::write(
            store.apps_path().join("com.example.app.toml"),
            "[display]\noversize = false\n",
        )
        .await
        .unwrap();

        let config = store.load().await.unwrap();
        let overrides = store.load_app("com.example.app").await.unwrap();
        let app_settings = config.settings.with_app_overrides(&overrides);

        assert_eq!(app_settings.display.dimensions().unwrap().2, 160);
        assert_eq!(overrides.display.oversize, Some(false));
    }

    #[tokio::test]
    async fn loading_v2_config_keeps_listed_bitrate() {
        let root = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(root.path().join("phone"));
        tokio::fs::create_dir_all(store.root()).await.unwrap();
        tokio::fs::write(
            store.global_path(),
            "version = 2\n\n[settings.scrcpy]\nvideo_bitrate = \"8M\"\n",
        )
        .await
        .unwrap();

        let config = store.load().await.unwrap();

        assert_eq!(config.settings.scrcpy.video_bitrate.as_deref(), Some("8M"));
    }

    #[tokio::test]
    async fn loading_app_config_migrates_unlisted_bitrate_to_explicit_default() {
        let root = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(root.path().join("phone"));
        tokio::fs::create_dir_all(store.apps_path()).await.unwrap();
        let path = store.apps_path().join("com.example.app.toml");
        tokio::fs::write(&path, "[scrcpy]\nvideo_bitrate = \"5M\"\n")
            .await
            .unwrap();

        let overrides = store.load_app("com.example.app").await.unwrap();

        assert_eq!(overrides.scrcpy.video_bitrate, None);
        assert!(overrides.scrcpy.video_bitrate_default);
        let saved = tokio::fs::read_to_string(path).await.unwrap();
        assert!(saved.contains("video_bitrate_default = true"));
        assert!(!saved.contains("video_bitrate = \"5M\""));
    }

    #[tokio::test]
    async fn loading_app_config_keeps_listed_bitrate() {
        let root = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(root.path().join("phone"));
        tokio::fs::create_dir_all(store.apps_path()).await.unwrap();
        tokio::fs::write(
            store.apps_path().join("com.example.app.toml"),
            "[scrcpy]\nvideo_bitrate = \"4M\"\n",
        )
        .await
        .unwrap();

        let overrides = store.load_app("com.example.app").await.unwrap();

        assert_eq!(overrides.scrcpy.video_bitrate.as_deref(), Some("4M"));
        assert!(!overrides.scrcpy.video_bitrate_default);
    }

    #[tokio::test]
    async fn loading_v1_app_config_preserves_values_and_migrates_source_markers() {
        let root = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(root.path().join("phone"));
        tokio::fs::create_dir_all(store.apps_path()).await.unwrap();
        let path = store.apps_path().join("com.example.app.toml");
        tokio::fs::write(&path, "version = 1\n\n[display]\ndpi = 320\n")
            .await
            .unwrap();

        let overrides = store.load_app("com.example.app").await.unwrap();

        assert_eq!(overrides.version, APP_CONFIG_VERSION);
        assert_eq!(overrides.display.dpi, Some(320));
        assert!(overrides.use_global.is_empty());
        let saved = tokio::fs::read_to_string(path).await.unwrap();
        assert!(saved.contains("version = 2"));
        assert!(saved.contains("dpi = 320"));
    }
}
