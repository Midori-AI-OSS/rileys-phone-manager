use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};

use crate::cli::Cli;
use crate::config::{
    AppOverrides, AppSettingKey, BuiltinCatalog, Config, ConfigStore, DEFAULT_DISPLAY_HEIGHT,
    DEFAULT_DISPLAY_WIDTH, DISPLAY_SIZE_PRESETS, DPI_PRESETS, LaunchMode, Settings,
    VIDEO_BITRATE_PRESETS,
};
use crate::device::{AndroidApp, Device, RebootMode};
use crate::error::Result;
use crate::launch::{self, LaunchOverrides};
use crate::package;
use crate::process;
use crate::ui_runtime::{PowerOperationOutcome, UiEvent, UiRuntime};

type PhoneTerminal = Terminal<CrosstermBackend<io::Stdout>>;

const UI_BACKGROUND: Color = Color::Rgb(10, 12, 28);
const UI_FOREGROUND: Color = Color::Rgb(236, 241, 255);
const UI_ACCENT: Color = Color::Rgb(128, 224, 255);
const UI_MUTED: Color = Color::Rgb(124, 117, 166);
const SYSTEM_UI_WARNING_TEXT: &str = " * App UI issues with system UI";
const FPS_PRESETS: [u16; 6] = [15, 30, 45, 60, 90, 120];
const HOST_NICE_PRESETS: [u8; 5] = [0, 2, 4, 8, 12];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Screen {
    Launcher,
    AppManagement,
    Power,
    Settings,
}

