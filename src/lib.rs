mod app_icons;
pub mod cli;
pub mod config;
pub(crate) mod desktop_sync;
pub mod device;
pub mod error;
pub mod launch;
pub mod package;
pub mod process;
pub mod scan;
pub mod ui;
pub(crate) mod ui_runtime;

pub async fn sync_desktop_apps(serial: Option<&str>) -> error::Result<usize> {
    desktop_sync::sync_ready_devices(serial).await
}