impl Screen {
    fn previous(self) -> Self {
        match self {
            Self::Launcher => Self::Settings,
            Self::AppManagement => Self::Launcher,
            Self::Power => Self::AppManagement,
            Self::Settings => Self::Power,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Launcher => Self::AppManagement,
            Self::AppManagement => Self::Power,
            Self::Power => Self::Settings,
            Self::Settings => Self::Launcher,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Launcher => 0,
            Self::AppManagement => 1,
            Self::Power => 2,
            Self::Settings => 3,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Launcher => "Launcher",
            Self::AppManagement => "App Management",
            Self::Power => "Power",
            Self::Settings => "Settings",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PaneFocus {
    Data,
    Actions,
    Tabs,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LauncherPane {
    Actions,
    AppSettings,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SettingsView {
    Rows,
    Values,
}

#[derive(Clone, Debug)]
struct PaneTransition {
    from: LauncherPane,
    to: LauncherPane,
    started_at: Instant,
}

impl PaneTransition {
    const DURATION: Duration = Duration::from_millis(180);

    fn progress(&self) -> f32 {
        (self.started_at.elapsed().as_secs_f32() / Self::DURATION.as_secs_f32()).min(1.0)
    }
}

#[derive(Clone, Debug)]
struct SystemUiWarningTransition {
    from: f32,
    to: f32,
    started_at: Instant,
}

impl SystemUiWarningTransition {
    const DURATION: Duration = Duration::from_millis(180);

    fn progress(&self) -> f32 {
        let progress = (self.started_at.elapsed().as_secs_f32() / Self::DURATION.as_secs_f32())
            .clamp(0.0, 1.0);
        let eased = progress * progress * (3.0 - 2.0 * progress);
        self.from + (self.to - self.from) * eased
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UiAction {
    ControlPhone,
    LaunchVirtualDefault,
    LaunchVirtualProgram,
    LaunchVirtualHome,
    LaunchPhysical,
    ToggleFavorite,
    ToggleRecordNext,
    InstallPackage,
    UpdatePackage,
    UninstallPackage,
    ClearPackageData,
    InspectPackage,
    GrantPermission,
    RevokePermission,
    CheckApk,
    ToggleSystemMode,
    EditAppSettings,
    Refresh,
    ResetConfiguration,
    RebootNormal,
    RebootRecovery,
    RebootBootloader,
    ShutdownPhone,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PowerAction {
    RebootNormal,
    RebootRecovery,
    RebootBootloader,
    Shutdown,
}

impl PowerAction {
    fn label(self) -> &'static str {
        match self {
            Self::RebootNormal => "Restart phone",
            Self::RebootRecovery => "Restart to recovery",
            Self::RebootBootloader => "Restart to bootloader",
            Self::Shutdown => "Shut down phone",
        }
    }

    fn reboot_mode(self) -> Option<RebootMode> {
        match self {
            Self::RebootNormal => Some(RebootMode::Normal),
            Self::RebootRecovery => Some(RebootMode::Recovery),
            Self::RebootBootloader => Some(RebootMode::Bootloader),
            Self::Shutdown => None,
        }
    }

    fn is_normal_reboot(self) -> bool {
        self == Self::RebootNormal
    }
}

#[derive(Clone, Debug)]
struct PowerProgress {
    action: PowerAction,
    started_at: Instant,
}

#[derive(Clone)]
struct MenuEntry {
    label: String,
    action: UiAction,
    enabled: bool,
}

impl MenuEntry {
    fn new(label: impl Into<String>, action: UiAction, enabled: bool) -> Self {
        Self {
            label: label.into(),
            action,
            enabled,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SettingRow {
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

const SETTING_ROWS: &[SettingRow] = &[
    SettingRow::LaunchMode,
    SettingRow::OverResolution,
    SettingRow::OversizedDpi,
    SettingRow::WindowSize,
    SettingRow::StayAwake,
    SettingRow::ShowTouches,
    SettingRow::Audio,
    SettingRow::Fullscreen,
    SettingRow::AlwaysOnTop,
    SettingRow::HostNice,
    SettingRow::KeyboardInput,
    SettingRow::MouseInput,
    SettingRow::GamepadInput,
    SettingRow::MaxFps,
    SettingRow::VideoBitrate,
    SettingRow::MaxCaptureSize,
    SettingRow::VideoCodec,
    SettingRow::ScreenOff,
    SettingRow::ScreenOffTimeout,
    SettingRow::ClipboardSync,
    SettingRow::RecordingFormat,
];

impl SettingRow {
    fn all() -> &'static [Self] {
        SETTING_ROWS
    }

    #[cfg(test)]
    fn index(self) -> usize {
        Self::all()
            .iter()
            .position(|row| *row == self)
            .expect("setting row is present in SETTING_ROWS")
    }

    fn label(self) -> &'static str {
        match self {
            Self::LaunchMode => "Launch: system UI",
            Self::OverResolution => "Display: over-resolution",
            Self::OversizedDpi => "Display: override DPI",
            Self::Dpi => "Display: DPI",
            Self::StayAwake => "Power: stay awake",
            Self::ShowTouches => "Power: show touches",
            Self::Audio => "Audio",
            Self::Fullscreen => "Window: fullscreen",
            Self::AlwaysOnTop => "Window: always on top",
            Self::HostNice => "Host: process nice",
            Self::KeyboardInput => "Input: keyboard",
            Self::MouseInput => "Input: mouse",
            Self::GamepadInput => "Input: gamepad",
            Self::MaxFps => "Video: max FPS",
            Self::VideoBitrate => "Video: bitrate",
            Self::MaxCaptureSize => "Video: max capture size",
            Self::VideoCodec => "Video: codec",
            Self::WindowSize => "Display/window size",
            Self::ScreenOff => "Power: turn screen off",
            Self::ScreenOffTimeout => "Power: screen-off timeout",
            Self::ClipboardSync => "Clipboard sync",
            Self::RecordingFormat => "Recording format",
        }
    }

    fn app_setting_key(self) -> AppSettingKey {
        match self {
            Self::LaunchMode => AppSettingKey::LaunchMode,
            Self::OverResolution => AppSettingKey::OverResolution,
            Self::OversizedDpi => AppSettingKey::OversizedDpi,
            Self::Dpi => AppSettingKey::Dpi,
            Self::WindowSize => AppSettingKey::WindowSize,
            Self::StayAwake => AppSettingKey::StayAwake,
            Self::ShowTouches => AppSettingKey::ShowTouches,
            Self::Audio => AppSettingKey::Audio,
            Self::Fullscreen => AppSettingKey::Fullscreen,
            Self::AlwaysOnTop => AppSettingKey::AlwaysOnTop,
            Self::HostNice => AppSettingKey::HostNice,
            Self::KeyboardInput => AppSettingKey::KeyboardInput,
            Self::MouseInput => AppSettingKey::MouseInput,
            Self::GamepadInput => AppSettingKey::GamepadInput,
            Self::MaxFps => AppSettingKey::MaxFps,
            Self::VideoBitrate => AppSettingKey::VideoBitrate,
            Self::MaxCaptureSize => AppSettingKey::MaxCaptureSize,
            Self::VideoCodec => AppSettingKey::VideoCodec,
            Self::ScreenOff => AppSettingKey::ScreenOff,
            Self::ScreenOffTimeout => AppSettingKey::ScreenOffTimeout,
            Self::ClipboardSync => AppSettingKey::ClipboardSync,
            Self::RecordingFormat => AppSettingKey::RecordingFormat,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum SettingChoice {
    UseGlobal,
    UseAppDefault,
    LaunchMode(LaunchMode),
    Boolean(bool),
    Dpi(u32),
    Enum(String),
    Fps(Option<u16>),
    HostNice(u8),
    VideoBitrate(Option<String>),
    DisplaySizeDefault,
    DisplaySize(u32, u32),
    CustomDisplaySize,
    Edit,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum SettingsTarget {
    Global,
    App(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DialogOutcome {
    Pending,
    Accepted,
    Cancelled,
}

struct ConfirmDialogState {
    selected: usize,
}

impl ConfirmDialogState {
    fn with_default_yes(default_yes: bool) -> Self {
        Self {
            selected: usize::from(!default_yes),
        }
    }

    fn move_up(&mut self) {
        self.selected = previous_index(self.selected, 2);
    }

    fn move_down(&mut self) {
        self.selected = advance_index(self.selected, 2, 1);
    }

    fn activate(&self) -> DialogOutcome {
        if self.selected == 0 {
            DialogOutcome::Accepted
        } else {
            DialogOutcome::Cancelled
        }
    }
}

struct InputDialogState {
    value: String,
    cursor: usize,
}

impl InputDialogState {
    fn new(value: impl Into<String>) -> Self {
        let value = value.into();
        let cursor = value.len();
        Self { value, cursor }
    }

    fn value(&self) -> &str {
        &self.value
    }

    fn handle(&mut self, code: KeyCode) -> DialogOutcome {
        match code {
            KeyCode::Esc => DialogOutcome::Cancelled,
            KeyCode::Enter => DialogOutcome::Accepted,
            KeyCode::Char(character) => {
                self.value.insert(self.cursor, character);
                self.cursor += character.len_utf8();
                DialogOutcome::Pending
            }
            KeyCode::Backspace => {
                if self.cursor > 0 {
                    let previous = previous_char_boundary(&self.value, self.cursor);
                    self.value.replace_range(previous..self.cursor, "");
                    self.cursor = previous;
                }
                DialogOutcome::Pending
            }
            KeyCode::Delete => {
                if self.cursor < self.value.len() {
                    let next = next_char_boundary(&self.value, self.cursor);
                    self.value.replace_range(self.cursor..next, "");
                }
                DialogOutcome::Pending
            }
            KeyCode::Left => {
                self.cursor = previous_char_boundary(&self.value, self.cursor);
                DialogOutcome::Pending
            }
            KeyCode::Right => {
                self.cursor = next_char_boundary(&self.value, self.cursor);
                DialogOutcome::Pending
            }
            KeyCode::Home => {
                self.cursor = 0;
                DialogOutcome::Pending
            }
            KeyCode::End => {
                self.cursor = self.value.len();
                DialogOutcome::Pending
            }
            _ => DialogOutcome::Pending,
        }
    }
}

struct TerminalSession {
    terminal: PhoneTerminal,
}

impl TerminalSession {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;
        terminal.clear()?;
        Ok(Self { terminal })
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

pub async fn run(cli: &Cli) -> Result<()> {
    let mut terminal = TerminalSession::enter()?;
    let store = ConfigStore::from_environment();
    let catalog = crate::config::builtins()?;
    let mut app = TuiApp::skeleton(cli.serial.clone(), store, Config::default(), catalog);
    app.run(&mut terminal.terminal).await
}

struct TuiApp {
    device: Device,
    device_ready: bool,
    all_apps: Vec<AndroidApp>,
    apps: Vec<AndroidApp>,
    screen: Screen,
    selected_tab: Screen,
    focus: PaneFocus,
    selected_app: usize,
    control_phone_selected: bool,
    selected_action: [usize; 4],
    selected_setting: usize,
    selected_setting_value: usize,
    launcher_pane: LauncherPane,
    app_settings_view: SettingsView,
    app_settings_package: Option<String>,
    pane_transition: Option<PaneTransition>,
    system_ui_warning_visible: bool,
    system_ui_warning_transition: Option<SystemUiWarningTransition>,
    launcher_list_state: ListState,
    management_list_state: ListState,
    settings_list_state: ListState,
    launcher_actions_list_state: ListState,
    management_actions_list_state: ListState,
    settings_values_list_state: ListState,
    power_actions_list_state: ListState,
    power_progress: Option<PowerProgress>,
    record_next: bool,
    system_mode: bool,
    status: String,
    detail: Vec<String>,
    config: Config,
    app_overrides: AppOverrides,
    store: ConfigStore,
    catalog: BuiltinCatalog,
    operation_in_flight: bool,
    device_generation: u64,
    apps_generation: u64,
    operation_generation: u64,
    config_generation: u64,
    app_overrides_generation: u64,
    requested_serial: Option<String>,
}

impl TuiApp {
    fn new(device: Device, store: ConfigStore, config: Config, catalog: BuiltinCatalog) -> Self {
        Self {
            device,
            device_ready: true,
            all_apps: Vec::new(),
            apps: Vec::new(),
            screen: Screen::Launcher,
            selected_tab: Screen::Launcher,
            focus: PaneFocus::Data,
            selected_app: 0,
            control_phone_selected: true,
            selected_action: [0; 4],
            selected_setting: 0,
            selected_setting_value: 0,
            launcher_pane: LauncherPane::Actions,
            app_settings_view: SettingsView::Rows,
            app_settings_package: None,
            pane_transition: None,
            system_ui_warning_visible: false,
            system_ui_warning_transition: None,
            launcher_list_state: ListState::default(),
            management_list_state: ListState::default(),
            settings_list_state: ListState::default(),
            launcher_actions_list_state: ListState::default(),
            management_actions_list_state: ListState::default(),
            settings_values_list_state: ListState::default(),
            power_actions_list_state: ListState::default(),
            power_progress: None,
            record_next: false,
            system_mode: false,
            status: "Ready".to_owned(),
            detail: Vec::new(),
            config,
            app_overrides: AppOverrides::default(),
            store,
            catalog,
            operation_in_flight: false,
            device_generation: 0,
            apps_generation: 0,
            operation_generation: 0,
            config_generation: 0,
            app_overrides_generation: 0,
            requested_serial: None,
        }
    }

    fn skeleton(
        requested_serial: Option<String>,
        store: ConfigStore,
        config: Config,
        catalog: BuiltinCatalog,
    ) -> Self {
        let device = Device {
            serial: requested_serial.unwrap_or_else(|| "pending".to_owned()),
            state: "pending".to_owned(),
            transport: None,
            product: None,
            model: None,
            device: None,
        };
        let mut app = Self::new(device, store, config, catalog);
        app.device_ready = false;
        app.requested_serial = Some(app.device.serial.clone()).filter(|serial| serial != "pending");
        app.status = "Starting…".to_owned();
        app
    }

    async fn apply_event(&mut self, runtime: &mut UiRuntime, event: UiEvent) -> Result<()> {
        match event {
            UiEvent::Config { generation, result } if generation == self.config_generation => {
                match result {
                    Ok(config) => self.config = config,
                    Err(error) => self.status = format!("Config load failed: {error}"),
                }
            }
            UiEvent::Devices { generation, result } if generation == self.device_generation => {
                match result {
                    Ok(devices) => {
                        let selected_index = match self.requested_serial.as_deref() {
                            Some(serial) => devices.iter().position(|d| d.serial == serial),
                            None => (!devices.is_empty()).then_some(0),
                        };
                        if let Some(index) = selected_index {
                            self.device = devices[index].clone();
                            self.device_ready = true;
                            self.apps_generation = runtime.spawn_apps(self.device.clone());
                            self.status = format!("Connected to {}", self.device.display_name());
                        } else {
                            self.device_ready = false;
                            self.device.state = "offline".to_owned();
                            self.all_apps.clear();
                            self.apps.clear();
                            self.status = if let Some(serial) = &self.requested_serial {
                                format!("Selected phone {serial} is not ready")
                            } else {
                                "No ready Android phone is available".to_owned()
                            };
                        }
                    }
                    Err(error) => self.status = format!("ADB discovery failed: {error}"),
                }
            }
            UiEvent::Apps {
                generation,
                serial,
                result,
            } if generation == self.apps_generation => {
                if self.device_ready && serial == self.device.serial {
                    match result {
                        Ok(apps) => {
                            self.all_apps = apps;
                            self.refresh_catalog();
                        }
                        Err(error) => self.status = format!("App refresh failed: {error}"),
                    }
                }
            }
            UiEvent::AppOverrides {
                generation,
                package,
                result: Ok(overrides),
            } if generation == self.app_overrides_generation
                && self.app_settings_package.as_deref() == Some(&package) =>
            {
                self.app_overrides = overrides;
                self.reset_setting_value_selection();
            }
            UiEvent::Operation {
                generation,
                refresh_apps,
                result,
            } if generation == self.operation_generation => {
                self.operation_in_flight = false;
                if refresh_apps && self.device_ready {
                    self.apps_generation = runtime.spawn_apps(self.device.clone());
                }
                match result {
                    Ok(status) => self.status = status,
                    Err(error) => self.status = error,
                }
            }
            UiEvent::PowerOperation { generation, result }
                if generation == self.operation_generation =>
            {
                self.operation_in_flight = false;
                self.power_progress = None;
                self.requested_serial = Some(self.device.serial.clone());
                match result {
                    Ok(outcome) => {
                        if let Some(device) = outcome.device {
                            self.device = device;
                            self.device_ready = true;
                        } else {
                            self.device.state = "offline".to_owned();
                            self.device_ready = false;
                            self.all_apps.clear();
                            self.apps.clear();
                        }
                        self.status = outcome.message;
                    }
                    Err(error) => self.status = error,
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn run(&mut self, terminal: &mut PhoneTerminal) -> Result<()> {
        let mut runtime = UiRuntime::new();
        self.device_generation = runtime.spawn_devices();
        self.config_generation = runtime.spawn_config(self.store.clone());
        let mut events = EventStream::new();
        let mut redraw = tokio::time::interval(Duration::from_millis(100));
        loop {
            self.advance_pane_transition();
            self.sync_system_ui_warning_transition();
            self.advance_system_ui_warning_transition();
            terminal.draw(|frame| self.render(frame))?;
            let poll_duration =
                if self.pane_transition.is_some() || self.system_ui_warning_transition.is_some() {
                    Duration::from_millis(16)
                } else {
                    Duration::from_millis(100)
                };
            let has_jobs = runtime.has_jobs();
            tokio::select! {
                maybe_event = events.next() => {
                    if let Some(Ok(Event::Key(key))) = maybe_event
                        && self.handle_key_async(&mut runtime, terminal, key).await?
                    {
                        return Ok(());
                    }
                }
                maybe_job = runtime.next(), if has_jobs => {
                    if let Some(Ok(event)) = maybe_job {
                        self.apply_event(&mut runtime, event).await?;
                    }
                }
                _ = redraw.tick() => {}
                _ = tokio::time::sleep(poll_duration) => {}
            }
        }
    }

    fn render(&mut self, frame: &mut ratatui::Frame<'_>) {
        frame.render_widget(
            Block::default().style(Style::default().bg(UI_BACKGROUND).fg(UI_FOREGROUND)),
            frame.area(),
        );
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(8),
                Constraint::Length(2),
            ])
            .split(frame.area());
        let mut header = vec![Span::styled(
            format!(
                " ✦ Riley's Phone Manager  •  {} ",
                self.device.display_name()
            ),
            Style::default().fg(UI_ACCENT).add_modifier(Modifier::BOLD),
        )];
        let highlighted_tab = if self.screen == Screen::Settings {
            Screen::Settings
        } else {
            self.selected_tab
        };
        for screen in [
            Screen::Launcher,
            Screen::AppManagement,
            Screen::Power,
            Screen::Settings,
        ] {
            let style = if highlighted_tab == screen {
                Style::default()
                    .fg(Color::Black)
                    .bg(UI_ACCENT)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(UI_FOREGROUND)
            };
            header.push(Span::styled(format!(" {} ", screen.label()), style));
            header.push(Span::raw(" "));
        }
        frame.render_widget(
            Paragraph::new(Line::from(header))
                .style(Style::default().bg(UI_BACKGROUND).fg(UI_FOREGROUND))
                .block(Block::default().borders(Borders::ALL)),
            chunks[0],
        );

        match self.screen {
            Screen::Launcher => {
                let panes = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
                    .split(chunks[1]);
                self.render_app_list(frame, panes[0], "Applications");
                self.render_launcher_right_pane(frame, panes[1]);
            }
            Screen::AppManagement => {
                let panes = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
                    .split(chunks[1]);
                self.render_app_list(frame, panes[0], "Packages");
                self.render_action_area(frame, panes[1]);
            }
            Screen::Power => {
                if self.power_progress.is_some() {
                    self.render_power_progress(frame, chunks[1]);
                } else {
                    self.render_action_list(frame, chunks[1]);
                }
            }
            Screen::Settings => {
                let panes = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
                    .split(chunks[1]);
                self.render_settings(frame, panes[0], panes[1]);
            }
        }
        self.render_footer(frame, chunks[2]);
    }

    fn advance_pane_transition(&mut self) {
        if self
            .pane_transition
            .as_ref()
            .is_some_and(|transition| transition.progress() >= 1.0)
        {
            self.pane_transition = None;
        }
    }

    fn sync_system_ui_warning_transition(&mut self) {
        let visible = self.screen == Screen::Launcher
            && self.launcher_pane == LauncherPane::Actions
            && self
                .selected_app()
                .is_some_and(|app| self.has_system_ui_warning(&app.package));
        if visible == self.system_ui_warning_visible {
            return;
        }

        let from = self.system_ui_warning_progress();
        self.system_ui_warning_visible = visible;
        let to = if visible { 1.0 } else { 0.0 };
        self.system_ui_warning_transition = (from != to).then(|| SystemUiWarningTransition {
            from,
            to,
            started_at: Instant::now(),
        });
    }

    fn advance_system_ui_warning_transition(&mut self) {
        if self
            .system_ui_warning_transition
            .as_ref()
            .is_some_and(|transition| {
                transition.started_at.elapsed() >= SystemUiWarningTransition::DURATION
            })
        {
            self.system_ui_warning_transition = None;
        }
    }

    fn system_ui_warning_progress(&self) -> f32 {
        self.system_ui_warning_transition
            .as_ref()
            .map(SystemUiWarningTransition::progress)
            .unwrap_or(if self.system_ui_warning_visible {
                1.0
            } else {
                0.0
            })
    }

    fn set_launcher_pane(&mut self, pane: LauncherPane) {
        if self.launcher_pane == pane {
            self.pane_transition = None;
            return;
        }
        let from = self.launcher_pane;
        self.launcher_pane = pane;
        self.pane_transition = Some(PaneTransition {
            from,
            to: pane,
            started_at: Instant::now(),
        });
    }

    fn list_block(&self, title: impl Into<String>, focused: bool) -> Block<'static> {
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(if focused { UI_ACCENT } else { UI_MUTED }))
            .title(title.into())
    }

    fn list_highlight(&self, focused: bool) -> Style {
        if focused {
            Style::default().fg(UI_ACCENT).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(UI_MUTED)
        }
    }

    fn render_app_list(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect, title: &str) {
        let (items, selected, item_count) = match self.screen {
            Screen::Launcher => {
                let control_style = if self.device_ready {
                    Style::default().fg(UI_FOREGROUND)
                } else {
                    Style::default().fg(UI_MUTED)
                };
                let mut items = vec![ListItem::new("Control phone").style(control_style)];
                items.extend(self.apps.iter().map(|app| {
                    let marker = if self.is_favorite(&app.package) {
                        "★"
                    } else {
                        " "
                    };
                    ListItem::new(format!("{marker} {:32} {}", app.label, app.package))
                }));
                let selected = Some(if self.control_phone_selected || self.apps.is_empty() {
                    0
                } else {
                    self.selected_app.min(self.apps.len().saturating_sub(1)) + 1
                });
                (items, selected, self.apps.len() + 1)
            }
            Screen::AppManagement => {
                let items = if self.apps.is_empty() {
                    vec![ListItem::new(
                        "No launchable user apps found. Use the action pane to refresh.",
                    )]
                } else {
                    self.apps
                        .iter()
                        .map(|app| {
                            let marker = if self.is_favorite(&app.package) {
                                "★"
                            } else {
                                " "
                            };
                            ListItem::new(format!("{marker} {:32} {}", app.label, app.package))
                        })
                        .collect()
                };
                let selected =
                    (!self.apps.is_empty()).then(|| self.selected_app.min(self.apps.len() - 1));
                (items, selected, self.apps.len())
            }
            Screen::Power => return,
            Screen::Settings => return,
        };
        let focused = self.focus == PaneFocus::Data;
        let list = List::new(items)
            .style(Style::default().fg(UI_FOREGROUND).bg(UI_BACKGROUND))
            .block(self.list_block(format!("{title} • {item_count} items"), focused))
            .highlight_style(self.list_highlight(focused))
            .highlight_symbol("  ◈ ");
        let state = match self.screen {
            Screen::Launcher => {
                self.launcher_list_state.select(selected);
                &mut self.launcher_list_state
            }
            Screen::AppManagement => {
                self.management_list_state.select(selected);
                &mut self.management_list_state
            }
            Screen::Power => return,
            Screen::Settings => return,
        };
        frame.render_stateful_widget(list, area, state);
    }

    fn render_action_list(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let entries = self.action_entries();
        let index = self.screen.index();
        self.selected_action[index] =
            self.selected_action[index].min(entries.len().saturating_sub(1));
        let selected = (!entries.is_empty()).then_some(self.selected_action[index]);
        let focused = self.focus == PaneFocus::Actions;
        let items = entries
            .iter()
            .map(|entry| {
                ListItem::new(entry.label.as_str()).style(if entry.enabled {
                    Style::default().fg(UI_FOREGROUND)
                } else {
                    Style::default().fg(UI_MUTED)
                })
            })
            .collect::<Vec<_>>();
        let warning_slot = self.screen == Screen::Launcher
            && (self.system_ui_warning_visible || self.system_ui_warning_transition.is_some());
        let block = self.list_block("Actions", focused);
        let inner = block.inner(area);
        let show_warning = warning_slot && inner.height > 0;
        frame.render_widget(block, area);

        let list_area = Rect {
            height: inner
                .height
                .saturating_sub(if show_warning { 1 } else { 0 }),
            ..inner
        };
        let list = List::new(items)
            .style(Style::default().fg(UI_FOREGROUND).bg(UI_BACKGROUND))
            .highlight_style(self.list_highlight(focused))
            .highlight_symbol("  ◈ ");
        let state = match self.screen {
            Screen::Launcher => {
                self.launcher_actions_list_state.select(selected);
                &mut self.launcher_actions_list_state
            }
            Screen::AppManagement => {
                self.management_actions_list_state.select(selected);
                &mut self.management_actions_list_state
            }
            Screen::Power => {
                self.power_actions_list_state.select(selected);
                &mut self.power_actions_list_state
            }
            Screen::Settings => return,
        };
        frame.render_stateful_widget(list, list_area, state);

        if show_warning {
            let warning_area = Rect {
                y: inner.y + inner.height.saturating_sub(1),
                height: 1,
                ..inner
            };
            let progress = self.system_ui_warning_progress();
            let offset = (f32::from(inner.width) * (1.0 - progress)).round() as usize;
            let warning_text = format!("{}{}", " ".repeat(offset), SYSTEM_UI_WARNING_TEXT);
            frame.render_widget(
                Paragraph::new(Line::styled(
                    warning_text,
                    Style::default().fg(Color::Yellow),
                ))
                .style(Style::default().bg(UI_BACKGROUND)),
                warning_area,
            );
        }
    }

    fn render_power_progress(&self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let Some(progress) = &self.power_progress else {
            return;
        };
        let action = progress.action;
        let block = Block::default()
            .borders(Borders::ALL)
            .title(format!("Power • {}", self.device.display_name()))
            .style(Style::default().bg(UI_BACKGROUND).fg(UI_FOREGROUND));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let center = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(inner);
        let description = if action.is_normal_reboot() {
            "Waiting for this phone to disconnect and reconnect…"
        } else {
            "Waiting for this phone to leave ADB…"
        };
        frame.render_widget(
            Paragraph::new(Line::styled(
                action.label(),
                Style::default().fg(UI_ACCENT).add_modifier(Modifier::BOLD),
            ))
            .alignment(ratatui::layout::Alignment::Center),
            center[1],
        );
        let rail_width = usize::from(center[2].width.min(24));
        let rail = power_progress_rail(progress.started_at.elapsed(), rail_width);
        frame.render_widget(
            Paragraph::new(Line::styled(rail, Style::default().fg(UI_ACCENT)))
                .alignment(ratatui::layout::Alignment::Center),
            center[2],
        );
        frame.render_widget(
            Paragraph::new(Line::styled(description, Style::default().fg(UI_MUTED)))
                .alignment(ratatui::layout::Alignment::Center)
                .wrap(Wrap { trim: true }),
            center[3],
        );
    }

    fn render_action_area(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        if self.detail.is_empty() {
            self.render_action_list(frame, area);
        } else {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Percentage(60), Constraint::Min(3)])
                .split(area);
            self.render_action_list(frame, chunks[0]);
            frame.render_widget(
                Paragraph::new(self.detail.join("\n"))
                    .block(self.list_block("Details", false))
                    .wrap(Wrap { trim: true }),
                chunks[1],
            );
        }
    }

    fn render_launcher_right_pane(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let Some(transition) = self.pane_transition.clone() else {
            self.render_launcher_pane(frame, area, self.launcher_pane);
            return;
        };

        let progress = transition.progress();
        self.render_launcher_pane(frame, area, transition.from);
        let offset = area.width.saturating_sub(
            (f32::from(area.width) * progress)
                .round()
                .clamp(0.0, f32::from(area.width)) as u16,
        );
        if let Some(incoming) = clipped_right_rect(area, offset) {
            self.render_launcher_pane(frame, incoming, transition.to);
        }
    }

    fn render_launcher_pane(
        &mut self,
        frame: &mut ratatui::Frame<'_>,
        area: Rect,
        pane: LauncherPane,
    ) {
        match pane {
            LauncherPane::Actions => self.render_action_area(frame, area),
            LauncherPane::AppSettings => self.render_app_settings(frame, area),
        }
    }

    fn render_app_settings(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let Some(package) = self.app_settings_package.clone() else {
            self.render_action_area(frame, area);
            return;
        };
        let title = format!("Editing settings • {}", self.app_settings_label(&package));
        match self.app_settings_view {
            SettingsView::Rows => {
                let settings = self.effective_settings();
                let rows = self
                    .setting_rows()
                    .iter()
                    .map(|row| {
                        let mut item = ListItem::new(format!(
                            "{}: {}",
                            row.label(),
                            self.setting_value_label(*row, &settings)
                        ));
                        if self.app_setting_is_custom(*row) {
                            item = item.style(
                                Style::default()
                                    .fg(UI_FOREGROUND)
                                    .add_modifier(Modifier::BOLD),
                            );
                        }
                        item
                    })
                    .collect::<Vec<_>>();
                self.selected_setting = self
                    .selected_setting
                    .min(self.setting_rows().len().saturating_sub(1));
                self.settings_list_state.select(Some(self.selected_setting));
                let list = List::new(rows)
                    .style(Style::default().fg(UI_FOREGROUND).bg(UI_BACKGROUND))
                    .block(self.list_block(title, true))
                    .highlight_style(self.list_highlight(true))
                    .highlight_symbol("  ◈ ");
                frame.render_stateful_widget(list, area, &mut self.settings_list_state);
            }
            SettingsView::Values => {
                let row = self.setting_rows()[self.selected_setting];
                let choices = self.setting_choices(row);
                self.selected_setting_value = self
                    .selected_setting_value
                    .min(choices.len().saturating_sub(1));
                self.settings_values_list_state
                    .select((!choices.is_empty()).then_some(self.selected_setting_value));
                let value_items = choices
                    .iter()
                    .map(|choice| ListItem::new(self.setting_choice_label(choice)))
                    .collect::<Vec<_>>();
                let value_list = List::new(value_items)
                    .style(Style::default().fg(UI_FOREGROUND).bg(UI_BACKGROUND))
                    .block(self.list_block(format!("Edit {} • {}", row.label(), title), true))
                    .highlight_style(self.list_highlight(true))
                    .highlight_symbol("  ◈ ");
                frame.render_stateful_widget(
                    value_list,
                    area,
                    &mut self.settings_values_list_state,
                );
            }
        }
    }

    fn app_settings_label(&self, package: &str) -> String {
        self.apps
            .iter()
            .find(|app| app.package == package)
            .map(|app| app.label.clone())
            .unwrap_or_else(|| package.to_owned())
    }

    fn render_settings(
        &mut self,
        frame: &mut ratatui::Frame<'_>,
        data_area: Rect,
        value_area: Rect,
    ) {
        let settings = self.effective_settings();
        let rows = self
            .setting_rows()
            .iter()
            .map(|row| {
                ListItem::new(format!(
                    "{}: {}",
                    row.label(),
                    self.setting_value_label(*row, &settings)
                ))
            })
            .collect::<Vec<_>>();
        self.selected_setting = self
            .selected_setting
            .min(self.setting_rows().len().saturating_sub(1));
        self.settings_list_state.select(Some(self.selected_setting));
        let data_focused = self.focus == PaneFocus::Data;
        let data_list = List::new(rows)
            .style(Style::default().fg(UI_FOREGROUND).bg(UI_BACKGROUND))
            .block(self.list_block("Settings • choose a field", data_focused))
            .highlight_style(self.list_highlight(data_focused))
            .highlight_symbol("  ◈ ");
        frame.render_stateful_widget(data_list, data_area, &mut self.settings_list_state);

        let row = self.setting_rows()[self.selected_setting];
        let choices = self.setting_choices(row);
        self.selected_setting_value = self
            .selected_setting_value
            .min(choices.len().saturating_sub(1));
        self.settings_values_list_state
            .select((!choices.is_empty()).then_some(self.selected_setting_value));
        let value_items = choices
            .iter()
            .map(|choice| ListItem::new(self.setting_choice_label(choice)))
            .collect::<Vec<_>>();
        let value_focused = self.focus == PaneFocus::Actions;
        let value_list = List::new(value_items)
            .style(Style::default().fg(UI_FOREGROUND).bg(UI_BACKGROUND))
            .block(self.list_block(
                format!("Edit {} • Editing settings", row.label()),
                value_focused,
            ))
            .highlight_style(self.list_highlight(value_focused))
            .highlight_symbol("  ◈ ");
        frame.render_stateful_widget(value_list, value_area, &mut self.settings_values_list_state);
    }

    fn render_footer(&self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Length(1)])
            .split(area);
        frame.render_widget(
            Paragraph::new(Line::styled(
                format!(" {}", self.context_hint()),
                Style::default().fg(UI_ACCENT),
            ))
            .style(Style::default().bg(UI_BACKGROUND).fg(UI_FOREGROUND))
            .wrap(Wrap { trim: true }),
            rows[0],
        );

        frame.render_widget(
            Paragraph::new(Line::styled(
                format!(" {}", self.controls_hint()),
                Style::default().fg(UI_MUTED),
            ))
            .style(Style::default().bg(UI_BACKGROUND).fg(UI_FOREGROUND))
            .wrap(Wrap { trim: true }),
            rows[1],
        );
    }

    fn context_hint(&self) -> String {
        let subject = match self.screen {
            Screen::Launcher if self.control_phone_selected => "Control phone".to_owned(),
            Screen::Launcher | Screen::AppManagement => self
                .selected_app()
                .map(|app| format!("{} ({})", app.label, app.package))
                .unwrap_or_else(|| "No app selected".to_owned()),
            Screen::Power => self
                .power_progress
                .as_ref()
                .map(|progress| progress.action.label().to_owned())
                .unwrap_or_else(|| "Power controls".to_owned()),
            Screen::Settings => format!(
                "Editing settings • {}",
                self.setting_rows()[self.selected_setting.min(self.setting_rows().len() - 1)]
                    .label()
            ),
        };
        let focus = match self.focus {
            PaneFocus::Data => "data pane",
            PaneFocus::Actions => "action pane",
            PaneFocus::Tabs => "tab bar",
        };
        format!("{} • {} • {}", self.status, subject, focus)
    }

    fn controls_hint(&self) -> &'static str {
        if self.power_progress.is_some() {
            return "Ctrl-C exits • the phone request continues";
        }
        if self.screen != Screen::Settings && self.selected_tab == Screen::Settings {
            return "←/→ tabs • Enter open selected tab • Tab panes • ↑/↓ select • Esc cancel • F5 refresh • F6 sync apps";
        }
        if self.screen == Screen::Settings && self.focus == PaneFocus::Tabs {
            return "←/→ tabs • Tab editor • Enter select • Esc quit • F5 refresh • F6 sync apps";
        }
        if self.screen == Screen::Settings {
            return "←/→ inline values • ↑/↓ select • Tab values • Enter edit • Esc back • F5 refresh • F6 sync apps";
        }
        if self.screen == Screen::Power {
            return "↑/↓ select action • Enter confirm • ←/→ tabs • F5 check phone • Esc quit";
        }
        if self.screen == Screen::Launcher
            && self.focus == PaneFocus::Data
            && self.control_phone_selected
        {
            return "Enter control phone • Tab actions • ←/→ tabs • ↑/↓ select • Esc quit • F5 refresh • F6 sync apps";
        }
        if self.screen == Screen::Launcher && self.launcher_pane == LauncherPane::AppSettings {
            return match self.app_settings_view {
                SettingsView::Rows => {
                    "←/→ inline values • ↑/↓ settings • Enter edit • Esc back • F5 refresh • F6 sync apps"
                }
                SettingsView::Values => {
                    "↑/↓ values • Enter apply • Esc settings • F5 refresh • F6 sync apps"
                }
            };
        }
        match self.focus {
            PaneFocus::Data => {
                "Tab actions • ←/→ tabs • ↑/↓ select • Enter open actions • Esc quit • F5 refresh • F6 sync apps"
            }
            PaneFocus::Actions if self.screen == Screen::Settings => {
                "Tab settings • ←/→ inline values • ↑/↓ values • Enter apply • Esc back • F5 refresh • F6 sync apps"
            }
            PaneFocus::Actions => {
                "Tab data • ←/→ tabs • ↑/↓ actions • Enter activate • Esc back • F5 refresh • F6 sync apps"
            }
            PaneFocus::Tabs => {
                "←/→ tabs • Tab editor • Enter select • Esc quit • F5 refresh • F6 sync apps"
            }
        }
    }

    #[cfg(test)]
    fn handle_key(&mut self, _terminal: &mut PhoneTerminal, key: KeyEvent) -> Result<bool> {
        if key.kind != KeyEventKind::Press {
            return Ok(false);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Ok(true);
        }
        if self.operation_in_flight {
            return Ok(false);
        }
        if self.pane_transition.is_some() {
            return Ok(false);
        }
        match key.code {
            KeyCode::Esc => return self.handle_escape(),
            KeyCode::Tab | KeyCode::BackTab => self.toggle_focus(),
            KeyCode::Left | KeyCode::Right => {
                let forward = key.code == KeyCode::Right;
                self.handle_horizontal_state(forward);
            }
            KeyCode::Up => self.move_selection_back(),
            KeyCode::Down => self.move_selection(1),
            KeyCode::Enter => self.activate_state(),
            _ => {}
        }
        Ok(false)
    }

    #[cfg(test)]
    fn handle_horizontal_state(&mut self, forward: bool) {
        if self.screen == Screen::Settings && self.focus == PaneFocus::Data {
            let row = self.setting_rows()[self.selected_setting];
            if row == SettingRow::Audio {
                self.config.settings.scrcpy.audio = !forward;
            }
            return;
        }
        if self.screen == Screen::Settings && self.focus == PaneFocus::Tabs {
            self.screen = if forward {
                self.screen.next()
            } else {
                self.screen.previous()
            };
            self.selected_tab = self.screen;
            self.focus = if self.screen == Screen::Power {
                PaneFocus::Actions
            } else {
                PaneFocus::Data
            };
            return;
        }
        let current_tab =
            if self.screen != Screen::Settings && self.selected_tab == Screen::Settings {
                self.selected_tab
            } else {
                self.screen
            };
        let target_tab = if forward {
            current_tab.next()
        } else {
            current_tab.previous()
        };
        if target_tab == Screen::Settings {
            self.selected_tab = target_tab;
        } else {
            self.screen = target_tab;
            self.selected_tab = target_tab;
            if target_tab == Screen::Power {
                self.focus = PaneFocus::Actions;
            }
        }
    }

    #[cfg(test)]
    fn activate_state(&mut self) {
        if self.screen != Screen::Settings && self.selected_tab == Screen::Settings {
            self.screen = self.selected_tab;
            self.focus = PaneFocus::Data;
            self.reset_setting_value_selection();
            return;
        }
        if self.screen == Screen::Settings {
            match self.focus {
                PaneFocus::Data => self.focus = PaneFocus::Actions,
                PaneFocus::Actions => {
                    let row = self.setting_rows()[self.selected_setting];
                    if row == SettingRow::Audio && self.selected_setting_value == 1 {
                        self.config.settings.scrcpy.audio = false;
                    }
                }
                PaneFocus::Tabs => self.focus = PaneFocus::Data,
            }
            return;
        }
        if self.screen == Screen::Launcher && self.launcher_pane == LauncherPane::AppSettings {
            match self.app_settings_view {
                SettingsView::Rows => self.app_settings_view = SettingsView::Values,
                SettingsView::Values => {}
            }
            return;
        }
        if self.screen == Screen::Launcher && self.focus == PaneFocus::Actions {
            let selected = self.selected_action[Screen::Launcher.index()];
            if self
                .action_entries()
                .get(selected)
                .is_some_and(|entry| entry.action == UiAction::EditAppSettings)
            {
                self.open_app_settings();
                return;
            }
        }
        if self.focus == PaneFocus::Data {
            self.focus = PaneFocus::Actions;
            return;
        }
        if self.screen == Screen::Launcher
            && self.selected_action[Screen::Launcher.index()]
                == self
                    .action_entries()
                    .iter()
                    .position(|entry| entry.action == UiAction::ToggleRecordNext)
                    .unwrap_or(usize::MAX)
        {
            self.record_next = !self.record_next;
        }
    }

    async fn handle_key_async(
        &mut self,
        runtime: &mut UiRuntime,
        terminal: &mut PhoneTerminal,
        key: KeyEvent,
    ) -> Result<bool> {
        if key.kind != KeyEventKind::Press {
            return Ok(false);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Ok(true);
        }
        if self.operation_in_flight {
            return Ok(false);
        }
        if self.pane_transition.is_some() {
            return Ok(false);
        }
        match key.code {
            KeyCode::Esc => return self.handle_escape(),
            KeyCode::Tab | KeyCode::BackTab => self.toggle_focus(),
            KeyCode::Left => self.handle_horizontal(terminal, false).await?,
            KeyCode::Right => self.handle_horizontal(terminal, true).await?,
            KeyCode::F(5) => self.refresh_all(runtime),
            KeyCode::F(6) => self.sync_apps_to_system(runtime),
            KeyCode::Up => self.move_selection_back(),
            KeyCode::Down => self.move_selection(1),
            KeyCode::Enter => {
                self.activate_focused(runtime, terminal).await?;
            }
            _ => {}
        }
        Ok(false)
    }

    fn toggle_focus(&mut self) {
        if self.screen == Screen::Power
            || (self.screen == Screen::Launcher && self.launcher_pane == LauncherPane::AppSettings)
        {
            return;
        }
        self.focus = match self.focus {
            PaneFocus::Data => PaneFocus::Actions,
            PaneFocus::Actions => PaneFocus::Data,
            PaneFocus::Tabs => PaneFocus::Data,
        };
    }

    fn handle_escape(&mut self) -> Result<bool> {
        if self.screen != Screen::Settings && self.selected_tab == Screen::Settings {
            self.selected_tab = self.screen;
            self.status = "Tab selection cancelled".to_owned();
            return Ok(false);
        }
        if self.screen == Screen::Settings {
            self.focus = match self.focus {
                PaneFocus::Actions => PaneFocus::Data,
                PaneFocus::Data => PaneFocus::Tabs,
                PaneFocus::Tabs => return Ok(true),
            };
            return Ok(false);
        }
        if self.screen == Screen::Power {
            return Ok(true);
        }
        if self.screen == Screen::Launcher && self.launcher_pane == LauncherPane::AppSettings {
            match self.app_settings_view {
                SettingsView::Values => {
                    self.app_settings_view = SettingsView::Rows;
                }
                SettingsView::Rows => {
                    self.set_launcher_pane(LauncherPane::Actions);
                    self.focus = PaneFocus::Actions;
                }
            }
            return Ok(false);
        }
        if self.focus == PaneFocus::Actions {
            self.focus = PaneFocus::Data;
            Ok(false)
        } else {
            Ok(true)
        }
    }

    async fn handle_horizontal(
        &mut self,
        terminal: &mut PhoneTerminal,
        forward: bool,
    ) -> Result<()> {
        if self.screen == Screen::Settings {
            if self.focus == PaneFocus::Tabs {
                self.screen = if forward {
                    self.screen.next()
                } else {
                    self.screen.previous()
                };
                self.selected_tab = self.screen;
                self.focus = if self.screen == Screen::Power {
                    PaneFocus::Actions
                } else {
                    PaneFocus::Data
                };
            } else {
                self.cycle_inline_setting(terminal, forward).await?;
            }
            return Ok(());
        }
        if self.screen == Screen::Launcher && self.launcher_pane == LauncherPane::AppSettings {
            self.cycle_inline_setting(terminal, forward).await?;
            return Ok(());
        }
        let current_tab =
            if self.screen != Screen::Settings && self.selected_tab == Screen::Settings {
                self.selected_tab
            } else {
                self.screen
            };
        let target_tab = if forward {
            current_tab.next()
        } else {
            current_tab.previous()
        };
        if target_tab == Screen::Settings {
            self.selected_tab = target_tab;
            self.status = format!("{} selected; press Enter to open", target_tab.label());
        } else {
            self.screen = target_tab;
            self.selected_tab = target_tab;
            if target_tab == Screen::Power {
                self.focus = PaneFocus::Actions;
            }
        }
        Ok(())
    }

    fn action_entries(&self) -> Vec<MenuEntry> {
        if self.screen == Screen::Launcher && self.control_phone_selected {
            return vec![MenuEntry::new(
                "Control phone",
                UiAction::ControlPhone,
                true,
            )];
        }
        let has_app = self.selected_app().is_some();
        let system_ui_warning = self.current_launcher_app_has_system_ui_warning();
        let launch_with_system_ui_label = if system_ui_warning {
            "Launch with system UI *"
        } else {
            "Launch with system UI"
        };
        match self.screen {
            Screen::Launcher => vec![
                MenuEntry::new(
                    "Launch using app setting",
                    UiAction::LaunchVirtualDefault,
                    has_app,
                ),
                MenuEntry::new(
                    "Launch without system UI",
                    UiAction::LaunchVirtualProgram,
                    has_app,
                ),
                MenuEntry::new(
                    launch_with_system_ui_label,
                    UiAction::LaunchVirtualHome,
                    has_app,
                ),
                MenuEntry::new(
                    "Launch on physical phone",
                    UiAction::LaunchPhysical,
                    has_app,
                ),
                MenuEntry::new("Toggle favorite", UiAction::ToggleFavorite, has_app),
                MenuEntry::new("Settings", UiAction::EditAppSettings, has_app),
                MenuEntry::new(
                    format!(
                        "Record next launch: {}",
                        if self.record_next { "On" } else { "Off" }
                    ),
                    UiAction::ToggleRecordNext,
                    true,
                ),
                MenuEntry::new("Refresh apps", UiAction::Refresh, true),
            ],
            Screen::AppManagement => vec![
                MenuEntry::new("Install APK or directory", UiAction::InstallPackage, true),
                MenuEntry::new("Update APK or directory", UiAction::UpdatePackage, true),
                MenuEntry::new(
                    "Uninstall selected package",
                    UiAction::UninstallPackage,
                    has_app,
                ),
                MenuEntry::new(
                    "Clear selected package data",
                    UiAction::ClearPackageData,
                    has_app,
                ),
                MenuEntry::new(
                    "Inspect selected package",
                    UiAction::InspectPackage,
                    has_app,
                ),
                MenuEntry::new("Grant permission", UiAction::GrantPermission, has_app),
                MenuEntry::new("Revoke permission", UiAction::RevokePermission, has_app),
                MenuEntry::new("Check APK or directory", UiAction::CheckApk, true),
                MenuEntry::new(
                    format!(
                        "System package mode: {}",
                        if self.system_mode { "On" } else { "Off" }
                    ),
                    UiAction::ToggleSystemMode,
                    true,
                ),
                MenuEntry::new("Refresh apps", UiAction::Refresh, true),
                MenuEntry::new(
                    "Reset local configuration",
                    UiAction::ResetConfiguration,
                    true,
                ),
            ],
            Screen::Power => {
                let enabled = self.device_ready;
                vec![
                    MenuEntry::new("Restart phone", UiAction::RebootNormal, enabled),
                    MenuEntry::new("Restart to recovery", UiAction::RebootRecovery, enabled),
                    MenuEntry::new("Restart to bootloader", UiAction::RebootBootloader, enabled),
                    MenuEntry::new("Shut down phone", UiAction::ShutdownPhone, enabled),
                ]
            }
            Screen::Settings => Vec::new(),
        }
    }

    async fn activate_focused(
        &mut self,
        runtime: &mut UiRuntime,
        terminal: &mut PhoneTerminal,
    ) -> Result<bool> {
        if self.screen != Screen::Settings && self.selected_tab == Screen::Settings {
            self.screen = self.selected_tab;
            self.focus = PaneFocus::Data;
            self.reset_setting_value_selection();
            self.status = "Editing global settings".to_owned();
            return Ok(false);
        }
        if self.screen == Screen::Settings {
            match self.focus {
                PaneFocus::Data => {
                    self.focus = PaneFocus::Actions;
                    self.reset_setting_value_selection();
                }
                PaneFocus::Actions => self.activate_setting_value(terminal).await?,
                PaneFocus::Tabs => self.focus = PaneFocus::Data,
            }
            return Ok(false);
        }
        if self.screen == Screen::Power && self.focus != PaneFocus::Tabs {
            if let Some(entry) = self
                .action_entries()
                .get(self.selected_action[Screen::Power.index()])
                .cloned()
            {
                if entry.enabled {
                    self.activate_ui_action(runtime, terminal, entry.action)
                        .await?;
                } else {
                    self.status =
                        "No ready Android phone is available; press F5 to check again".to_owned();
                }
            }
            return Ok(false);
        }
        if self.screen == Screen::Launcher && self.launcher_pane == LauncherPane::AppSettings {
            match self.app_settings_view {
                SettingsView::Rows => {
                    self.app_settings_view = SettingsView::Values;
                    self.reset_setting_value_selection();
                }
                SettingsView::Values => self.activate_setting_value(terminal).await?,
            }
            return Ok(false);
        }
        if self.focus == PaneFocus::Data {
            if self.screen == Screen::Launcher && self.control_phone_selected {
                self.queue_phone_control(runtime);
            } else {
                self.focus = PaneFocus::Actions;
            }
            return Ok(false);
        }
        if let Some(entry) = self
            .action_entries()
            .get(self.selected_action[self.screen.index()])
            .cloned()
        {
            if entry.enabled {
                self.activate_ui_action(runtime, terminal, entry.action)
                    .await?;
            } else {
                self.status = match self.screen {
                    Screen::AppManagement => "Select a package first".to_owned(),
                    Screen::Launcher => "Select an app first".to_owned(),
                    Screen::Power => "Select a power action".to_owned(),
                    Screen::Settings => "Select a setting first".to_owned(),
                };
            }
        }
        Ok(false)
    }

    async fn activate_setting_value(&mut self, terminal: &mut PhoneTerminal) -> Result<()> {
        let row = self.setting_rows()[self.selected_setting];
        let choices = self.setting_choices(row);
        if let Some(choice) = choices.get(self.selected_setting_value).cloned() {
            self.apply_setting_choice(row, choice, terminal).await?;
        }
        Ok(())
    }

    async fn activate_ui_action(
        &mut self,
        runtime: &mut UiRuntime,
        terminal: &mut PhoneTerminal,
        action: UiAction,
    ) -> Result<()> {
        match action {
            UiAction::ControlPhone => self.queue_phone_control(runtime),
            UiAction::LaunchVirtualDefault => self.queue_selected_launch(runtime, false, None),
            UiAction::LaunchVirtualProgram => {
                self.queue_selected_launch(runtime, false, Some(LaunchMode::StartAsProgram))
            }
            UiAction::LaunchVirtualHome => {
                self.queue_selected_launch(runtime, false, Some(LaunchMode::StartOnHome))
            }
            UiAction::LaunchPhysical => self.queue_selected_launch(runtime, true, None),
            UiAction::ToggleFavorite => self.toggle_favorite().await?,
            UiAction::ToggleRecordNext => {
                self.record_next = !self.record_next;
                self.status = format!("Record next launch: {}", self.record_next);
            }
            UiAction::InstallPackage => self.install(runtime, terminal, false).await?,
            UiAction::UpdatePackage => self.install(runtime, terminal, true).await?,
            UiAction::UninstallPackage => self.uninstall(runtime, terminal).await?,
            UiAction::ClearPackageData => self.clear_data(runtime, terminal).await?,
            UiAction::InspectPackage => self.inspect_package(runtime).await,
            UiAction::GrantPermission => self.change_permission(runtime, terminal, true).await?,
            UiAction::RevokePermission => self.change_permission(runtime, terminal, false).await?,
            UiAction::CheckApk => self.check_apk(runtime, terminal).await?,
            UiAction::ToggleSystemMode => {
                self.system_mode = !self.system_mode;
                self.status = format!("System package mode: {}", self.system_mode);
                self.refresh_catalog();
            }
            UiAction::EditAppSettings => {
                self.open_app_settings();
                if let Some(package) = self.app_settings_package.clone() {
                    self.app_overrides_generation =
                        runtime.spawn_app_overrides(self.store.clone(), package);
                }
            }
            UiAction::Refresh => self.refresh_all(runtime),
            UiAction::ResetConfiguration => self.reset_config(runtime, terminal).await?,
            UiAction::RebootNormal => {
                self.request_power_action(runtime, terminal, PowerAction::RebootNormal)
                    .await?
            }
            UiAction::RebootRecovery => {
                self.request_power_action(runtime, terminal, PowerAction::RebootRecovery)
                    .await?
            }
            UiAction::RebootBootloader => {
                self.request_power_action(runtime, terminal, PowerAction::RebootBootloader)
                    .await?
            }
            UiAction::ShutdownPhone => {
                self.request_power_action(runtime, terminal, PowerAction::Shutdown)
                    .await?
            }
        }
        Ok(())
    }

    fn move_selection(&mut self, amount: usize) {
        match (self.screen, self.focus) {
            (Screen::Launcher, PaneFocus::Data) => {
                let index = if self.control_phone_selected {
                    0
                } else {
                    self.selected_app + 1
                };
                let next = advance_index(index, self.apps.len() + 1, amount);
                self.control_phone_selected = next == 0;
                if next > 0 {
                    self.selected_app = next - 1;
                }
            }
            (Screen::AppManagement, PaneFocus::Data) => {
                self.selected_app = advance_index(self.selected_app, self.apps.len(), amount);
            }
            (Screen::Power, PaneFocus::Data) => {
                let index = Screen::Power.index();
                self.selected_action[index] = advance_index(
                    self.selected_action[index],
                    self.action_entries().len(),
                    amount,
                );
            }
            (Screen::Settings, PaneFocus::Data) => {
                self.selected_setting =
                    advance_index(self.selected_setting, self.setting_rows().len(), amount);
                self.reset_setting_value_selection();
            }
            (Screen::Settings, PaneFocus::Actions) => {
                let row = self.setting_rows()[self.selected_setting];
                self.selected_setting_value = advance_index(
                    self.selected_setting_value,
                    self.setting_choices(row).len(),
                    amount,
                );
            }
            (Screen::Settings, PaneFocus::Tabs) => {}
            (_, PaneFocus::Tabs) => {}
            (Screen::Launcher, PaneFocus::Actions)
                if self.launcher_pane == LauncherPane::AppSettings =>
            {
                match self.app_settings_view {
                    SettingsView::Rows => {
                        self.selected_setting =
                            advance_index(self.selected_setting, self.setting_rows().len(), amount);
                        self.reset_setting_value_selection();
                    }
                    SettingsView::Values => {
                        let row = self.setting_rows()[self.selected_setting];
                        self.selected_setting_value = advance_index(
                            self.selected_setting_value,
                            self.setting_choices(row).len(),
                            amount,
                        );
                    }
                }
            }
            (_, PaneFocus::Actions) => {
                let index = self.screen.index();
                self.selected_action[index] = advance_index(
                    self.selected_action[index],
                    self.action_entries().len(),
                    amount,
                );
            }
        }
    }

    fn move_selection_back(&mut self) {
        match (self.screen, self.focus) {
            (Screen::Launcher, PaneFocus::Data) => {
                let index = if self.control_phone_selected {
                    0
                } else {
                    self.selected_app + 1
                };
                let previous = previous_index(index, self.apps.len() + 1);
                self.control_phone_selected = previous == 0;
                if previous > 0 {
                    self.selected_app = previous - 1;
                }
            }
            (Screen::AppManagement, PaneFocus::Data) => {
                self.selected_app = previous_index(self.selected_app, self.apps.len());
            }
            (Screen::Power, PaneFocus::Data) => {
                let index = Screen::Power.index();
                self.selected_action[index] =
                    previous_index(self.selected_action[index], self.action_entries().len());
            }
            (Screen::Settings, PaneFocus::Data) => {
                self.selected_setting =
                    previous_index(self.selected_setting, self.setting_rows().len());
                self.reset_setting_value_selection();
            }
            (Screen::Settings, PaneFocus::Actions) => {
                let row = self.setting_rows()[self.selected_setting];
                self.selected_setting_value =
                    previous_index(self.selected_setting_value, self.setting_choices(row).len());
            }
            (Screen::Settings, PaneFocus::Tabs) => {}
            (_, PaneFocus::Tabs) => {}
            (Screen::Launcher, PaneFocus::Actions)
                if self.launcher_pane == LauncherPane::AppSettings =>
            {
                match self.app_settings_view {
                    SettingsView::Rows => {
                        self.selected_setting =
                            previous_index(self.selected_setting, self.setting_rows().len());
                        self.reset_setting_value_selection();
                    }
                    SettingsView::Values => {
                        let row = self.setting_rows()[self.selected_setting];
                        self.selected_setting_value = previous_index(
                            self.selected_setting_value,
                            self.setting_choices(row).len(),
                        );
                    }
                }
            }
            (_, PaneFocus::Actions) => {
                let index = self.screen.index();
                self.selected_action[index] =
                    previous_index(self.selected_action[index], self.action_entries().len());
            }
        }
    }

    fn refresh_all(&mut self, runtime: &mut UiRuntime) {
        if self.screen == Screen::Power || !self.device_ready {
            if self.requested_serial.is_none() && self.device.serial != "pending" {
                self.requested_serial = Some(self.device.serial.clone());
            }
            self.device_generation = runtime.spawn_devices();
            self.status = "Checking the selected phone".to_owned();
        } else {
            self.apps_generation = runtime.spawn_apps(self.device.clone());
            self.status = "Refreshing apps".to_owned();
        }
    }

    fn refresh_catalog(&mut self) {
        let selected_package = self
            .apps
            .get(self.selected_app)
            .map(|app| app.package.clone());
        let builtin_labels = self
            .catalog
            .apps
            .iter()
            .flat_map(|builtin| {
                builtin
                    .package_candidates
                    .iter()
                    .map(move |package| (package, &builtin.label))
            })
            .collect::<std::collections::HashMap<_, _>>();
        let mut apps = self
            .all_apps
            .iter()
            .filter(|app| {
                !app.system
                    || self.system_mode
                    || self.config.show_system_apps
                    || builtin_labels.contains_key(&app.package)
            })
            .cloned()
            .collect::<Vec<_>>();
        for app in &mut apps {
            if let Some(label) = builtin_labels.get(&app.package) {
                app.label = (*label).clone();
            }
        }
        apps.sort_by_key(|app| {
            (
                !self.is_favorite(&app.package),
                app.label.to_ascii_lowercase(),
            )
        });
        let fallback = self.selected_app.min(apps.len().saturating_sub(1));
        self.selected_app = selected_package
            .and_then(|package| apps.iter().position(|app| app.package == package))
            .unwrap_or(fallback);
        self.apps = apps;
        self.status = format!("Loaded {} launchable apps", self.apps.len());
    }

    fn is_favorite(&self, package: &str) -> bool {
        self.config
            .favorites
            .iter()
            .any(|favorite| favorite == package)
    }

    fn has_system_ui_warning(&self, package: &str) -> bool {
        self.catalog.apps.iter().any(|builtin| {
            builtin.system_ui_warning
                && builtin
                    .package_candidates
                    .iter()
                    .any(|candidate| candidate == package)
        })
    }

    fn current_launcher_app_has_system_ui_warning(&self) -> bool {
        if self.screen != Screen::Launcher {
            return false;
        }
        match self.settings_target() {
            SettingsTarget::Global => self
                .selected_app()
                .is_some_and(|app| self.has_system_ui_warning(&app.package)),
            SettingsTarget::App(package) => self.has_system_ui_warning(&package),
        }
    }

    fn launch_mode_value_label(&self, value: LaunchMode) -> String {
        let mut label = launch_mode_label(value);
        if value == LaunchMode::StartOnHome
            && let SettingsTarget::App(package) = self.settings_target()
            && self.has_system_ui_warning(&package)
        {
            label.push_str(" *");
        }
        label
    }

    fn selected_app(&self) -> Option<&AndroidApp> {
        if self.screen == Screen::Launcher && self.control_phone_selected {
            return None;
        }
        self.apps.get(self.selected_app)
    }

    fn open_app_settings(&mut self) {
        let Some(app) = self.selected_app().cloned() else {
            self.status = "No app is selected".to_owned();
            return;
        };
        self.app_settings_package = Some(app.package.clone());
        self.app_settings_view = SettingsView::Rows;
        self.selected_setting = 0;
        self.reset_setting_value_selection();
        self.set_launcher_pane(LauncherPane::AppSettings);
        self.focus = PaneFocus::Actions;
        self.status = format!("Editing settings for {}", app.label);
    }

    fn queue_phone_control(&mut self, runtime: &mut UiRuntime) {
        if !self.device_ready {
            self.status = "No ready Android phone is available".to_owned();
            return;
        }
        let device = self.device.clone();
        let config = self.config.clone();
        let overrides = LaunchOverrides::default();
        self.operation_generation = runtime.spawn_operation_without_app_refresh(async move {
            launch::start_mirror_detached(&device, &config, &overrides)
                .await
                .map(|_| "Phone control is ready".to_owned())
                .map_err(|error| error.to_string())
        });
        self.operation_in_flight = true;
        self.status = "Starting phone control…".to_owned();
    }

    async fn request_power_action(
        &mut self,
        runtime: &mut UiRuntime,
        terminal: &mut PhoneTerminal,
        action: PowerAction,
    ) -> Result<()> {
        if !self.device_ready {
            self.status = "No ready Android phone is available; press F5 to check again".to_owned();
            return Ok(());
        }
        let device = self.device.clone();
        let prompt = format!(
            "{} on {}? This may interrupt current activity.",
            action.label(),
            device.display_name()
        );
        if !confirm_power_action(terminal, &prompt).await? {
            self.status = format!("{} cancelled", action.label());
            return Ok(());
        }

        self.requested_serial = Some(device.serial.clone());
        self.power_progress = Some(PowerProgress {
            action,
            started_at: Instant::now(),
        });
        self.operation_generation =
            runtime.spawn_power_operation(async move { run_power_operation(device, action).await });
        self.operation_in_flight = true;
        self.focus = PaneFocus::Actions;
        self.status = format!("Sending {} request…", action.label().to_lowercase());
        Ok(())
    }

    fn sync_apps_to_system(&mut self, runtime: &mut UiRuntime) {
        if !self.device_ready {
            self.status = "No ready Android phone is available".to_owned();
            return;
        }
        let device = self.device.clone();
        self.operation_generation = runtime.spawn_operation_without_app_refresh(async move {
            crate::desktop_sync::sync_device(device)
                .await
                .map(|()| "Apps synced".to_owned())
                .map_err(|error| error.to_string())
        });
        self.operation_in_flight = true;
        self.status = "Syncing apps under Applications…".to_owned();
    }

    fn queue_selected_launch(
        &mut self,
        runtime: &mut UiRuntime,
        physical: bool,
        launch_mode: Option<LaunchMode>,
    ) {
        let Some(app) = self.selected_app().cloned() else {
            self.status = "No app is selected".to_owned();
            return;
        };
        let device = self.device.clone();
        let store = self.store.clone();
        let config = self.config.clone();
        let catalog = self.catalog.clone();
        let query = app.package;
        let record = self.record_next;
        let overrides = LaunchOverrides::default();
        self.operation_generation = runtime.spawn_operation(async move {
            launch::launch_app(
                &device,
                launch::AppLaunchOptions {
                    config_store: &store,
                    config: &config,
                    catalog: &catalog,
                    query: &query,
                    physical,
                    launch_mode,
                    cli_overrides: &overrides,
                    record,
                },
            )
            .await
            .map(|label| format!("Started {label}"))
            .map_err(|error| error.to_string())
        });
        self.record_next = false;
        self.operation_in_flight = true;
        self.status = "Starting app…".to_owned();
    }

    async fn toggle_favorite(&mut self) -> Result<()> {
        let Some(app) = self.selected_app().cloned() else {
            self.status = "No app is selected".to_owned();
            return Ok(());
        };
        if let Some(index) = self
            .config
            .favorites
            .iter()
            .position(|item| item == &app.package)
        {
            self.config.favorites.remove(index);
            self.status = format!("Removed {} from favorites", app.label);
        } else {
            self.config.favorites.push(app.package.clone());
            self.status = format!("Added {} to favorites", app.label);
        }
        self.store.save(&self.config).await?;
        self.refresh_catalog();
        Ok(())
    }

    async fn install(
        &mut self,
        _runtime: &mut UiRuntime,
        terminal: &mut PhoneTerminal,
        update: bool,
    ) -> Result<()> {
        let Some(path) = prompt_line(
            terminal,
            if update {
                "APK/directory to update: "
            } else {
                "APK/directory to install: "
            },
        )
        .await?
        else {
            return Ok(());
        };
        let prepared = package::prepare_install(std::path::Path::new(&path)).await?;
        self.detail = metadata_lines(&prepared.packages);
        for metadata in &prepared.packages {
            if package::is_system_package(&self.device, &metadata.package).await?
                && !self.system_mode
            {
                self.status = format!(
                    "{} is a system package; enable system mode with y before changing it",
                    metadata.package
                );
                return Ok(());
            }
        }
        if !confirm(terminal, "Scan passed. Install this package set?").await? {
            self.status = "Install cancelled".to_owned();
            return Ok(());
        }
        for package in prepared
            .packages
            .iter()
            .map(|metadata| metadata.package.as_str())
            .collect::<std::collections::BTreeSet<_>>()
        {
            process::stop_for_package(package).await?;
        }
        let report = package::install_prepared(&self.device, prepared).await?;
        self.status = format!("{} succeeded", if update { "Update" } else { "Install" });
        self.detail.push(report.output);
        self.refresh_catalog();
        Ok(())
    }

    async fn uninstall(
        &mut self,
        _runtime: &mut UiRuntime,
        terminal: &mut PhoneTerminal,
    ) -> Result<()> {
        let Some(app) = self.selected_app().cloned() else {
            self.status = "Select a package first".to_owned();
            return Ok(());
        };
        if app.system && !self.system_mode {
            self.status = "Enable system mode with y before changing this package".to_owned();
            return Ok(());
        }
        if !confirm(terminal, &format!("Uninstall {}?", app.package)).await? {
            self.status = "Uninstall cancelled".to_owned();
            return Ok(());
        }
        process::stop_for_package(&app.package).await?;
        let output = package::uninstall(&self.device, &app.package).await?;
        self.status = format!("Uninstalled {}", app.package);
        self.detail = vec![output];
        self.refresh_catalog();
        Ok(())
    }

    async fn clear_data(
        &mut self,
        _runtime: &mut UiRuntime,
        terminal: &mut PhoneTerminal,
    ) -> Result<()> {
        let Some(app) = self.selected_app().cloned() else {
            self.status = "Select a package first".to_owned();
            return Ok(());
        };
        if app.system && !self.system_mode {
            self.status = "Enable system mode with y before changing this package".to_owned();
            return Ok(());
        }
        if !confirm(terminal, &format!("Clear data for {}?", app.package)).await? {
            self.status = "Clear-data cancelled".to_owned();
            return Ok(());
        }
        process::stop_for_package(&app.package).await?;
        let output = package::clear_data(&self.device, &app.package).await?;
        self.status = format!("Cleared data for {}", app.package);
        self.detail = vec![output];
        Ok(())
    }

    async fn inspect_package(&mut self, _runtime: &mut UiRuntime) {
        let Some(app) = self.selected_app().cloned() else {
            self.status = "Select a package first".to_owned();
            return;
        };
        match package::inspect_package(&self.device, &app.package).await {
            Ok(info) => {
                self.detail = package_info_lines(&info);
                self.status = "Package Summary?".to_owned();
            }
            Err(error) => self.status = format!("Package inspection failed: {error}"),
        }
    }

    async fn change_permission(
        &mut self,
        _runtime: &mut UiRuntime,
        terminal: &mut PhoneTerminal,
        grant: bool,
    ) -> Result<()> {
        let Some(app) = self.selected_app().cloned() else {
            self.status = "Select a package first".to_owned();
            return Ok(());
        };
        if app.system && !self.system_mode {
            self.status = "Enable system mode with y before changing this package".to_owned();
            return Ok(());
        }
        let Some(permission) = prompt_line(terminal, "Permission name: ").await? else {
            return Ok(());
        };
        if !confirm(
            terminal,
            &format!(
                "{} {} {}?",
                if grant { "Grant" } else { "Revoke" },
                permission,
                app.package
            ),
        )
        .await?
        {
            self.status = "Permission change cancelled".to_owned();
            return Ok(());
        }
        process::stop_for_package(&app.package).await?;
        let output = if grant {
            package::grant(&self.device, &app.package, &permission).await?
        } else {
            package::revoke(&self.device, &app.package, &permission).await?
        };
        self.status = format!(
            "Permission {} succeeded",
            if grant { "grant" } else { "revoke" }
        );
        self.detail = vec![output];
        Ok(())
    }

    async fn check_apk(
        &mut self,
        _runtime: &mut UiRuntime,
        terminal: &mut PhoneTerminal,
    ) -> Result<()> {
        let Some(path) = prompt_line(terminal, "APK/directory to check: ").await? else {
            return Ok(());
        };
        let (staged, metadata, _clamav) = package::scan_input(std::path::Path::new(&path)).await?;
        staged.cleanup().await?;
        self.detail = metadata_lines(&metadata);
        self.status = "APK check passed • Summary?".to_owned();
        Ok(())
    }

    async fn reset_config(
        &mut self,
        _runtime: &mut UiRuntime,
        terminal: &mut PhoneTerminal,
    ) -> Result<()> {
        if !confirm(terminal, "Reset all local phone configuration?").await? {
            self.status = "Reset cancelled".to_owned();
            return Ok(());
        }
        self.store.reset_all().await?;
        self.config = Config::default();
        self.app_settings_package = None;
        self.set_launcher_pane(LauncherPane::Actions);
        self.status = "Local configuration reset to embedded defaults".to_owned();
        self.refresh_catalog();
        Ok(())
    }

    fn settings_target(&self) -> SettingsTarget {
        if self.screen == Screen::Launcher
            && self.launcher_pane == LauncherPane::AppSettings
            && let Some(package) = &self.app_settings_package
        {
            return SettingsTarget::App(package.clone());
        }
        SettingsTarget::Global
    }

    fn app_settings_overrides(&self) -> Option<(String, AppOverrides)> {
        let SettingsTarget::App(package) = self.settings_target() else {
            return None;
        };
        Some((package, self.app_overrides.clone()))
    }

    fn app_setting_has_value_override(&self, row: SettingRow) -> bool {
        let Some((_package, overrides)) = self.app_settings_overrides() else {
            return false;
        };
        match row {
            SettingRow::LaunchMode => overrides.launch_mode.is_some(),
            SettingRow::OverResolution => overrides.display.overres.is_some(),
            SettingRow::OversizedDpi => overrides.display.oversize.is_some(),
            SettingRow::Dpi => overrides.display.dpi.is_some(),
            SettingRow::StayAwake => overrides.scrcpy.stay_awake.is_some(),
            SettingRow::ShowTouches => overrides.scrcpy.show_touches.is_some(),
            SettingRow::Audio => {
                overrides.scrcpy.audio.is_some()
                    || overrides.scrcpy.audio_source.is_some()
                    || overrides.scrcpy.require_audio.is_some()
            }
            SettingRow::Fullscreen => overrides.scrcpy.fullscreen.is_some(),
            SettingRow::AlwaysOnTop => overrides.scrcpy.always_on_top.is_some(),
            SettingRow::HostNice => overrides.scrcpy.host_nice_increment.is_some(),
            SettingRow::KeyboardInput => overrides.scrcpy.keyboard.is_some(),
            SettingRow::MouseInput => overrides.scrcpy.mouse.is_some(),
            SettingRow::GamepadInput => overrides.scrcpy.gamepad.is_some(),
            SettingRow::MaxFps => overrides.scrcpy.max_fps.is_some(),
            SettingRow::VideoBitrate => {
                overrides.scrcpy.video_bitrate.is_some() || overrides.scrcpy.video_bitrate_default
            }
            SettingRow::MaxCaptureSize => overrides.scrcpy.max_size.is_some(),
            SettingRow::VideoCodec => overrides.scrcpy.video_codec.is_some(),
            SettingRow::WindowSize => {
                overrides.scrcpy.virtual_display_size_default
                    || overrides.display.width.is_some()
                    || overrides.display.height.is_some()
                    || overrides.scrcpy.window_width.is_some()
                    || overrides.scrcpy.window_height.is_some()
            }
            SettingRow::ScreenOff => overrides.scrcpy.turn_screen_off.is_some(),
            SettingRow::ScreenOffTimeout => overrides.scrcpy.screen_off_timeout.is_some(),
            SettingRow::ClipboardSync => overrides.scrcpy.clipboard_sync.is_some(),
            SettingRow::RecordingFormat => overrides.scrcpy.recording_format.is_some(),
        }
    }

    fn app_setting_is_custom(&self, row: SettingRow) -> bool {
        self.app_settings_overrides()
            .is_some_and(|(_package, overrides)| {
                overrides.use_global.contains(&row.app_setting_key())
                    || self.app_setting_has_value_override(row)
            })
    }

    fn app_setting_has_app_default(&self, row: SettingRow) -> bool {
        let SettingsTarget::App(package) = self.settings_target() else {
            return false;
        };
        self.catalog
            .app_settings
            .get(&package)
            .is_some_and(|defaults| defaults.has_setting(row.app_setting_key()))
    }

    fn setting_value_label(&self, row: SettingRow, settings: &Settings) -> String {
        match row {
            SettingRow::LaunchMode => self.launch_mode_value_label(settings.launch_mode),
            SettingRow::OverResolution => on_off(settings.display.overres),
            SettingRow::OversizedDpi => on_off(settings.display.oversize),
            SettingRow::Dpi => format!("{} DPI", settings.display.dpi),
            SettingRow::StayAwake => on_off(settings.scrcpy.stay_awake),
            SettingRow::ShowTouches => on_off(settings.scrcpy.show_touches),
            SettingRow::Audio => on_off(settings.scrcpy.audio),
            SettingRow::Fullscreen => on_off(settings.scrcpy.fullscreen),
            SettingRow::AlwaysOnTop => on_off(settings.scrcpy.always_on_top),
            SettingRow::HostNice => format!("+{}", settings.scrcpy.host_nice_increment),
            SettingRow::KeyboardInput => settings.scrcpy.keyboard.clone(),
            SettingRow::MouseInput => settings.scrcpy.mouse.clone(),
            SettingRow::GamepadInput => settings.scrcpy.gamepad.clone(),
            SettingRow::MaxFps => settings
                .scrcpy
                .max_fps
                .map(|fps| format!("{fps} FPS"))
                .unwrap_or_else(|| "scrcpy default".to_owned()),
            SettingRow::VideoBitrate => settings
                .scrcpy
                .video_bitrate
                .as_deref()
                .map(video_bitrate_label)
                .unwrap_or_else(|| "scrcpy default".to_owned()),
            SettingRow::MaxCaptureSize => settings
                .scrcpy
                .max_size
                .map(|size| size.to_string())
                .unwrap_or_else(|| "unlimited".to_owned()),
            SettingRow::VideoCodec => settings
                .scrcpy
                .video_codec
                .clone()
                .unwrap_or_else(|| "h264".to_owned()),
            SettingRow::WindowSize => self.display_size_value_label(settings),
            SettingRow::ScreenOff => on_off(settings.scrcpy.turn_screen_off),
            SettingRow::ScreenOffTimeout => settings
                .scrcpy
                .screen_off_timeout
                .map(|timeout| format!("{timeout}s"))
                .unwrap_or_else(|| "default".to_owned()),
            SettingRow::ClipboardSync => on_off(settings.scrcpy.clipboard_sync),
            SettingRow::RecordingFormat => settings.scrcpy.recording_format.clone(),
        }
    }

    fn display_size_value_label(&self, settings: &Settings) -> String {
        if self.display_size_default_selected() {
            return "Default".to_owned();
        }

        let display_size = (settings.display.width, settings.display.height);
        if display_size == (DEFAULT_DISPLAY_WIDTH, DEFAULT_DISPLAY_HEIGHT)
            && settings.scrcpy.window_width.is_none()
            && settings.scrcpy.window_height.is_none()
        {
            return "Default".to_owned();
        }

        match (settings.scrcpy.window_width, settings.scrcpy.window_height) {
            (Some(width), Some(height)) if (width, height) == display_size => {
                if DISPLAY_SIZE_PRESETS.contains(&display_size) {
                    display_size_label(width, height)
                } else {
                    format!("Custom {width}×{height}")
                }
            }
            (None, None) => {
                format!(
                    "{} (window auto)",
                    display_size_label(display_size.0, display_size.1)
                )
            }
            (window_width, window_height) => format!(
                "Display {}×{}, window {}",
                display_size.0,
                display_size.1,
                optional_size_label(window_width, window_height)
            ),
        }
    }

    fn display_size_choice_index(&self, settings: &Settings) -> usize {
        if matches!(self.settings_target(), SettingsTarget::App(_))
            && self.app_overrides.scrcpy.virtual_display_size_default
        {
            return 0;
        }

        let size = (settings.display.width, settings.display.height);
        if size == (DEFAULT_DISPLAY_WIDTH, DEFAULT_DISPLAY_HEIGHT)
            && settings.scrcpy.window_width.is_none()
            && settings.scrcpy.window_height.is_none()
        {
            return 0;
        }

        if settings.scrcpy.window_width == Some(size.0)
            && settings.scrcpy.window_height == Some(size.1)
            && let Some(index) = DISPLAY_SIZE_PRESETS
                .iter()
                .position(|preset| *preset == size)
        {
            return index + 1;
        }

        DISPLAY_SIZE_PRESETS.len() + 1
    }

    fn display_size_default_selected(&self) -> bool {
        matches!(self.settings_target(), SettingsTarget::App(_))
            && self.app_overrides.scrcpy.virtual_display_size_default
    }

    fn setting_choices(&self, row: SettingRow) -> Vec<SettingChoice> {
        let mut choices = match row {
            SettingRow::LaunchMode => vec![
                SettingChoice::LaunchMode(LaunchMode::StartAsProgram),
                SettingChoice::LaunchMode(LaunchMode::StartOnHome),
            ],
            SettingRow::OverResolution
            | SettingRow::OversizedDpi
            | SettingRow::StayAwake
            | SettingRow::ShowTouches
            | SettingRow::Audio
            | SettingRow::Fullscreen
            | SettingRow::AlwaysOnTop
            | SettingRow::ScreenOff
            | SettingRow::ClipboardSync => {
                vec![SettingChoice::Boolean(true), SettingChoice::Boolean(false)]
            }
            SettingRow::KeyboardInput | SettingRow::MouseInput => {
                enum_choices(&["sdk", "uhid", "aoa", "disabled"])
            }
            SettingRow::GamepadInput => enum_choices(&["disabled", "uhid", "aoa"]),
            SettingRow::HostNice => HOST_NICE_PRESETS
                .into_iter()
                .map(SettingChoice::HostNice)
                .collect(),
            SettingRow::MaxFps => {
                let mut fps_choices = FPS_PRESETS
                    .into_iter()
                    .map(|fps| SettingChoice::Fps(Some(fps)))
                    .collect::<Vec<_>>();
                let current_fps = self.effective_settings().scrcpy.max_fps;
                let custom_value = match current_fps {
                    Some(fps) => !FPS_PRESETS.contains(&fps),
                    None => matches!(self.settings_target(), SettingsTarget::Global),
                };
                if custom_value {
                    fps_choices.push(SettingChoice::Fps(current_fps));
                }
                fps_choices
            }
            SettingRow::VideoBitrate => std::iter::once(None)
                .chain(
                    VIDEO_BITRATE_PRESETS
                        .iter()
                        .map(|value| Some((*value).to_owned())),
                )
                .map(SettingChoice::VideoBitrate)
                .collect(),
            SettingRow::Dpi => {
                let mut choices = DPI_PRESETS
                    .iter()
                    .copied()
                    .map(SettingChoice::Dpi)
                    .collect::<Vec<_>>();
                let current_dpi = self.effective_settings().display.dpi;
                if !DPI_PRESETS.contains(&current_dpi) {
                    choices.push(SettingChoice::Dpi(current_dpi));
                }
                choices
            }
            SettingRow::WindowSize => std::iter::once(SettingChoice::DisplaySizeDefault)
                .chain(
                    DISPLAY_SIZE_PRESETS
                        .iter()
                        .map(|(width, height)| SettingChoice::DisplaySize(*width, *height)),
                )
                .chain(std::iter::once(SettingChoice::CustomDisplaySize))
                .collect(),
            SettingRow::RecordingFormat => enum_choices(&["mp4", "mkv"]),
            SettingRow::MaxCaptureSize | SettingRow::VideoCodec | SettingRow::ScreenOffTimeout => {
                vec![SettingChoice::Edit]
            }
        };
        if matches!(self.settings_target(), SettingsTarget::App(_)) {
            choices.insert(0, SettingChoice::UseGlobal);
            if self.app_setting_has_app_default(row) {
                choices.insert(1, SettingChoice::UseAppDefault);
            }
        }
        choices
    }

    fn setting_choice_label(&self, choice: &SettingChoice) -> String {
        match choice {
            SettingChoice::UseGlobal => "Use global".to_owned(),
            SettingChoice::UseAppDefault => "Use app default".to_owned(),
            SettingChoice::LaunchMode(value) => self.launch_mode_value_label(*value),
            SettingChoice::Boolean(value) => on_off(*value),
            SettingChoice::Dpi(value) => format!("{value} DPI"),
            SettingChoice::Enum(value) => value.clone(),
            SettingChoice::Fps(Some(value)) => format!("{value} FPS"),
            SettingChoice::Fps(None) => "scrcpy default".to_owned(),
            SettingChoice::HostNice(value) => format!("+{value}"),
            SettingChoice::VideoBitrate(value) => value
                .as_deref()
                .map(video_bitrate_label)
                .unwrap_or_else(|| "scrcpy default".to_owned()),
            SettingChoice::DisplaySizeDefault => "Default".to_owned(),
            SettingChoice::DisplaySize(width, height) => display_size_label(*width, *height),
            SettingChoice::CustomDisplaySize => "Custom size…".to_owned(),
            SettingChoice::Edit => "Edit value…".to_owned(),
        }
    }

    fn current_setting_choice_index(&self, row: SettingRow) -> usize {
        let settings = self.effective_settings();
        let index = match row {
            SettingRow::LaunchMode => launch_mode_choice_index(settings.launch_mode),
            SettingRow::OverResolution => bool_choice_index(settings.display.overres),
            SettingRow::OversizedDpi => bool_choice_index(settings.display.oversize),
            SettingRow::Dpi => self
                .setting_choices(row)
                .iter()
                .position(|choice| *choice == SettingChoice::Dpi(settings.display.dpi))
                .unwrap_or(0),
            SettingRow::StayAwake => bool_choice_index(settings.scrcpy.stay_awake),
            SettingRow::ShowTouches => bool_choice_index(settings.scrcpy.show_touches),
            SettingRow::Audio => bool_choice_index(settings.scrcpy.audio),
            SettingRow::Fullscreen => bool_choice_index(settings.scrcpy.fullscreen),
            SettingRow::AlwaysOnTop => bool_choice_index(settings.scrcpy.always_on_top),
            SettingRow::HostNice => self
                .setting_choices(row)
                .iter()
                .position(|choice| {
                    *choice == SettingChoice::HostNice(settings.scrcpy.host_nice_increment)
                })
                .unwrap_or(0),
            SettingRow::ScreenOff => bool_choice_index(settings.scrcpy.turn_screen_off),
            SettingRow::ClipboardSync => bool_choice_index(settings.scrcpy.clipboard_sync),
            SettingRow::KeyboardInput => choice_index(
                &settings.scrcpy.keyboard,
                &["sdk", "uhid", "aoa", "disabled"],
            ),
            SettingRow::MouseInput => {
                choice_index(&settings.scrcpy.mouse, &["sdk", "uhid", "aoa", "disabled"])
            }
            SettingRow::GamepadInput => {
                choice_index(&settings.scrcpy.gamepad, &["disabled", "uhid", "aoa"])
            }
            SettingRow::MaxFps => self
                .setting_choices(row)
                .iter()
                .position(|choice| *choice == SettingChoice::Fps(settings.scrcpy.max_fps))
                .unwrap_or(0),
            SettingRow::VideoBitrate => self
                .setting_choices(row)
                .iter()
                .position(|choice| {
                    *choice == SettingChoice::VideoBitrate(settings.scrcpy.video_bitrate.clone())
                })
                .unwrap_or(0),
            SettingRow::RecordingFormat => {
                choice_index(&settings.scrcpy.recording_format, &["mp4", "mkv"])
            }
            SettingRow::WindowSize => self.display_size_choice_index(&settings),
            SettingRow::MaxCaptureSize | SettingRow::VideoCodec | SettingRow::ScreenOffTimeout => 0,
        };
        if matches!(self.settings_target(), SettingsTarget::App(_)) {
            let key = row.app_setting_key();
            if self.app_overrides.use_global.contains(&key) {
                0
            } else if !self.app_setting_has_value_override(row) {
                if self.app_setting_has_app_default(row) {
                    1
                } else {
                    0
                }
            } else if matches!(
                row,
                SettingRow::MaxFps
                    | SettingRow::HostNice
                    | SettingRow::VideoBitrate
                    | SettingRow::Dpi
            ) {
                index
            } else {
                index
                    + 1
                    + if self.app_setting_has_app_default(row) {
                        1
                    } else {
                        0
                    }
            }
        } else {
            index
        }
    }

    fn reset_setting_value_selection(&mut self) {
        let row = self.setting_rows()[self.selected_setting];
        self.selected_setting_value = self.current_setting_choice_index(row);
    }

    async fn apply_setting_choice(
        &mut self,
        row: SettingRow,
        choice: SettingChoice,
        terminal: &mut PhoneTerminal,
    ) -> Result<()> {
        match choice {
            SettingChoice::UseGlobal => self.set_app_setting_fallback(row, true).await?,
            SettingChoice::UseAppDefault => self.set_app_setting_fallback(row, false).await?,
            SettingChoice::LaunchMode(value) => {
                self.update_setting(row, |settings| settings.launch_mode = value)
                    .await?
            }
            SettingChoice::Boolean(value) => match row {
                SettingRow::OverResolution => {
                    self.update_setting(row, |settings| settings.display.overres = value)
                        .await?
                }
                SettingRow::OversizedDpi => {
                    self.update_setting(row, |settings| settings.display.oversize = value)
                        .await?
                }
                SettingRow::StayAwake => {
                    self.update_setting(row, |settings| settings.scrcpy.stay_awake = value)
                        .await?
                }
                SettingRow::ShowTouches => {
                    self.update_setting(row, |settings| settings.scrcpy.show_touches = value)
                        .await?
                }
                SettingRow::Audio => {
                    self.update_setting(row, |settings| settings.scrcpy.audio = value)
                        .await?
                }
                SettingRow::Fullscreen => {
                    self.update_setting(row, |settings| settings.scrcpy.fullscreen = value)
                        .await?
                }
                SettingRow::AlwaysOnTop => {
                    self.update_setting(row, |settings| settings.scrcpy.always_on_top = value)
                        .await?
                }
                SettingRow::ScreenOff => {
                    self.update_setting(row, |settings| settings.scrcpy.turn_screen_off = value)
                        .await?
                }
                SettingRow::ClipboardSync => {
                    self.update_setting(row, |settings| settings.scrcpy.clipboard_sync = value)
                        .await?
                }
                _ => self.status = "This setting does not accept an on/off value".to_owned(),
            },
            SettingChoice::Dpi(value) => match row {
                SettingRow::Dpi => {
                    self.update_setting(row, |settings| settings.display.dpi = value)
                        .await?
                }
                _ => self.status = "This setting does not accept a DPI value".to_owned(),
            },
            SettingChoice::Enum(value) => match row {
                SettingRow::KeyboardInput => {
                    self.update_setting(row, |settings| settings.scrcpy.keyboard = value)
                        .await?
                }
                SettingRow::MouseInput => {
                    self.update_setting(row, |settings| settings.scrcpy.mouse = value)
                        .await?
                }
                SettingRow::GamepadInput => {
                    self.update_setting(row, |settings| settings.scrcpy.gamepad = value)
                        .await?
                }
                SettingRow::RecordingFormat => {
                    self.update_setting(row, |settings| settings.scrcpy.recording_format = value)
                        .await?
                }
                _ => self.status = "This setting does not accept a named value".to_owned(),
            },
            SettingChoice::Fps(value) => match row {
                SettingRow::MaxFps => {
                    self.update_setting(row, |settings| settings.scrcpy.max_fps = value)
                        .await?
                }
                _ => self.status = "This setting does not accept an FPS value".to_owned(),
            },
            SettingChoice::HostNice(value) => match row {
                SettingRow::HostNice => {
                    self.update_setting(row, |settings| settings.scrcpy.host_nice_increment = value)
                        .await?
                }
                _ => self.status = "This setting does not accept a nice value".to_owned(),
            },
            SettingChoice::VideoBitrate(value) => match row {
                SettingRow::VideoBitrate => self.update_video_bitrate(value).await?,
                _ => self.status = "This setting does not accept a bitrate".to_owned(),
            },
            SettingChoice::DisplaySizeDefault => match row {
                SettingRow::WindowSize => {
                    self.update_setting(row, |settings| {
                        settings.display.width = DEFAULT_DISPLAY_WIDTH;
                        settings.display.height = DEFAULT_DISPLAY_HEIGHT;
                        settings.scrcpy.window_width = None;
                        settings.scrcpy.window_height = None;
                    })
                    .await?
                }
                _ => self.status = "This setting does not accept a display size".to_owned(),
            },
            SettingChoice::DisplaySize(width, height) => match row {
                SettingRow::WindowSize => {
                    self.update_setting(row, |settings| {
                        settings.display.width = width;
                        settings.display.height = height;
                        settings.scrcpy.window_width = Some(width);
                        settings.scrcpy.window_height = Some(height);
                    })
                    .await?
                }
                _ => self.status = "This setting does not accept a display size".to_owned(),
            },
            SettingChoice::CustomDisplaySize => match row {
                SettingRow::WindowSize => self.prompt_window_size(terminal).await?,
                _ => self.status = "This setting does not accept a custom display size".to_owned(),
            },
            SettingChoice::Edit => match row {
                SettingRow::MaxCaptureSize => self.prompt_max_size(terminal).await?,
                SettingRow::VideoCodec => self.prompt_codec(terminal).await?,
                SettingRow::ScreenOffTimeout => self.prompt_screen_timeout(terminal).await?,
                _ => self.status = "This setting is selected directly".to_owned(),
            },
        }
        Ok(())
    }

    async fn cycle_inline_setting(
        &mut self,
        terminal: &mut PhoneTerminal,
        forward: bool,
    ) -> Result<()> {
        let row = self.setting_rows()[self.selected_setting];
        let choices = self.setting_choices(row);
        let current_index = self.current_setting_choice_index(row);
        let (choices, current_index) = if row == SettingRow::WindowSize {
            let custom_size_selected =
                choices.get(current_index) == Some(&SettingChoice::CustomDisplaySize);
            let choices = choices
                .into_iter()
                .filter(|choice| *choice != SettingChoice::CustomDisplaySize)
                .collect::<Vec<_>>();
            let current_index = if custom_size_selected {
                if forward { choices.len() - 1 } else { 0 }
            } else {
                current_index
            };
            (choices, current_index)
        } else {
            if choices.len() <= 1 || choices.contains(&SettingChoice::Edit) {
                return Ok(());
            }
            (choices, current_index)
        };

        if choices.len() <= 1 {
            return Ok(());
        }
        let next = if forward {
            advance_index(current_index, choices.len(), 1)
        } else {
            previous_index(current_index, choices.len())
        };
        self.selected_setting_value = next;
        if let Some(choice) = choices.get(next).cloned() {
            self.apply_setting_choice(row, choice, terminal).await?;
        }
        Ok(())
    }

    fn effective_settings(&self) -> Settings {
        match self.settings_target() {
            SettingsTarget::Global => self.config.settings.clone(),
            SettingsTarget::App(package) => self
                .config
                .settings
                .with_app_settings(self.catalog.app_settings.get(&package), &self.app_overrides),
        }
    }

    fn setting_rows(&self) -> Vec<SettingRow> {
        let mut rows = SettingRow::all().to_vec();
        if self.effective_settings().display.oversize
            && let Some(index) = rows.iter().position(|row| *row == SettingRow::OversizedDpi)
        {
            rows.insert(index + 1, SettingRow::Dpi);
        }
        rows
    }

    fn write_app_override(
        overrides: &mut crate::config::AppOverrides,
        row: SettingRow,
        settings: &Settings,
    ) {
        overrides.use_global.remove(&row.app_setting_key());
        match row {
            SettingRow::LaunchMode => overrides.launch_mode = Some(settings.launch_mode),
            SettingRow::OverResolution => {
                overrides.display.overres = Some(settings.display.overres)
            }
            SettingRow::OversizedDpi => {
                overrides.display.oversize = Some(settings.display.oversize)
            }
            SettingRow::Dpi => overrides.display.dpi = Some(settings.display.dpi),
            SettingRow::StayAwake => overrides.scrcpy.stay_awake = Some(settings.scrcpy.stay_awake),
            SettingRow::ShowTouches => {
                overrides.scrcpy.show_touches = Some(settings.scrcpy.show_touches)
            }
            SettingRow::Audio => overrides.scrcpy.audio = Some(settings.scrcpy.audio),
            SettingRow::Fullscreen => {
                overrides.scrcpy.fullscreen = Some(settings.scrcpy.fullscreen)
            }
            SettingRow::AlwaysOnTop => {
                overrides.scrcpy.always_on_top = Some(settings.scrcpy.always_on_top)
            }
            SettingRow::HostNice => {
                overrides.scrcpy.host_nice_increment = Some(settings.scrcpy.host_nice_increment)
            }
            SettingRow::KeyboardInput => {
                overrides.scrcpy.keyboard = Some(settings.scrcpy.keyboard.clone())
            }
            SettingRow::MouseInput => overrides.scrcpy.mouse = Some(settings.scrcpy.mouse.clone()),
            SettingRow::GamepadInput => {
                overrides.scrcpy.gamepad = Some(settings.scrcpy.gamepad.clone())
            }
            SettingRow::MaxFps => overrides.scrcpy.max_fps = settings.scrcpy.max_fps,
            SettingRow::VideoBitrate => {
                overrides.scrcpy.video_bitrate = settings.scrcpy.video_bitrate.clone();
                overrides.scrcpy.video_bitrate_default = settings.scrcpy.video_bitrate.is_none();
            }
            SettingRow::MaxCaptureSize => overrides.scrcpy.max_size = settings.scrcpy.max_size,
            SettingRow::VideoCodec => {
                overrides.scrcpy.video_codec = settings.scrcpy.video_codec.clone()
            }
            SettingRow::WindowSize => {
                overrides.display.width = Some(settings.display.width);
                overrides.display.height = Some(settings.display.height);
                overrides.scrcpy.window_width = settings.scrcpy.window_width;
                overrides.scrcpy.window_height = settings.scrcpy.window_height;
                overrides.scrcpy.virtual_display_size_default = settings.display.width
                    == DEFAULT_DISPLAY_WIDTH
                    && settings.display.height == DEFAULT_DISPLAY_HEIGHT
                    && settings.scrcpy.window_width.is_none()
                    && settings.scrcpy.window_height.is_none();
            }
            SettingRow::ScreenOff => {
                overrides.scrcpy.turn_screen_off = Some(settings.scrcpy.turn_screen_off)
            }
            SettingRow::ScreenOffTimeout => {
                overrides.scrcpy.screen_off_timeout = settings.scrcpy.screen_off_timeout
            }
            SettingRow::ClipboardSync => {
                overrides.scrcpy.clipboard_sync = Some(settings.scrcpy.clipboard_sync)
            }
            SettingRow::RecordingFormat => {
                overrides.scrcpy.recording_format = Some(settings.scrcpy.recording_format.clone())
            }
        }
    }

    async fn set_app_setting_fallback(&mut self, row: SettingRow, use_global: bool) -> Result<()> {
        let Some((package, mut overrides)) = self.app_settings_overrides() else {
            self.status = "App setting defaults are only available for app settings".to_owned();
            return Ok(());
        };
        match row {
            SettingRow::LaunchMode => overrides.launch_mode = None,
            SettingRow::OverResolution => overrides.display.overres = None,
            SettingRow::OversizedDpi => overrides.display.oversize = None,
            SettingRow::Dpi => overrides.display.dpi = None,
            SettingRow::StayAwake => overrides.scrcpy.stay_awake = None,
            SettingRow::ShowTouches => overrides.scrcpy.show_touches = None,
            SettingRow::Audio => {
                overrides.scrcpy.audio = None;
                overrides.scrcpy.audio_source = None;
                overrides.scrcpy.require_audio = None;
            }
            SettingRow::Fullscreen => overrides.scrcpy.fullscreen = None,
            SettingRow::AlwaysOnTop => overrides.scrcpy.always_on_top = None,
            SettingRow::HostNice => overrides.scrcpy.host_nice_increment = None,
            SettingRow::KeyboardInput => overrides.scrcpy.keyboard = None,
            SettingRow::MouseInput => overrides.scrcpy.mouse = None,
            SettingRow::GamepadInput => overrides.scrcpy.gamepad = None,
            SettingRow::MaxFps => overrides.scrcpy.max_fps = None,
            SettingRow::VideoBitrate => {
                overrides.scrcpy.video_bitrate = None;
                overrides.scrcpy.video_bitrate_default = false;
            }
            SettingRow::MaxCaptureSize => overrides.scrcpy.max_size = None,
            SettingRow::VideoCodec => overrides.scrcpy.video_codec = None,
            SettingRow::WindowSize => {
                overrides.display.width = None;
                overrides.display.height = None;
                overrides.scrcpy.window_width = None;
                overrides.scrcpy.window_height = None;
                overrides.scrcpy.virtual_display_size_default = false;
            }
            SettingRow::ScreenOff => overrides.scrcpy.turn_screen_off = None,
            SettingRow::ScreenOffTimeout => overrides.scrcpy.screen_off_timeout = None,
            SettingRow::ClipboardSync => overrides.scrcpy.clipboard_sync = None,
            SettingRow::RecordingFormat => overrides.scrcpy.recording_format = None,
        }
        let key = row.app_setting_key();
        if use_global && self.app_setting_has_app_default(row) {
            overrides.use_global.insert(key);
        } else {
            overrides.use_global.remove(&key);
        }
        self.store.save_app(&package, &overrides).await?;
        self.app_overrides = overrides;
        self.status = if use_global {
            "Using global setting".to_owned()
        } else {
            "Using app default".to_owned()
        };
        self.reset_setting_value_selection();
        Ok(())
    }

    async fn update_setting(
        &mut self,
        row: SettingRow,
        update: impl FnOnce(&mut Settings),
    ) -> Result<()> {
        match self.settings_target() {
            SettingsTarget::Global => {
                update(&mut self.config.settings);
                self.store.save(&self.config).await?;
            }
            SettingsTarget::App(package) => {
                let mut overrides = self.app_overrides.clone();
                let mut effective = self
                    .config
                    .settings
                    .with_app_settings(self.catalog.app_settings.get(&package), &overrides);
                update(&mut effective);
                Self::write_app_override(&mut overrides, row, &effective);
                self.store.save_app(&package, &overrides).await?;
                self.app_overrides = overrides;
            }
        }
        self.status = "Setting saved".to_owned();
        self.selected_setting_value = self.current_setting_choice_index(row);
        Ok(())
    }

    async fn update_video_bitrate(&mut self, value: Option<String>) -> Result<()> {
        match self.settings_target() {
            SettingsTarget::Global => {
                self.config.settings.scrcpy.video_bitrate = value;
                self.store.save(&self.config).await?;
            }
            SettingsTarget::App(package) => {
                let mut overrides = self.app_overrides.clone();
                overrides
                    .use_global
                    .remove(&SettingRow::VideoBitrate.app_setting_key());
                overrides.scrcpy.video_bitrate_default = value.is_none();
                overrides.scrcpy.video_bitrate = value;
                self.store.save_app(&package, &overrides).await?;
                self.app_overrides = overrides;
            }
        }
        self.status = "Setting saved".to_owned();
        self.selected_setting_value = self.current_setting_choice_index(SettingRow::VideoBitrate);
        Ok(())
    }

    async fn prompt_max_size(&mut self, terminal: &mut PhoneTerminal) -> Result<()> {
        let Some(value) = prompt_line(terminal, "Max capture size, blank for unlimited: ").await?
        else {
            return Ok(());
        };
        let parsed = if value.is_empty() {
            None
        } else {
            value.parse::<u32>().ok()
        };
        self.update_setting(SettingRow::MaxCaptureSize, |settings| {
            settings.scrcpy.max_size = parsed
        })
        .await
    }

    async fn prompt_codec(&mut self, terminal: &mut PhoneTerminal) -> Result<()> {
        let Some(value) = prompt_line(terminal, "Video codec, blank for h264 default: ").await?
        else {
            return Ok(());
        };
        self.update_setting(SettingRow::VideoCodec, |settings| {
            settings.scrcpy.video_codec = (!value.is_empty()).then_some(value)
        })
        .await
    }

    async fn prompt_window_size(&mut self, terminal: &mut PhoneTerminal) -> Result<()> {
        let Some(value) = prompt_line(
            terminal,
            "Virtual display size WIDTHxHEIGHT, blank for Default: ",
        )
        .await?
        else {
            return Ok(());
        };
        let value = value.trim();
        if value.is_empty() {
            return self
                .update_setting(SettingRow::WindowSize, |settings| {
                    settings.display.width = DEFAULT_DISPLAY_WIDTH;
                    settings.display.height = DEFAULT_DISPLAY_HEIGHT;
                    settings.scrcpy.window_width = None;
                    settings.scrcpy.window_height = None;
                })
                .await;
        }

        let Some((width, height)) = value.split_once('x') else {
            self.status = "Enter a size like 1280x720".to_owned();
            return Ok(());
        };
        let parsed = width
            .trim()
            .parse::<u32>()
            .ok()
            .zip(height.trim().parse::<u32>().ok());
        let Some((width, height)) = parsed.filter(|(width, height)| *width > 0 && *height > 0)
        else {
            self.status = "Enter positive dimensions like 1280x720".to_owned();
            return Ok(());
        };

        self.update_setting(SettingRow::WindowSize, |settings| {
            settings.display.width = width;
            settings.display.height = height;
            settings.scrcpy.window_width = Some(width);
            settings.scrcpy.window_height = Some(height);
        })
        .await
    }

    async fn prompt_screen_timeout(&mut self, terminal: &mut PhoneTerminal) -> Result<()> {
        let Some(value) =
            prompt_line(terminal, "Screen-off timeout seconds, blank for default: ").await?
        else {
            return Ok(());
        };
        let parsed = if value.is_empty() {
            None
        } else {
            value.parse::<u64>().ok()
        };
        self.update_setting(SettingRow::ScreenOffTimeout, |settings| {
            settings.scrcpy.screen_off_timeout = parsed
        })
        .await
    }
}

const NORMAL_REBOOT_TIMEOUT: Duration = Duration::from_secs(180);
const POWER_DISCONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const POWER_POLL_INTERVAL: Duration = Duration::from_secs(2);

async fn run_power_operation(
    device: Device,
    action: PowerAction,
) -> std::result::Result<PowerOperationOutcome, String> {
    if let Some(mode) = action.reboot_mode() {
        crate::device::reboot(&device, mode)
            .await
            .map_err(|error| error.to_string())?;
    } else {
        crate::device::shutdown(&device)
            .await
            .map_err(|error| error.to_string())?;
    }

    let timeout = if action.is_normal_reboot() {
        NORMAL_REBOOT_TIMEOUT
    } else {
        POWER_DISCONNECT_TIMEOUT
    };
    let deadline = Instant::now() + timeout;
    let mut disconnected = false;
    let mut last_ready_device = Some(device.clone());

    loop {
        if let Ok(Ok(devices)) =
            tokio::time::timeout(Duration::from_secs(5), crate::device::list_devices()).await
        {
            match devices
                .into_iter()
                .find(|candidate| candidate.serial == device.serial)
            {
                Some(candidate) if candidate.is_ready() => {
                    last_ready_device = Some(candidate);
                    if action.is_normal_reboot() && disconnected {
                        return Ok(PowerOperationOutcome {
                            device: last_ready_device,
                            message: format!(
                                "{} disconnected and reconnected to ADB",
                                device.display_name()
                            ),
                        });
                    }
                }
                Some(_) | None => {
                    disconnected = true;
                    last_ready_device = None;
                    if !action.is_normal_reboot() {
                        return Ok(PowerOperationOutcome {
                            device: None,
                            message: format!(
                                "ADB disconnected after the {} request; the destination or power state is not verified",
                                action.label().to_lowercase()
                            ),
                        });
                    }
                }
            }
        }

        let now = Instant::now();
        if now >= deadline {
            let message = if action.is_normal_reboot() {
                if disconnected {
                    format!(
                        "Restart was accepted, but {} did not reconnect to ADB within 180 seconds",
                        device.display_name()
                    )
                } else {
                    format!(
                        "Restart was accepted, but ADB never showed {} disconnect; completion is unconfirmed",
                        device.display_name()
                    )
                }
            } else {
                format!(
                    "{} was accepted, but ADB did not report a disconnect within 30 seconds",
                    action.label()
                )
            };
            return Ok(PowerOperationOutcome {
                device: last_ready_device,
                message,
            });
        }
        tokio::time::sleep(POWER_POLL_INTERVAL.min(deadline - now)).await;
    }
}

fn power_progress_rail(elapsed: Duration, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let marker = if width == 1 {
        0
    } else {
        let half_cycle_ms = 800_u128;
        let phase = elapsed.as_millis() % (half_cycle_ms * 2);
        let distance = if phase <= half_cycle_ms {
            phase
        } else {
            half_cycle_ms * 2 - phase
        };
        (distance * (width - 1) as u128 / half_cycle_ms) as usize
    };
    (0..width)
        .map(|index| if index == marker { '◆' } else { '─' })
        .collect()
}

fn advance_index(index: usize, length: usize, amount: usize) -> usize {
    if length == 0 {
        return 0;
    }
    let steps = amount % length;
    if index >= length - steps {
        index - (length - steps)
    } else {
        index + steps
    }
}

fn display_size_label(width: u32, height: u32) -> String {
    let orientation = if width > height {
        "Landscape"
    } else if width < height {
        "Portrait"
    } else {
        "Square"
    };
    format!("{width}×{height} ({orientation})")
}

fn optional_size_label(width: Option<u32>, height: Option<u32>) -> String {
    match (width, height) {
        (Some(width), Some(height)) => format!("{width}×{height}"),
        (Some(width), None) => format!("{width}×auto"),
        (None, Some(height)) => format!("auto×{height}"),
        (None, None) => "auto".to_owned(),
    }
}

fn previous_index(index: usize, length: usize) -> usize {
    if length == 0 {
        0
    } else if index == 0 {
        length - 1
    } else {
        index - 1
    }
}

fn clipped_right_rect(area: Rect, offset: u16) -> Option<Rect> {
    let right = area.x.saturating_add(area.width);
    let x = area.x.saturating_add(offset);
    (x < right).then(|| Rect::new(x, area.y, right - x, area.height))
}

fn previous_char_boundary(value: &str, cursor: usize) -> usize {
    value[..cursor]
        .char_indices()
        .next_back()
        .map(|(index, _)| index)
        .unwrap_or(0)
}

fn next_char_boundary(value: &str, cursor: usize) -> usize {
    value[cursor..]
        .chars()
        .next()
        .map(|character| cursor + character.len_utf8())
        .unwrap_or(value.len())
}

fn on_off(value: bool) -> String {
    if value {
        "On".to_owned()
    } else {
        "Off".to_owned()
    }
}

fn launch_mode_label(value: LaunchMode) -> String {
    match value {
        LaunchMode::StartAsProgram => "Launch without system UI".to_owned(),
        LaunchMode::StartOnHome => "Launch with system UI".to_owned(),
    }
}

fn launch_mode_choice_index(value: LaunchMode) -> usize {
    match value {
        LaunchMode::StartAsProgram => 0,
        LaunchMode::StartOnHome => 1,
    }
}

fn bool_choice_index(value: bool) -> usize {
    if value { 0 } else { 1 }
}

fn enum_choices(values: &[&str]) -> Vec<SettingChoice> {
    values
        .iter()
        .map(|value| SettingChoice::Enum((*value).to_owned()))
        .collect()
}

fn video_bitrate_label(value: &str) -> String {
    match value {
        "2M" => "2 Mbps".to_owned(),
        "4M" => "4 Mbps".to_owned(),
        "8M" => "8 Mbps".to_owned(),
        "16M" => "16 Mbps".to_owned(),
        custom => custom.to_owned(),
    }
}

fn choice_index(current: &str, values: &[&str]) -> usize {
    values
        .iter()
        .position(|value| *value == current)
        .unwrap_or(0)
}

async fn prompt_line(terminal: &mut PhoneTerminal, prompt: &str) -> Result<Option<String>> {
    let mut state = InputDialogState::new("");
    let mut events = EventStream::new();
    loop {
        terminal.draw(|frame| {
            let area = frame.area();
            frame.render_widget(Clear, area);
            let block = Block::default().borders(Borders::ALL).title("Enter value");
            let inner = block.inner(area);
            frame.render_widget(block, area);

            let mut value = state.value().to_owned();
            value.insert(state.cursor, '▌');
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(prompt, Style::default().fg(UI_ACCENT)),
                    Span::raw(value),
                ]))
                .wrap(Wrap { trim: true }),
                inner,
            );
        })?;
        if let Some(Ok(Event::Key(key))) = events.next().await {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                return Ok(None);
            }
            match state.handle(key.code) {
                DialogOutcome::Accepted => return Ok(Some(state.value().trim().to_owned())),
                DialogOutcome::Cancelled => return Ok(None),
                DialogOutcome::Pending => {}
            }
        }
    }
}

async fn confirm(terminal: &mut PhoneTerminal, prompt: &str) -> Result<bool> {
    confirm_with_default(terminal, prompt, false).await
}

async fn confirm_power_action(terminal: &mut PhoneTerminal, prompt: &str) -> Result<bool> {
    confirm_with_default(terminal, prompt, true).await
}

async fn confirm_with_default(
    terminal: &mut PhoneTerminal,
    prompt: &str,
    default_yes: bool,
) -> Result<bool> {
    let mut state = ConfirmDialogState::with_default_yes(default_yes);
    let mut events = EventStream::new();
    loop {
        terminal.draw(|frame| {
            let area = frame.area();
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(3),
                    Constraint::Length(4),
                    Constraint::Min(2),
                ])
                .split(area);
            frame.render_widget(Clear, area);
            frame.render_widget(
                Paragraph::new(prompt)
                    .block(Block::default().borders(Borders::ALL).title("Confirm"))
                    .wrap(Wrap { trim: true }),
                chunks[0],
            );
            let mut options = ListState::default();
            options.select(Some(state.selected));
            frame.render_stateful_widget(
                List::new([ListItem::new("Yes"), ListItem::new("No")])
                    .block(Block::default().borders(Borders::ALL).title("Choose"))
                    .highlight_style(Style::default().fg(UI_ACCENT).add_modifier(Modifier::BOLD))
                    .highlight_symbol("▶ "),
                chunks[1],
                &mut options,
            );
            frame.render_widget(
                Paragraph::new(vec![
                    Line::styled(
                        " ↑/↓ select • Enter confirm",
                        Style::default().fg(UI_ACCENT),
                    ),
                    Line::styled(" Esc cancel • Ctrl-C quit", Style::default().fg(UI_MUTED)),
                ]),
                chunks[2],
            );
        })?;
        if let Some(Ok(Event::Key(key))) = events.next().await {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                return Ok(false);
            }
            match key.code {
                KeyCode::Esc => return Ok(false),
                KeyCode::Up => state.move_up(),
                KeyCode::Down => state.move_down(),
                KeyCode::Enter => return Ok(state.activate() == DialogOutcome::Accepted),
                _ => {}
            }
        }
    }
}

fn metadata_lines(metadata: &[crate::scan::ApkMetadata]) -> Vec<String> {
    let mut lines = Vec::new();
    for apk in metadata {
        lines.push(apk.path.to_string());
        lines.push(format!("  package: {}", apk.package));
        lines.push(format!("  sha256: {}", apk.sha256));
        lines.push(format!("  signer: {}", apk.signer));
        lines.push(format!("  permissions: {}", apk.permissions.len()));
    }
    lines
}

fn package_info_lines(info: &package::PackageInfo) -> Vec<String> {
    vec![
        format!("package: {}", info.package),
        format!(
            "version: {}",
            info.version_name.as_deref().unwrap_or("unknown")
        ),
        format!(
            "version code: {}",
            info.version_code.as_deref().unwrap_or("unknown")
        ),
        format!("permissions: {}", info.permissions.len()),
        info.permissions.join(", "),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app() -> TuiApp {
        static NEXT_STORE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let store_index = NEXT_STORE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let store_root = std::env::temp_dir().join(format!(
            "phone-ui-test-config-{}-{store_index}",
            std::process::id()
        ));
        let device = Device {
            serial: "test-device".to_owned(),
            state: "device".to_owned(),
            transport: None,
            product: None,
            model: Some("Test phone".to_owned()),
            device: None,
        };
        let mut app = TuiApp::new(
            device,
            ConfigStore::new(store_root),
            Config::default(),
            crate::config::builtins().expect("embedded catalog"),
        );
        app.control_phone_selected = false;
        app
    }

    fn test_apps(count: usize) -> Vec<AndroidApp> {
        (0..count)
            .map(|index| AndroidApp {
                label: format!("App {index}"),
                package: format!("com.example.app{index}"),
                system: false,
            })
            .collect()
    }

    async fn cycle_inline_async(app: &mut TuiApp, terminal: &mut PhoneTerminal, forward: bool) {
        app.cycle_inline_setting(terminal, forward)
            .await
            .expect("cycle inline setting");
    }

    #[test]
    fn control_phone_is_the_first_launcher_row() {
        let mut app = test_app();
        app.control_phone_selected = true;
        app.apps = test_apps(1);
        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("test terminal");

        terminal.draw(|frame| app.render(frame)).expect("render");

        let lines = terminal.backend().to_string();
        let control_row = lines
            .lines()
            .position(|line| line.contains("Control phone"))
            .expect("control row is visible");
        let app_row = lines
            .lines()
            .position(|line| line.contains("App 0"))
            .expect("Android app row is visible");
        assert!(control_row < app_row);
    }

    #[test]
    fn control_phone_selection_does_not_corrupt_android_app_selection() {
        let mut app = test_app();
        app.apps = test_apps(2);
        app.selected_app = 1;
        app.control_phone_selected = true;

        app.move_selection(1);
        assert!(!app.control_phone_selected);
        assert_eq!(app.selected_app, 0);

        app.move_selection_back();
        assert!(app.control_phone_selected);
        assert_eq!(app.selected_app, 0);

        app.move_selection_back();
        assert!(!app.control_phone_selected);
        assert_eq!(app.selected_app, 1);
    }

    #[test]
    fn control_phone_mode_shows_only_the_device_action() {
        let mut app = test_app();
        app.apps = test_apps(1);
        app.control_phone_selected = true;

        let actions = app.action_entries();

        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].action, UiAction::ControlPhone);
        assert_eq!(actions[0].label, "Control phone");
    }

    #[tokio::test]
    async fn enter_on_control_phone_queues_a_mirror_without_an_app_selected() {
        let mut app = test_app();
        app.apps.clear();
        app.control_phone_selected = true;
        let mut runtime = UiRuntime::new();
        let mut terminal = test_terminal();

        app.handle_key_async(
            &mut runtime,
            &mut terminal,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await
        .expect("activate control phone row");

        assert!(app.operation_in_flight);
        assert!(runtime.has_jobs());
        assert!(app.status.contains("Starting phone control"));
    }

    #[tokio::test]
    async fn f6_queues_sync_and_footer_advertises_the_shortcut() {
        let mut app = test_app();
        let mut runtime = UiRuntime::new();
        let mut terminal = test_terminal();

        app.handle_key_async(
            &mut runtime,
            &mut terminal,
            KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE),
        )
        .await
        .expect("start app sync");

        assert!(app.operation_in_flight);
        assert!(runtime.has_jobs());
        assert_eq!(app.status, "Syncing apps under Applications…");
        assert!(app.controls_hint().contains("F6 sync apps"));
    }

    #[tokio::test]
    async fn sync_completion_status_is_not_overwritten_by_an_app_refresh() {
        let mut app = test_app();
        let mut runtime = UiRuntime::new();
        app.operation_generation =
            runtime.spawn_operation_without_app_refresh(async { Ok("Apps synced".to_owned()) });
        app.operation_in_flight = true;

        let event = runtime
            .next()
            .await
            .expect("operation event")
            .expect("operation task");
        app.apply_event(&mut runtime, event)
            .await
            .expect("apply operation result");

        assert_eq!(app.status, "Apps synced");
        assert!(!runtime.has_jobs());
    }

    #[tokio::test]
    async fn sync_shortcut_reports_unavailable_phone_without_starting_work() {
        let mut app = test_app();
        app.device_ready = false;
        let mut runtime = UiRuntime::new();
        let mut terminal = test_terminal();

        app.handle_key_async(
            &mut runtime,
            &mut terminal,
            KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE),
        )
        .await
        .expect("handle sync without phone");

        assert!(!app.operation_in_flight);
        assert!(!runtime.has_jobs());
        assert!(app.status.contains("No ready Android phone"));
    }

    fn test_terminal() -> PhoneTerminal {
        Terminal::with_options(
            CrosstermBackend::new(io::stdout()),
            ratatui::TerminalOptions {
                viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 80, 24)),
            },
        )
        .expect("test terminal")
    }

    fn finish_system_ui_warning_transition(app: &mut TuiApp) {
        if let Some(transition) = app.system_ui_warning_transition.as_mut() {
            transition.started_at = Instant::now() - SystemUiWarningTransition::DURATION;
        }
        app.advance_system_ui_warning_transition();
    }

    #[test]
    fn launcher_selection_wraps_at_the_bottom() {
        let mut app = test_app();
        app.apps = test_apps(3);
        app.selected_app = 2;

        app.move_selection(1);

        assert!(app.control_phone_selected);
        assert_eq!(app.selected_app, 2);
    }

    #[test]
    fn launcher_selection_wraps_at_the_top() {
        let mut app = test_app();
        app.apps = test_apps(3);
        app.selected_app = 0;
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
        )
        .expect("handle up");

        assert!(app.control_phone_selected);
        assert_eq!(app.selected_app, 0);
    }

    #[test]
    fn switching_screens_preserves_launcher_selection() {
        let mut app = test_app();
        app.apps = test_apps(3);
        app.selected_app = 2;
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        )
        .expect("switch screen");

        assert_eq!(app.screen, Screen::AppManagement);
        assert_eq!(app.selected_tab, Screen::AppManagement);
        assert_eq!(app.selected_app, 2);
    }

    #[test]
    fn right_from_management_opens_the_power_tab() {
        let mut app = test_app();
        app.screen = Screen::AppManagement;
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        )
        .expect("open power tab");

        assert_eq!(app.screen, Screen::Power);
        assert_eq!(app.focus, PaneFocus::Actions);
    }

    #[test]
    fn enter_opens_highlighted_settings_with_left_pane_focus() {
        let mut app = test_app();
        app.screen = Screen::AppManagement;
        app.focus = PaneFocus::Actions;
        app.selected_action[Screen::AppManagement.index()] = app
            .action_entries()
            .iter()
            .position(|entry| entry.action == UiAction::ToggleSystemMode)
            .expect("system mode action");
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        )
        .expect("open power tab");
        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        )
        .expect("highlight settings tab");
        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .expect("enter settings");

        assert_eq!(app.screen, Screen::Settings);
        assert_eq!(app.focus, PaneFocus::Data);
        assert!(!app.system_mode);
    }

    #[test]
    fn leaving_highlighted_settings_continues_tab_navigation_without_entering() {
        let mut app = test_app();
        app.screen = Screen::AppManagement;
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        )
        .expect("open power tab");
        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        )
        .expect("highlight settings tab");
        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        )
        .expect("continue to launcher tab");

        assert_eq!(app.screen, Screen::Launcher);
    }

    #[test]
    fn escape_cancels_pending_settings_selection() {
        let mut app = test_app();
        app.screen = Screen::AppManagement;
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        )
        .expect("open power tab");
        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        )
        .expect("highlight settings tab");
        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        )
        .expect("cancel settings tab");

        assert_eq!(app.screen, Screen::Power);
    }

    #[test]
    fn header_keeps_phone_management_branding_without_duplicate_tab() {
        let mut app = test_app();
        let backend = ratatui::backend::TestBackend::new(120, 20);
        let mut terminal = Terminal::new(backend).expect("test terminal");

        terminal
            .draw(|frame| app.render(frame))
            .expect("render phone tui");

        assert!(
            terminal
                .backend()
                .to_string()
                .contains("✦ Riley's Phone Manager")
        );
        assert_eq!(
            terminal
                .backend()
                .to_string()
                .matches("Riley's Phone Manager")
                .count(),
            1
        );
    }

    #[test]
    fn left_and_right_wrap_the_screen_tabs() {
        assert_eq!(Screen::Launcher.previous(), Screen::Settings);
        assert_eq!(Screen::Settings.next(), Screen::Launcher);
    }

    #[test]
    fn top_level_tabs_are_launcher_management_power_and_settings() {
        assert_eq!(Screen::Launcher.next(), Screen::AppManagement);
        assert_eq!(Screen::AppManagement.previous(), Screen::Launcher);
        assert_eq!(Screen::AppManagement.next(), Screen::Power);
        assert_eq!(Screen::Power.previous(), Screen::AppManagement);
        assert_eq!(Screen::Power.next(), Screen::Settings);
        assert_eq!(Screen::Settings.previous(), Screen::Power);
    }

    #[test]
    fn tab_switches_between_data_and_action_panes() {
        let mut app = test_app();
        let mut terminal = test_terminal();

        assert_eq!(app.focus, PaneFocus::Data);

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        )
        .expect("handle tab");

        assert_eq!(app.focus, PaneFocus::Actions);
    }

    #[test]
    fn power_tab_shows_the_selected_phone_and_four_power_actions() {
        let mut app = test_app();
        app.screen = Screen::Power;
        app.selected_tab = Screen::Power;
        app.focus = PaneFocus::Actions;
        let backend = ratatui::backend::TestBackend::new(100, 24);
        let mut terminal = Terminal::new(backend).expect("test terminal");

        terminal
            .draw(|frame| app.render(frame))
            .expect("render power tab");
        let output = terminal.backend().to_string();

        assert!(output.contains("Power"));
        assert!(output.contains("Test phone (device)"));
        assert!(output.contains("Restart phone"));
        assert!(output.contains("Restart to recovery"));
        assert!(output.contains("Restart to bootloader"));
        assert!(output.contains("Shut down phone"));
    }

    #[test]
    fn power_progress_uses_a_moving_marker_without_a_percentage() {
        let start = power_progress_rail(Duration::ZERO, 9);
        let middle = power_progress_rail(Duration::from_millis(400), 9);
        let end = power_progress_rail(Duration::from_millis(800), 9);

        assert_eq!(start.chars().count(), 9);
        assert_eq!(
            start.chars().position(|character| character == '◆'),
            Some(0)
        );
        assert_eq!(
            middle.chars().position(|character| character == '◆'),
            Some(4)
        );
        assert_eq!(end.chars().position(|character| character == '◆'), Some(8));
        assert!(!start.contains('%'));
    }

    #[tokio::test]
    async fn device_refresh_keeps_the_power_target_when_another_phone_is_ready() {
        let mut app = test_app();
        let mut runtime = UiRuntime::new();
        app.device_generation = 4;
        app.requested_serial = Some("test-device".to_owned());
        let other_device = Device {
            serial: "other-device".to_owned(),
            state: "device".to_owned(),
            transport: None,
            product: None,
            model: Some("Other phone".to_owned()),
            device: None,
        };

        app.apply_event(
            &mut runtime,
            UiEvent::Devices {
                generation: 4,
                result: Ok(vec![other_device]),
            },
        )
        .await
        .expect("apply device discovery");

        assert_eq!(app.device.serial, "test-device");
        assert!(!app.device_ready);
        assert!(!runtime.has_jobs());
    }

    #[test]
    fn management_data_pane_moves_the_selected_app_with_arrows() {
        let mut app = test_app();
        app.apps = test_apps(3);
        app.screen = Screen::AppManagement;
        app.focus = PaneFocus::Data;
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        )
        .expect("handle down");

        assert_eq!(app.selected_app, 1);

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
        )
        .expect("handle up");

        assert_eq!(app.selected_app, 0);
    }

    #[test]
    fn mnemonic_keys_do_not_dispatch_main_tui_actions() {
        let mut app = test_app();
        app.screen = Screen::AppManagement;
        app.system_mode = false;
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        )
        .expect("handle letter");

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE),
        )
        .expect("handle number");

        assert!(!app.system_mode);
        assert_eq!(app.screen, Screen::AppManagement);
    }

    #[test]
    fn management_action_rows_have_typed_actions() {
        let mut app = test_app();
        app.screen = Screen::AppManagement;
        app.focus = PaneFocus::Actions;
        app.selected_action[Screen::AppManagement.index()] = 0;

        assert_eq!(
            app.action_entries()[app.selected_action[Screen::AppManagement.index()]].action,
            UiAction::InstallPackage
        );
    }

    #[test]
    fn enter_toggles_record_next_launch_without_a_letter_binding() {
        let mut app = test_app();
        app.screen = Screen::Launcher;
        app.focus = PaneFocus::Actions;
        app.selected_action[Screen::Launcher.index()] = app
            .action_entries()
            .iter()
            .position(|entry| entry.action == UiAction::ToggleRecordNext)
            .expect("record action");
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .expect("activate recording row");

        assert!(app.record_next);
    }

    #[test]
    fn launcher_actions_offer_saved_and_explicit_virtual_modes() {
        let mut app = test_app();
        app.apps = test_apps(1);

        let actions = app.action_entries();
        assert_eq!(actions[0].action, UiAction::LaunchVirtualDefault);
        assert_eq!(actions[0].label, "Launch using app setting");
        assert!(actions.iter().any(|entry| {
            entry.action == UiAction::LaunchVirtualProgram
                && entry.label == "Launch without system UI"
        }));
        assert!(actions.iter().any(|entry| {
            entry.action == UiAction::LaunchVirtualHome && entry.label == "Launch with system UI"
        }));
        assert!(actions.iter().any(|entry| {
            entry.action == UiAction::LaunchPhysical && entry.label == "Launch on physical phone"
        }));
    }

    #[test]
    fn known_system_ui_issue_marks_launch_action_and_slides_warning_into_action_pane() {
        let mut app = test_app();
        app.apps = vec![AndroidApp {
            label: "Honkai: Star Rail".to_owned(),
            package: "com.HoYoverse.hkrpgoversea".to_owned(),
            system: false,
        }];

        let actions = app.action_entries();
        assert!(actions.iter().any(|entry| {
            entry.action == UiAction::LaunchVirtualHome && entry.label == "Launch with system UI *"
        }));
        assert!(actions.iter().any(|entry| {
            entry.action == UiAction::LaunchVirtualProgram
                && entry.label == "Launch without system UI"
        }));

        app.sync_system_ui_warning_transition();
        finish_system_ui_warning_transition(&mut app);
        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal.draw(|frame| app.render(frame)).expect("render");
        let rendered = terminal.backend().to_string();
        assert!(rendered.contains("* App UI issues with system UI"));
        let lines = rendered.lines().collect::<Vec<_>>();
        let warning_row = lines
            .iter()
            .position(|line| line.contains("* App UI issues with system UI"))
            .expect("warning appears in the rendered screen");
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.contains("* App UI issues with system UI"))
                .count(),
            1
        );
        assert!(lines[warning_row].matches('│').count() >= 2);
        assert!(warning_row < lines.len() - 2);
    }

    #[test]
    fn system_ui_warning_slides_out_when_launcher_actions_are_replaced_by_settings() {
        let mut app = test_app();
        app.apps = vec![AndroidApp {
            label: "Honkai: Star Rail".to_owned(),
            package: "com.HoYoverse.hkrpgoversea".to_owned(),
            system: false,
        }];

        app.sync_system_ui_warning_transition();
        finish_system_ui_warning_transition(&mut app);
        app.open_app_settings();
        app.sync_system_ui_warning_transition();
        finish_system_ui_warning_transition(&mut app);
        app.pane_transition = None;

        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal.draw(|frame| app.render(frame)).expect("render");
        assert!(
            !terminal
                .backend()
                .to_string()
                .contains("* App UI issues with system UI")
        );
    }

    #[test]
    fn system_ui_warning_transition_eases_and_reverses_from_current_position() {
        let mut app = test_app();
        app.apps = vec![
            AndroidApp {
                label: "Honkai: Star Rail".to_owned(),
                package: "com.HoYoverse.hkrpgoversea".to_owned(),
                system: false,
            },
            AndroidApp {
                label: "Other app".to_owned(),
                package: "com.example.other".to_owned(),
                system: false,
            },
        ];

        app.sync_system_ui_warning_transition();
        app.system_ui_warning_transition
            .as_mut()
            .expect("warning starts sliding in")
            .started_at = Instant::now() - Duration::from_millis(90);
        let halfway = app.system_ui_warning_progress();
        assert!((0.45..=0.55).contains(&halfway));

        app.selected_app = 1;
        app.sync_system_ui_warning_transition();
        let reversed = app
            .system_ui_warning_transition
            .as_ref()
            .expect("warning reverses smoothly")
            .clone();
        assert!((reversed.from - halfway).abs() < 0.05);
        assert_eq!(reversed.to, 0.0);
    }

    #[test]
    fn management_render_contains_visible_actions_and_navigation_hints() {
        let mut app = test_app();
        app.apps = test_apps(2);
        app.screen = Screen::AppManagement;

        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("test terminal");

        terminal.draw(|frame| app.render(frame)).expect("render");

        let output = terminal.backend().to_string();
        assert!(output.contains("Install APK or directory"));
        assert!(output.contains("Uninstall selected package"));
        assert!(output.contains("Tab"));
        assert!(output.contains("Enter"));
        assert!(!output.contains("y toggles"));
    }

    #[test]
    fn settings_render_contains_setting_rows_and_value_controls() {
        let mut app = test_app();
        app.screen = Screen::Settings;
        app.selected_setting = SettingRow::Audio.index();

        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("test terminal");

        terminal.draw(|frame| app.render(frame)).expect("render");

        let output = terminal.backend().to_string();
        assert!(output.contains("Audio"));
        assert!(output.contains("On"));
        assert!(output.contains("Off"));
        assert!(output.contains("Settings"));
    }

    #[test]
    fn launch_mode_setting_defaults_to_program_and_exposes_both_modes() {
        let app = test_app();

        assert_eq!(
            app.setting_value_label(SettingRow::LaunchMode, &app.config.settings),
            "Launch without system UI"
        );
        assert_eq!(
            app.setting_choices(SettingRow::LaunchMode),
            vec![
                SettingChoice::LaunchMode(LaunchMode::StartAsProgram),
                SettingChoice::LaunchMode(LaunchMode::StartOnHome),
            ]
        );
    }

    #[test]
    fn max_fps_defaults_to_sixty_and_exposes_the_requested_presets() {
        let app = test_app();

        assert_eq!(
            app.setting_value_label(SettingRow::MaxFps, &app.config.settings),
            "60 FPS"
        );
        assert_eq!(
            app.setting_choices(SettingRow::MaxFps),
            vec![
                SettingChoice::Fps(Some(15)),
                SettingChoice::Fps(Some(30)),
                SettingChoice::Fps(Some(45)),
                SettingChoice::Fps(Some(60)),
                SettingChoice::Fps(Some(90)),
                SettingChoice::Fps(Some(120)),
            ]
        );
        assert_eq!(app.current_setting_choice_index(SettingRow::MaxFps), 3);
    }

    #[test]
    fn dpi_presets_are_available_only_when_override_is_enabled() {
        let mut app = test_app();

        assert_eq!(app.config.settings.display.dpi, 420);
        assert!(!app.setting_rows().contains(&SettingRow::Dpi));

        app.config.settings.display.oversize = true;

        assert!(app.setting_rows().contains(&SettingRow::Dpi));
        assert_eq!(
            app.setting_choices(SettingRow::Dpi),
            vec![
                SettingChoice::Dpi(120),
                SettingChoice::Dpi(160),
                SettingChoice::Dpi(240),
                SettingChoice::Dpi(320),
                SettingChoice::Dpi(420),
                SettingChoice::Dpi(480),
            ]
        );
        assert_eq!(app.current_setting_choice_index(SettingRow::Dpi), 4);

        app.config.settings.display.dpi = 500;
        assert_eq!(
            app.setting_choices(SettingRow::Dpi).last(),
            Some(&SettingChoice::Dpi(500))
        );
        assert_eq!(app.current_setting_choice_index(SettingRow::Dpi), 6);
    }

    #[test]
    fn app_dpi_picker_includes_use_global_and_tracks_custom_values() {
        let mut app = test_app();
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.app0".to_owned());
        app.config.settings.display.oversize = true;

        assert_eq!(
            app.setting_choices(SettingRow::Dpi)[0],
            SettingChoice::UseGlobal
        );
        assert_eq!(app.current_setting_choice_index(SettingRow::Dpi), 0);

        app.app_overrides.display.dpi = Some(320);
        assert!(app.app_setting_is_custom(SettingRow::Dpi));
        assert_eq!(app.current_setting_choice_index(SettingRow::Dpi), 4);
    }

    #[tokio::test]
    async fn app_dpi_choice_saves_and_use_global_clears_only_dpi() {
        let mut app = test_app();
        let root = tempfile::tempdir().unwrap();
        app.store = ConfigStore::new(root.path().join("phone"));
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.app0".to_owned());
        app.app_overrides.scrcpy.audio = Some(false);
        app.config.settings.display.oversize = true;
        let mut terminal = test_terminal();

        app.apply_setting_choice(SettingRow::Dpi, SettingChoice::Dpi(480), &mut terminal)
            .await
            .expect("save app DPI");

        let overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load app DPI");
        assert_eq!(overrides.display.dpi, Some(480));
        assert_eq!(
            app.effective_settings().display.dimensions().unwrap().2,
            480
        );

        app.apply_setting_choice(SettingRow::Dpi, SettingChoice::UseGlobal, &mut terminal)
            .await
            .expect("use global DPI");

        let overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load cleared app DPI");
        assert_eq!(overrides.display.dpi, None);
        assert_eq!(overrides.scrcpy.audio, Some(false));
        assert_eq!(app.effective_settings().display.dpi, 420);
    }

    #[tokio::test]
    async fn app_settings_keep_program_default_and_global_choices_distinct() {
        let mut app = test_app();
        let root = tempfile::tempdir().unwrap();
        app.store = ConfigStore::new(root.path().join("phone"));
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.walmart.android".to_owned());
        app.config.settings.display.dpi = 240;
        let mut terminal = test_terminal();

        assert_eq!(app.effective_settings().display.width, 900);
        assert_eq!(app.effective_settings().display.height, 1600);
        assert_eq!(app.effective_settings().display.dpi, 300);
        let choices = app.setting_choices(SettingRow::Dpi);
        assert_eq!(choices[0], SettingChoice::UseGlobal);
        assert_eq!(choices[1], SettingChoice::UseAppDefault);
        assert!(choices.contains(&SettingChoice::Dpi(300)));
        assert_eq!(app.current_setting_choice_index(SettingRow::Dpi), 1);

        app.apply_setting_choice(SettingRow::Dpi, SettingChoice::UseGlobal, &mut terminal)
            .await
            .expect("select global DPI");
        assert_eq!(app.effective_settings().display.dpi, 240);
        assert!(app.app_overrides.use_global.contains(&AppSettingKey::Dpi));
        assert!(app.app_setting_is_custom(SettingRow::Dpi));

        app.apply_setting_choice(SettingRow::Dpi, SettingChoice::UseAppDefault, &mut terminal)
            .await
            .expect("select Walmart default DPI");
        let overrides = app
            .store
            .load_app("com.walmart.android")
            .await
            .expect("load Walmart settings");
        assert_eq!(overrides.display.dpi, None);
        assert!(!overrides.use_global.contains(&AppSettingKey::Dpi));
        assert_eq!(app.effective_settings().display.dpi, 300);
        assert!(!app.app_setting_is_custom(SettingRow::Dpi));
    }

    #[tokio::test]
    async fn app_audio_default_and_global_choices_cover_grouped_audio_fields() {
        let mut app = test_app();
        let root = tempfile::tempdir().unwrap();
        app.store = ConfigStore::new(root.path().join("phone"));
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.audio".to_owned());
        app.config.settings.scrcpy.audio = false;
        app.config.settings.scrcpy.audio_source = "mic".to_owned();
        app.config.settings.scrcpy.require_audio = true;
        app.catalog.app_settings.insert(
            "com.example.audio".to_owned(),
            crate::config::AppSettingsDefaults {
                scrcpy: crate::config::ScrcpyOverrides {
                    audio_source: Some("output".to_owned()),
                    require_audio: Some(false),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        app.app_overrides.scrcpy.audio = Some(true);
        app.app_overrides.scrcpy.audio_source = Some("custom".to_owned());
        app.app_overrides.scrcpy.require_audio = Some(false);
        let mut terminal = test_terminal();

        let choices = app.setting_choices(SettingRow::Audio);
        assert_eq!(choices[0], SettingChoice::UseGlobal);
        assert_eq!(choices[1], SettingChoice::UseAppDefault);
        assert!(app.app_setting_is_custom(SettingRow::Audio));

        app.apply_setting_choice(SettingRow::Audio, SettingChoice::UseGlobal, &mut terminal)
            .await
            .expect("use global audio settings");
        assert!(!app.effective_settings().scrcpy.audio);
        assert_eq!(app.effective_settings().scrcpy.audio_source, "mic");
        assert!(app.effective_settings().scrcpy.require_audio);

        app.apply_setting_choice(
            SettingRow::Audio,
            SettingChoice::UseAppDefault,
            &mut terminal,
        )
        .await
        .expect("use packaged audio defaults");
        assert!(!app.effective_settings().scrcpy.audio);
        assert_eq!(app.effective_settings().scrcpy.audio_source, "output");
        assert!(!app.effective_settings().scrcpy.require_audio);

        let overrides = app
            .store
            .load_app("com.example.audio")
            .await
            .expect("load audio settings");
        assert_eq!(overrides.scrcpy.audio, None);
        assert_eq!(overrides.scrcpy.audio_source, None);
        assert_eq!(overrides.scrcpy.require_audio, None);
        assert!(!overrides.use_global.contains(&AppSettingKey::Audio));
        assert!(!app.app_setting_is_custom(SettingRow::Audio));
    }

    #[test]
    fn virtual_display_size_exposes_default_six_orientations_and_custom() {
        let app = test_app();

        assert_eq!(
            app.setting_choices(SettingRow::WindowSize),
            vec![
                SettingChoice::DisplaySizeDefault,
                SettingChoice::DisplaySize(1280, 720),
                SettingChoice::DisplaySize(1600, 900),
                SettingChoice::DisplaySize(1920, 1080),
                SettingChoice::DisplaySize(720, 1280),
                SettingChoice::DisplaySize(900, 1600),
                SettingChoice::DisplaySize(1080, 1920),
                SettingChoice::CustomDisplaySize,
            ]
        );
        assert_eq!(
            app.setting_value_label(SettingRow::WindowSize, &app.config.settings),
            "Default"
        );
        assert_eq!(
            app.setting_choice_label(&SettingChoice::DisplaySize(1080, 1920)),
            "1080×1920 (Portrait)"
        );
    }

    #[tokio::test]
    async fn global_display_size_left_right_cycles_presets_and_custom_boundary() {
        let mut app = test_app();
        let root = tempfile::tempdir().unwrap();
        app.store = ConfigStore::new(root.path().join("phone"));
        app.screen = Screen::Settings;
        app.selected_setting = SettingRow::WindowSize.index();
        let mut terminal = test_terminal();

        cycle_inline_async(&mut app, &mut terminal, true).await;
        assert_eq!(app.current_setting_choice_index(SettingRow::WindowSize), 1);
        assert_eq!(
            (
                app.config.settings.display.width,
                app.config.settings.display.height
            ),
            DISPLAY_SIZE_PRESETS[0]
        );

        cycle_inline_async(&mut app, &mut terminal, false).await;
        assert_eq!(app.current_setting_choice_index(SettingRow::WindowSize), 0);
        assert_eq!(
            (
                app.config.settings.display.width,
                app.config.settings.display.height
            ),
            (DEFAULT_DISPLAY_WIDTH, DEFAULT_DISPLAY_HEIGHT)
        );

        cycle_inline_async(&mut app, &mut terminal, false).await;
        assert_eq!(
            (
                app.config.settings.display.width,
                app.config.settings.display.height
            ),
            *DISPLAY_SIZE_PRESETS.last().expect("last display preset")
        );
        cycle_inline_async(&mut app, &mut terminal, true).await;
        assert_eq!(
            (
                app.config.settings.display.width,
                app.config.settings.display.height
            ),
            (DEFAULT_DISPLAY_WIDTH, DEFAULT_DISPLAY_HEIGHT)
        );

        app.config.settings.display.width = 1500;
        app.config.settings.display.height = 1000;
        app.config.settings.scrcpy.window_width = Some(1500);
        app.config.settings.scrcpy.window_height = Some(1000);
        cycle_inline_async(&mut app, &mut terminal, false).await;
        assert_eq!(
            (
                app.config.settings.display.width,
                app.config.settings.display.height
            ),
            *DISPLAY_SIZE_PRESETS.last().expect("last display preset")
        );

        app.config.settings.display.width = 1500;
        app.config.settings.display.height = 1000;
        app.config.settings.scrcpy.window_width = Some(1500);
        app.config.settings.scrcpy.window_height = Some(1000);
        cycle_inline_async(&mut app, &mut terminal, true).await;
        assert_eq!(
            (
                app.config.settings.display.width,
                app.config.settings.display.height
            ),
            (DEFAULT_DISPLAY_WIDTH, DEFAULT_DISPLAY_HEIGHT)
        );
    }

    #[tokio::test]
    async fn app_display_size_left_right_keeps_use_global_and_custom_boundary() {
        let mut app = test_app();
        let root = tempfile::tempdir().unwrap();
        app.store = ConfigStore::new(root.path().join("phone"));
        app.apps = test_apps(1);
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.app0".to_owned());
        app.selected_setting = SettingRow::WindowSize.index();
        let mut terminal = test_terminal();

        cycle_inline_async(&mut app, &mut terminal, true).await;
        assert!(app.app_setting_is_custom(SettingRow::WindowSize));
        assert_eq!(app.current_setting_choice_index(SettingRow::WindowSize), 1);

        cycle_inline_async(&mut app, &mut terminal, false).await;
        assert!(!app.app_setting_is_custom(SettingRow::WindowSize));
        assert_eq!(app.current_setting_choice_index(SettingRow::WindowSize), 0);

        cycle_inline_async(&mut app, &mut terminal, false).await;
        assert_eq!(
            (
                app.effective_settings().display.width,
                app.effective_settings().display.height
            ),
            *DISPLAY_SIZE_PRESETS.last().expect("last display preset")
        );
        cycle_inline_async(&mut app, &mut terminal, true).await;
        assert!(!app.app_setting_is_custom(SettingRow::WindowSize));

        let mut custom_overrides = crate::config::AppOverrides::default();
        custom_overrides.display.width = Some(1500);
        custom_overrides.display.height = Some(1000);
        custom_overrides.scrcpy.window_width = Some(1500);
        custom_overrides.scrcpy.window_height = Some(1000);
        app.store
            .save_app("com.example.app0", &custom_overrides)
            .await
            .expect("save custom app size");
        app.app_overrides = custom_overrides.clone();

        cycle_inline_async(&mut app, &mut terminal, true).await;
        assert!(!app.app_setting_is_custom(SettingRow::WindowSize));
        assert_eq!(app.current_setting_choice_index(SettingRow::WindowSize), 0);

        app.store
            .save_app("com.example.app0", &custom_overrides)
            .await
            .expect("restore custom app size");
        app.app_overrides = custom_overrides;
        cycle_inline_async(&mut app, &mut terminal, false).await;
        assert_eq!(
            (
                app.effective_settings().display.width,
                app.effective_settings().display.height
            ),
            *DISPLAY_SIZE_PRESETS.last().expect("last display preset")
        );
    }

    #[tokio::test]
    async fn virtual_display_size_preset_saves_matching_global_dimensions() {
        let mut app = test_app();
        let root = tempfile::tempdir().unwrap();
        app.store = ConfigStore::new(root.path().join("phone"));
        let mut terminal = test_terminal();

        app.apply_setting_choice(
            SettingRow::WindowSize,
            SettingChoice::DisplaySize(1080, 1920),
            &mut terminal,
        )
        .await
        .expect("save global display size");

        let config = app.store.load().await.expect("load global config");
        assert_eq!(
            (
                config.settings.display.width,
                config.settings.display.height
            ),
            (1080, 1920)
        );
        assert_eq!(config.settings.scrcpy.window_width, Some(1080));
        assert_eq!(config.settings.scrcpy.window_height, Some(1920));
    }

    #[tokio::test]
    async fn app_display_size_default_is_distinct_from_use_global() {
        let mut app = test_app();
        let root = tempfile::tempdir().unwrap();
        app.store = ConfigStore::new(root.path().join("phone"));
        app.apps = test_apps(1);
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.app0".to_owned());
        app.config.settings.display.width = 1600;
        app.config.settings.display.height = 900;
        app.config.settings.scrcpy.window_width = Some(1600);
        app.config.settings.scrcpy.window_height = Some(900);
        app.config.settings.scrcpy.audio = false;
        let mut terminal = test_terminal();

        app.apply_setting_choice(
            SettingRow::WindowSize,
            SettingChoice::DisplaySize(1080, 1920),
            &mut terminal,
        )
        .await
        .expect("save app portrait size");

        let overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load app portrait size");
        assert_eq!(overrides.display.width, Some(1080));
        assert_eq!(overrides.display.height, Some(1920));
        assert_eq!(overrides.scrcpy.window_width, Some(1080));
        assert_eq!(overrides.scrcpy.window_height, Some(1920));
        assert!(!overrides.scrcpy.virtual_display_size_default);
        assert_eq!(app.current_setting_choice_index(SettingRow::WindowSize), 7);

        app.apply_setting_choice(
            SettingRow::WindowSize,
            SettingChoice::DisplaySizeDefault,
            &mut terminal,
        )
        .await
        .expect("save app Default size");

        let overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load app size");
        assert!(overrides.scrcpy.virtual_display_size_default);
        assert_eq!(
            (
                app.effective_settings().display.width,
                app.effective_settings().display.height
            ),
            (DEFAULT_DISPLAY_WIDTH, DEFAULT_DISPLAY_HEIGHT)
        );
        assert_eq!(app.effective_settings().scrcpy.window_width, None);
        assert!(!app.effective_settings().scrcpy.audio);
        assert_eq!(app.current_setting_choice_index(SettingRow::WindowSize), 1);

        app.apply_setting_choice(
            SettingRow::WindowSize,
            SettingChoice::UseGlobal,
            &mut terminal,
        )
        .await
        .expect("use global size");

        let overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load cleared app size");
        assert!(!overrides.scrcpy.virtual_display_size_default);
        assert_eq!(overrides.display.width, None);
        assert_eq!(overrides.display.height, None);
        assert_eq!(app.effective_settings().display.width, 1600);
        assert_eq!(app.effective_settings().scrcpy.window_width, Some(1600));
        assert!(!app.effective_settings().scrcpy.audio);
    }

    #[test]
    fn host_nice_defaults_to_four_and_exposes_five_nonnegative_increments() {
        let app = test_app();

        assert_eq!(
            app.setting_value_label(SettingRow::HostNice, &app.config.settings),
            "+4"
        );
        assert_eq!(
            app.setting_choices(SettingRow::HostNice),
            vec![
                SettingChoice::HostNice(0),
                SettingChoice::HostNice(2),
                SettingChoice::HostNice(4),
                SettingChoice::HostNice(8),
                SettingChoice::HostNice(12),
            ]
        );
        assert_eq!(app.current_setting_choice_index(SettingRow::HostNice), 2);
    }

    #[test]
    fn bitrate_selector_has_default_and_four_fixed_rates() {
        let app = test_app();

        assert_eq!(
            app.setting_choices(SettingRow::VideoBitrate),
            vec![
                SettingChoice::VideoBitrate(None),
                SettingChoice::VideoBitrate(Some("2M".to_owned())),
                SettingChoice::VideoBitrate(Some("4M".to_owned())),
                SettingChoice::VideoBitrate(Some("8M".to_owned())),
                SettingChoice::VideoBitrate(Some("16M".to_owned())),
            ]
        );
        assert_eq!(
            app.setting_value_label(SettingRow::VideoBitrate, &app.config.settings),
            "scrcpy default"
        );
        assert_eq!(
            app.setting_choice_label(&SettingChoice::VideoBitrate(Some("8M".to_owned()))),
            "8 Mbps"
        );
    }

    #[test]
    fn app_bitrate_default_is_distinct_from_use_global() {
        let mut app = test_app();
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.app".to_owned());
        app.config.settings.scrcpy.video_bitrate = Some("16M".to_owned());
        app.app_overrides.scrcpy.video_bitrate_default = true;

        let choices = app.setting_choices(SettingRow::VideoBitrate);

        assert_eq!(choices.len(), 6);
        assert_eq!(choices[0], SettingChoice::UseGlobal);
        assert_eq!(choices[1], SettingChoice::VideoBitrate(None));
        assert!(app.app_setting_is_custom(SettingRow::VideoBitrate));
        assert_eq!(
            app.current_setting_choice_index(SettingRow::VideoBitrate),
            1
        );
        assert_eq!(
            app.effective_settings().scrcpy.video_bitrate,
            None,
            "explicit app Default must ignore the global rate"
        );
    }

    #[test]
    fn app_launch_mode_choices_mark_system_ui_for_known_problem_apps() {
        let mut app = test_app();
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.HoYoverse.hkrpgoversea".to_owned());

        assert_eq!(
            app.setting_choice_label(&SettingChoice::LaunchMode(LaunchMode::StartOnHome)),
            "Launch with system UI *"
        );
        assert_eq!(
            app.setting_choice_label(&SettingChoice::LaunchMode(LaunchMode::StartAsProgram)),
            "Launch without system UI"
        );
        assert_eq!(
            app.setting_value_label(
                SettingRow::LaunchMode,
                &Settings {
                    launch_mode: LaunchMode::StartOnHome,
                    ..Settings::default()
                }
            ),
            "Launch with system UI *"
        );
    }

    #[test]
    fn settings_render_identifies_global_editor_without_scope_selector() {
        let mut app = test_app();
        app.screen = Screen::Settings;

        let backend = ratatui::backend::TestBackend::new(100, 40);
        let mut terminal = Terminal::new(backend).expect("test terminal");

        terminal.draw(|frame| app.render(frame)).expect("render");

        let output = terminal.backend().to_string();
        assert!(output.contains("Editing settings"));
        assert!(!output.contains("Scope"));
    }

    #[tokio::test]
    async fn global_settings_use_global_defaults_even_when_an_app_is_selected() {
        let mut app = test_app();
        app.apps = test_apps(1);
        app.store
            .save_app(
                "com.example.app0",
                &crate::config::AppOverrides {
                    scrcpy: crate::config::ScrcpyOverrides {
                        audio: Some(false),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .await
            .expect("save app override");
        app.screen = Screen::Settings;

        assert!(app.effective_settings().scrcpy.audio);
    }

    #[test]
    fn settings_left_and_right_change_the_selected_finite_value() {
        let mut app = test_app();
        app.screen = Screen::Settings;
        app.focus = PaneFocus::Data;
        app.selected_setting = SettingRow::Audio.index();
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        )
        .expect("handle right");

        assert_eq!(app.screen, Screen::Settings);
        assert!(!app.config.settings.scrcpy.audio);
    }

    #[tokio::test]
    async fn app_setting_edit_preserves_unrelated_inheritance() {
        let mut app = test_app();
        app.apps = test_apps(1);
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.app0".to_owned());
        app.store
            .save_app(
                "com.example.app0",
                &crate::config::AppOverrides {
                    scrcpy: crate::config::ScrcpyOverrides {
                        max_fps: Some(120),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .await
            .expect("save existing app override");
        app.app_overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load existing app override");

        app.update_setting(SettingRow::Audio, |settings| settings.scrcpy.audio = false)
            .await
            .expect("save app setting");

        let overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load app setting");
        assert_eq!(overrides.scrcpy.audio, Some(false));
        assert_eq!(overrides.scrcpy.max_fps, Some(120));
        assert_eq!(overrides.scrcpy.stay_awake, None);
    }

    #[test]
    fn settings_rows_are_arrow_selectable() {
        let mut app = test_app();
        app.screen = Screen::Settings;
        app.focus = PaneFocus::Data;
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        )
        .expect("move setting");

        assert_eq!(app.selected_setting, 1);
    }

    #[test]
    fn settings_boolean_value_is_applied_with_enter() {
        let mut app = test_app();
        app.screen = Screen::Settings;
        app.focus = PaneFocus::Actions;
        app.selected_setting = SettingRow::Audio.index();
        app.selected_setting_value = 1;

        app.activate_state();

        assert!(!app.effective_settings().scrcpy.audio);
    }

    #[tokio::test]
    async fn selected_app_setting_is_saved_as_an_override() {
        let mut app = test_app();
        app.apps = test_apps(1);
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.app0".to_owned());

        app.update_setting(SettingRow::Audio, |settings| settings.scrcpy.audio = false)
            .await
            .expect("save app setting");

        let overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load app setting");
        assert_eq!(overrides.scrcpy.audio, Some(false));
    }

    #[tokio::test]
    async fn app_fps_preset_saves_and_use_global_clears_only_fps() {
        let mut app = test_app();
        app.apps = test_apps(1);
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.app0".to_owned());
        app.app_overrides.scrcpy.audio = Some(false);
        let mut terminal = test_terminal();
        assert_eq!(
            app.setting_choices(SettingRow::MaxFps)[0],
            SettingChoice::UseGlobal
        );

        app.apply_setting_choice(
            SettingRow::MaxFps,
            SettingChoice::Fps(Some(90)),
            &mut terminal,
        )
        .await
        .expect("save app FPS");

        let overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load app FPS");
        assert_eq!(overrides.scrcpy.max_fps, Some(90));
        assert_eq!(overrides.scrcpy.audio, Some(false));
        assert_eq!(app.effective_settings().scrcpy.max_fps, Some(90));

        app.apply_setting_choice(SettingRow::MaxFps, SettingChoice::UseGlobal, &mut terminal)
            .await
            .expect("use global FPS");

        let overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load cleared app FPS");
        assert_eq!(overrides.scrcpy.max_fps, None);
        assert_eq!(overrides.scrcpy.audio, Some(false));
        assert_eq!(app.effective_settings().scrcpy.max_fps, Some(60));
    }

    #[tokio::test]
    async fn app_host_nice_preset_saves_and_use_global_clears_only_nice() {
        let mut app = test_app();
        app.apps = test_apps(1);
        let root = tempfile::tempdir().unwrap();
        app.store = ConfigStore::new(root.path().join("phone"));
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.nice".to_owned());
        app.app_overrides.scrcpy.audio = Some(false);
        let mut terminal = test_terminal();

        app.apply_setting_choice(
            SettingRow::HostNice,
            SettingChoice::HostNice(8),
            &mut terminal,
        )
        .await
        .expect("save app host nice");

        let overrides = app
            .store
            .load_app("com.example.nice")
            .await
            .expect("load app host nice");
        assert_eq!(overrides.scrcpy.host_nice_increment, Some(8));
        assert_eq!(app.effective_settings().scrcpy.host_nice_increment, 8);
        assert_eq!(app.current_setting_choice_index(SettingRow::HostNice), 4);

        app.apply_setting_choice(
            SettingRow::HostNice,
            SettingChoice::UseGlobal,
            &mut terminal,
        )
        .await
        .expect("use global host nice");

        let overrides = app
            .store
            .load_app("com.example.nice")
            .await
            .expect("load cleared host nice");
        assert_eq!(overrides.scrcpy.host_nice_increment, None);
        assert_eq!(overrides.scrcpy.audio, Some(false));
        assert_eq!(app.effective_settings().scrcpy.host_nice_increment, 4);
    }

    #[tokio::test]
    async fn app_bitrate_default_saves_separately_from_use_global() {
        let mut app = test_app();
        app.apps = test_apps(1);
        let root = tempfile::tempdir().unwrap();
        app.store = ConfigStore::new(root.path().join("phone"));
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.bitrate".to_owned());
        app.config.settings.scrcpy.video_bitrate = Some("16M".to_owned());
        let mut terminal = test_terminal();

        app.apply_setting_choice(
            SettingRow::VideoBitrate,
            SettingChoice::VideoBitrate(None),
            &mut terminal,
        )
        .await
        .expect("save app Default bitrate");

        let overrides = app
            .store
            .load_app("com.example.bitrate")
            .await
            .expect("load app bitrate");
        assert_eq!(overrides.scrcpy.video_bitrate, None);
        assert!(overrides.scrcpy.video_bitrate_default);
        assert_eq!(app.effective_settings().scrcpy.video_bitrate, None);

        app.apply_setting_choice(
            SettingRow::VideoBitrate,
            SettingChoice::UseGlobal,
            &mut terminal,
        )
        .await
        .expect("inherit global bitrate");

        let overrides = app
            .store
            .load_app("com.example.bitrate")
            .await
            .expect("load cleared app bitrate");
        assert_eq!(overrides.scrcpy.video_bitrate, None);
        assert!(!overrides.scrcpy.video_bitrate_default);
        assert_eq!(
            app.effective_settings().scrcpy.video_bitrate.as_deref(),
            Some("16M")
        );
    }

    #[tokio::test]
    async fn selecting_bitrate_preset_saves_globally() {
        let mut app = test_app();
        let root = tempfile::tempdir().unwrap();
        app.store = ConfigStore::new(root.path().join("phone"));
        let mut terminal = test_terminal();

        app.apply_setting_choice(
            SettingRow::VideoBitrate,
            SettingChoice::VideoBitrate(Some("8M".to_owned())),
            &mut terminal,
        )
        .await
        .expect("save global bitrate");

        let config = app.store.load().await.expect("load global config");
        assert_eq!(config.settings.scrcpy.video_bitrate.as_deref(), Some("8M"));
    }

    #[tokio::test]
    async fn global_fps_preset_saves_to_global_configuration() {
        let mut app = test_app();

        app.update_setting(SettingRow::MaxFps, |settings| {
            settings.scrcpy.max_fps = Some(30)
        })
        .await
        .expect("save global FPS");

        let config = app.store.load().await.expect("load global config");
        assert_eq!(config.settings.scrcpy.max_fps, Some(30));
    }

    #[tokio::test]
    async fn app_fps_selector_preserves_a_custom_existing_override() {
        let mut app = test_app();
        app.apps = test_apps(1);
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.app0".to_owned());
        app.app_overrides.scrcpy.max_fps = Some(75);

        let choices = app.setting_choices(SettingRow::MaxFps);
        assert_eq!(choices.last(), Some(&SettingChoice::Fps(Some(75))));
        assert_eq!(
            app.current_setting_choice_index(SettingRow::MaxFps),
            choices.len() - 1
        );
        assert_eq!(app.setting_choice_label(choices.last().unwrap()), "75 FPS");
    }

    #[tokio::test]
    async fn app_launch_mode_override_saves_and_use_global_clears_it() {
        let mut app = test_app();
        app.apps = test_apps(1);
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.app0".to_owned());
        let mut terminal = test_terminal();

        app.update_setting(SettingRow::LaunchMode, |settings| {
            settings.launch_mode = LaunchMode::StartOnHome
        })
        .await
        .expect("save launch mode");

        let overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load launch mode");
        assert_eq!(overrides.launch_mode, Some(LaunchMode::StartOnHome));
        assert_eq!(
            app.effective_settings().launch_mode,
            LaunchMode::StartOnHome
        );
        assert!(app.app_setting_is_custom(SettingRow::LaunchMode));

        app.apply_setting_choice(
            SettingRow::LaunchMode,
            SettingChoice::UseGlobal,
            &mut terminal,
        )
        .await
        .expect("use global launch mode");

        let overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load cleared launch mode");
        assert_eq!(overrides.launch_mode, None);
        assert_eq!(
            app.effective_settings().launch_mode,
            LaunchMode::StartAsProgram
        );
    }

    #[test]
    fn launcher_settings_action_opens_the_selected_app_editor() {
        let mut app = test_app();
        app.apps = test_apps(1);
        app.focus = PaneFocus::Actions;
        app.selected_action[Screen::Launcher.index()] = app
            .action_entries()
            .iter()
            .position(|entry| entry.action == UiAction::EditAppSettings)
            .expect("app settings action");
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .expect("open app settings");

        assert_eq!(app.launcher_pane, LauncherPane::AppSettings);
        assert_eq!(app.app_settings_view, SettingsView::Rows);
        assert_eq!(
            app.app_settings_package.as_deref(),
            Some("com.example.app0")
        );
        assert_eq!(app.focus, PaneFocus::Actions);
    }

    #[tokio::test]
    async fn app_settings_offer_use_global_and_bold_custom_rows() {
        let mut app = test_app();
        app.apps = test_apps(1);
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.app0".to_owned());
        app.store
            .save_app(
                "com.example.app0",
                &crate::config::AppOverrides {
                    scrcpy: crate::config::ScrcpyOverrides {
                        audio: Some(false),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .await
            .expect("save app override");
        app.app_overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load app override");

        assert!(app.app_setting_is_custom(SettingRow::Audio));
        assert_eq!(
            app.setting_choices(SettingRow::Audio)[0],
            SettingChoice::UseGlobal
        );
        assert_eq!(app.current_setting_choice_index(SettingRow::Audio), 2);
    }

    #[tokio::test]
    async fn use_global_clears_only_the_selected_app_override() {
        let mut app = test_app();
        app.apps = test_apps(1);
        app.launcher_pane = LauncherPane::AppSettings;
        app.app_settings_package = Some("com.example.app0".to_owned());
        app.store
            .save_app(
                "com.example.app0",
                &crate::config::AppOverrides {
                    scrcpy: crate::config::ScrcpyOverrides {
                        audio: Some(false),
                        max_fps: Some(120),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .await
            .expect("save app overrides");
        app.app_overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load app overrides");
        let mut terminal = test_terminal();

        app.apply_setting_choice(SettingRow::Audio, SettingChoice::UseGlobal, &mut terminal)
            .await
            .expect("use global audio");

        let overrides = app
            .store
            .load_app("com.example.app0")
            .await
            .expect("load app overrides");
        assert_eq!(overrides.scrcpy.audio, None);
        assert_eq!(overrides.scrcpy.max_fps, Some(120));
    }

    #[test]
    fn app_settings_use_nested_values_and_return_to_launcher_actions() {
        let mut app = test_app();
        app.apps = test_apps(2);
        app.selected_app = 1;
        app.open_app_settings();
        app.pane_transition = None;
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .expect("open setting values");
        assert_eq!(app.app_settings_view, SettingsView::Values);

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        )
        .expect("return to setting rows");
        assert_eq!(app.app_settings_view, SettingsView::Rows);

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        )
        .expect("return to launcher actions");
        assert_eq!(app.launcher_pane, LauncherPane::Actions);
        assert_eq!(app.selected_app, 1);
    }

    #[test]
    fn app_settings_transition_reaches_the_incoming_pane() {
        let mut app = test_app();
        app.apps = test_apps(1);

        app.open_app_settings();
        assert!(app.pane_transition.is_some());
        app.pane_transition
            .as_mut()
            .expect("pane transition")
            .started_at = Instant::now() - PaneTransition::DURATION;
        app.advance_pane_transition();

        assert_eq!(app.launcher_pane, LauncherPane::AppSettings);
        assert!(app.pane_transition.is_none());
    }

    #[test]
    fn settings_escape_then_horizontal_navigation_changes_screen_tabs() {
        let mut app = test_app();
        app.screen = Screen::Settings;
        app.focus = PaneFocus::Data;
        let mut terminal = test_terminal();

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        )
        .expect("focus tab bar");
        assert_eq!(app.focus, PaneFocus::Tabs);

        app.handle_key(
            &mut terminal,
            KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
        )
        .expect("change screen tab");
        assert_eq!(app.screen, Screen::Power);
        assert_eq!(app.focus, PaneFocus::Actions);
    }

    #[test]
    fn app_settings_render_reuses_global_setting_rows() {
        let mut app = test_app();
        app.apps = test_apps(1);
        app.open_app_settings();
        app.pane_transition = None;

        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| app.render(frame))
            .expect("render rows");
        let output = terminal.backend().to_string();
        assert!(output.contains("Editing settings • App 0"));
        assert!(output.contains("Audio"));
        assert!(!output.contains("Scope"));

        app.app_settings_view = SettingsView::Values;
        terminal
            .draw(|frame| app.render(frame))
            .expect("render values");
        assert!(terminal.backend().to_string().contains("Use global"));
    }

    #[test]
    fn confirmation_defaults_to_no_and_arrows_select_yes() {
        let mut state = ConfirmDialogState::with_default_yes(false);

        assert_eq!(state.selected, 1);

        state.move_up();

        assert_eq!(state.selected, 0);
        assert_eq!(state.activate(), DialogOutcome::Accepted);
    }

    #[test]
    fn power_confirmation_defaults_to_yes() {
        let state = ConfirmDialogState::with_default_yes(true);

        assert_eq!(state.selected, 0);
        assert_eq!(state.activate(), DialogOutcome::Accepted);
    }

    #[test]
    fn input_dialog_escape_cancels_and_enter_accepts() {
        let mut state = InputDialogState::new("abc");

        assert_eq!(state.handle(KeyCode::Esc), DialogOutcome::Cancelled);

        let mut accepted = InputDialogState::new("abc");
        assert_eq!(accepted.handle(KeyCode::Enter), DialogOutcome::Accepted);
        assert_eq!(accepted.value(), "abc");
    }
}
