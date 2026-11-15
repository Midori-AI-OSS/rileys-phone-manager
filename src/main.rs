use std::collections::BTreeSet;
use std::io::IsTerminal;
use std::path::Path;

use clap::Parser;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use riley_phone_management::cli::{Cli, Command, RebootTarget};
use riley_phone_management::config::{self, BuiltinCatalog, Config, ConfigStore};
use riley_phone_management::device::{self, Device, RebootMode};
use riley_phone_management::error::{PhoneError, Result};
use riley_phone_management::launch::{self, LaunchOverrides};
use riley_phone_management::package;
use riley_phone_management::process;

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        let mut stderr = tokio::io::stderr();
        let _ = stderr
            .write_all(format!("Error: {error}\n").as_bytes())
            .await;
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    validate_cli(&cli)?;

    if cli.command.is_none() && cli.target.is_none() {
        return riley_phone_management::ui::run(&cli).await;
    }

    match cli.command.as_ref() {
        Some(Command::Reboot { mode }) => return reboot_command(&cli, *mode).await,
        Some(Command::Shutdown) => return shutdown_command(&cli).await,
        _ => {}
    }

    let store = ConfigStore::from_environment();
    let config = store.load().await?;
    let catalog = config::builtins()?;
    if cli.command.is_none() {
        return match cli.target.as_deref() {
            Some(target) => launch_target(&cli, &store, &config, &catalog, target).await,
            None => unreachable!("interactive UI was handled above"),
        };
    }

    let command = cli
        .command
        .as_ref()
        .ok_or_else(|| PhoneError::Invalid("missing command".to_owned()))?;
    match command {
        Command::Reboot { .. } | Command::Shutdown => {
            unreachable!("power commands are handled before configuration loading")
        }
        Command::Devices => list_devices().await,
        Command::Cleanup => cleanup().await,
        Command::Sync => sync_desktop_apps(cli.serial.as_deref()).await,
        Command::Screen | Command::Mirror => {
            let device = selected_device(&cli).await?;
            launch::start_mirror(&device, &config, &LaunchOverrides::from(&cli)).await
        }
        Command::Home => {
            let device = selected_device(&cli).await?;
            require_virtual_display(&device).await?;
            let label =
                launch::launch_home(&device, &config, &LaunchOverrides::from(&cli), false).await?;
            write_stdout(format!("Started {label} on {}\n", device.display_name())).await?;
            Ok(())
        }
        Command::Install { path, system } => install_command(&cli, path, *system, false).await,
        Command::Update { path, system } => install_command(&cli, path, *system, true).await,
        Command::Uninstall { target, system } => {
            package_change_command(
                &cli,
                &config,
                &catalog,
                target,
                *system,
                PackageChange::Uninstall,
            )
            .await
        }
        Command::ClearData { target, system } => {
            package_change_command(
                &cli,
                &config,
                &catalog,
                target,
                *system,
                PackageChange::ClearData,
            )
            .await
        }
        Command::Permissions { target } => {
            inspect_permissions(&cli, &config, &catalog, target).await
        }
        Command::Grant {
            target,
            permission,
            system,
        } => {
            package_change_command(
                &cli,
                &config,
                &catalog,
                target,
                *system,
                PackageChange::Grant(permission),
            )
            .await
        }
        Command::Revoke {
            target,
            permission,
            system,
        } => {
            package_change_command(
                &cli,
                &config,
                &catalog,
                target,
                *system,
                PackageChange::Revoke(permission),
            )
            .await
        }
    }
}

async fn reboot_command(cli: &Cli, target: RebootTarget) -> Result<()> {
    let device = selected_device(cli).await?;
    let (mode, description) = match target {
        RebootTarget::Normal => (RebootMode::Normal, "normal restart"),
        RebootTarget::Recovery => (RebootMode::Recovery, "restart to recovery"),
        RebootTarget::Bootloader => (RebootMode::Bootloader, "restart to bootloader"),
    };
    if !confirm_power(&format!(
        "Confirm {description} on {}? [Y/n] ",
        device.display_name()
    ))
    .await?
    {
        write_stdout("Reboot cancelled.\n").await?;
        return Ok(());
    }
    device::reboot(&device, mode).await?;
    write_stdout(format!(
        "ADB accepted the {description} request for {}.\n",
        device.display_name()
    ))
    .await
}

async fn shutdown_command(cli: &Cli) -> Result<()> {
    let device = selected_device(cli).await?;
    if !confirm_power(&format!(
        "Confirm shutdown on {}? [Y/n] ",
        device.display_name()
    ))
    .await?
    {
        write_stdout("Shutdown cancelled.\n").await?;
        return Ok(());
    }
    device::shutdown(&device).await?;
    write_stdout(format!(
        "ADB accepted the shutdown request for {}.\n",
        device.display_name()
    ))
    .await
}

async fn sync_desktop_apps(serial: Option<&str>) -> Result<()> {
    let synced = riley_phone_management::sync_desktop_apps(serial).await?;
    write_stdout(format!("Synced desktop apps on {synced} phone(s).\n")).await
}

fn validate_cli(cli: &Cli) -> Result<()> {
    if cli.command.is_some() && cli.target.is_some() {
        return Err(PhoneError::Invalid(
            "use either a command or a launch target, not both".to_owned(),
        ));
    }
    if cli.physical && cli.target.is_none() {
        return Err(PhoneError::Invalid(
            "--phone requires an app target".to_owned(),
        ));
    }
    if cli.physical && (cli.overres || cli.oversize) {
        return Err(PhoneError::Invalid(
            "--overres and --oversize cannot be used with --phone".to_owned(),
        ));
    }
    if matches!(
        cli.command.as_ref(),
        Some(Command::Screen | Command::Mirror)
    ) && (cli.overres || cli.oversize)
    {
        return Err(PhoneError::Invalid(
            "--overres and --oversize are virtual-display-only settings".to_owned(),
        ));
    }
    if cli.physical && cli.command.is_some() {
        return Err(PhoneError::Invalid(
            "--phone is only valid with an app target".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_physical_launch_rejects_virtual_scaling_flags() {
        for flag in ["--overres", "--oversize"] {
            let cli = Cli::try_parse_from(["phone", "--phone", "com.example.app", flag])
                .expect("physical app launch flags parse");

            assert!(validate_cli(&cli).is_err(), "{flag} must be rejected");
        }
    }

    #[test]
    fn explicit_mirror_rejects_virtual_scaling_flags() {
        for command in ["screen", "mirror"] {
            for flag in ["--overres", "--oversize"] {
                let cli =
                    Cli::try_parse_from(["phone", command, flag]).expect("mirror flags parse");

                assert!(
                    validate_cli(&cli).is_err(),
                    "{command} {flag} must be rejected"
                );
            }
        }
    }
}

async fn launch_target(
    cli: &Cli,
    store: &ConfigStore,
    config: &Config,
    catalog: &BuiltinCatalog,
    target: &str,
) -> Result<()> {
    let device = selected_device(cli).await?;
    if !cli.physical {
        require_virtual_display(&device).await?;
    }
    let label = launch::launch_app(
        &device,
        launch::AppLaunchOptions {
            config_store: store,
            config,
            catalog,
            query: target,
            physical: cli.physical,
            launch_mode: None,
            cli_overrides: &LaunchOverrides::from(cli),
            record: false,
        },
    )
    .await?;
    write_stdout(format!("Started {} on {}\n", label, device.display_name())).await?;
    Ok(())
}

async fn selected_device(cli: &Cli) -> Result<Device> {
    let devices = device::list_devices().await?;
    device::select_device(&devices, cli.serial.as_deref()).await
}

async fn require_virtual_display(device: &Device) -> Result<()> {
    let capabilities = device::capabilities(device).await;
    if !capabilities.virtual_display {
        return Err(PhoneError::Unsupported(format!(
            "{} does not advertise the scrcpy/Android virtual-display capabilities",
            device.display_name()
        )));
    }
    Ok(())
}

async fn list_devices() -> Result<()> {
    let devices = device::list_devices().await?;
    if devices.is_empty() {
        write_stdout("No ADB devices found.\n").await?;
        return Ok(());
    }
    for device in devices {
        write_stdout(format!(
            "{}\t{}\t{}\n",
            device.state,
            device.serial,
            device.display_name()
        ))
        .await?;
    }
    Ok(())
}

async fn cleanup() -> Result<()> {
    let devices = device::ready_devices().await?;
    process::cleanup_all_devices(&devices).await?;
    write_stdout(format!(
        "Cleanup succeeded on {} ready device(s).\n",
        devices.len()
    ))
    .await?;
    Ok(())
}

async fn install_command(cli: &Cli, path: &Path, allow_system: bool, update: bool) -> Result<()> {
    let device = selected_device(cli).await?;
    let prepared = package::prepare_install(path).await?;
    print_scan_summary(&prepared).await?;
    for metadata in &prepared.packages {
        ensure_system_allowed(&device, &metadata.package, allow_system).await?;
    }
    let action = if update { "Update" } else { "Install" };
    if !confirm(&format!("{action} this scanned APK set? [y/N] ")).await? {
        write_stdout(format!("{action} cancelled.\n")).await?;
        return Ok(());
    }
    let packages = unique_packages(
        prepared
            .packages
            .iter()
            .map(|metadata| metadata.package.as_str()),
    );
    for package in packages {
        process::stop_for_package(package).await?;
    }
    let report = package::install_prepared(&device, prepared).await?;
    write_stdout(format!("{action} succeeded: {}\n", report.output)).await?;
    Ok(())
}

#[derive(Clone, Copy)]
enum PackageChange<'a> {
    Uninstall,
    ClearData,
    Grant(&'a str),
    Revoke(&'a str),
}

async fn package_change_command(
    cli: &Cli,
    config: &Config,
    catalog: &BuiltinCatalog,
    target: &str,
    allow_system: bool,
    change: PackageChange<'_>,
) -> Result<()> {
    let device = selected_device(cli).await?;
    let package = package::resolve_exact_target(&device, config, catalog, target).await?;
    ensure_system_allowed(&device, &package, allow_system).await?;
    let description = match change {
        PackageChange::Uninstall => format!("Uninstall {package}? [y/N] "),
        PackageChange::ClearData => format!("Clear data for {package}? [y/N] "),
        PackageChange::Grant(permission) => format!("Grant {permission} to {package}? [y/N] "),
        PackageChange::Revoke(permission) => format!("Revoke {permission} from {package}? [y/N] "),
    };
    if !confirm(&description).await? {
        write_stdout("Package change cancelled.\n").await?;
        return Ok(());
    }
    process::stop_for_package(&package).await?;
    let output = match change {
        PackageChange::Uninstall => package::uninstall(&device, &package).await?,
        PackageChange::ClearData => package::clear_data(&device, &package).await?,
        PackageChange::Grant(permission) => package::grant(&device, &package, permission).await?,
        PackageChange::Revoke(permission) => package::revoke(&device, &package, permission).await?,
    };
    write_stdout(format!("Package operation succeeded: {output}\n")).await?;
    Ok(())
}

async fn inspect_permissions(
    cli: &Cli,
    config: &Config,
    catalog: &BuiltinCatalog,
    target: &str,
) -> Result<()> {
    let device = selected_device(cli).await?;
    let package = package::resolve_exact_target(&device, config, catalog, target).await?;
    let info = package::inspect_package(&device, &package).await?;
    write_stdout(format!("Package: {}\n", info.package)).await?;
    write_stdout(format!(
        "Version: {}\n",
        info.version_name.as_deref().unwrap_or("unknown")
    ))
    .await?;
    write_stdout(format!(
        "Version code: {}\n",
        info.version_code.as_deref().unwrap_or("unknown")
    ))
    .await?;
    write_stdout(format!("Permissions ({}):\n", info.permissions.len())).await?;
    for permission in info.permissions {
        write_stdout(format!("  {permission}\n")).await?;
    }
    Ok(())
}

async fn ensure_system_allowed(device: &Device, package: &str, allow_system: bool) -> Result<()> {
    if package::is_system_package(device, package).await? && !allow_system {
        return Err(PhoneError::Device(format!(
            "{package} is a system package; repeat with --system to change it"
        )));
    }
    Ok(())
}

fn unique_packages<'a>(packages: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen = BTreeSet::new();
    packages.filter(|package| seen.insert(*package)).collect()
}

async fn print_scan_summary(prepared: &package::PreparedInstall) -> Result<()> {
    write_stdout("Scan passed (local ClamAV; no APK upload). Files:\n").await?;
    for metadata in &prepared.packages {
        write_stdout(format!(
            "  {} -> {} ({}, signer: {}, permissions: {})\n",
            metadata.path,
            metadata.package,
            metadata.sha256,
            metadata.signer,
            metadata.permissions.len()
        ))
        .await?;
    }
    let warning_permissions = [
        "android.permission.ACCESS_FINE_LOCATION",
        "android.permission.READ_SMS",
        "android.permission.RECEIVE_SMS",
        "android.permission.RECORD_AUDIO",
        "android.permission.REQUEST_INSTALL_PACKAGES",
        "android.permission.SYSTEM_ALERT_WINDOW",
    ];
    for metadata in &prepared.packages {
        let warnings = metadata
            .permissions
            .iter()
            .filter(|permission| warning_permissions.contains(&permission.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        if !warnings.is_empty() {
            write_stdout(format!(
                "  warning {} requests: {}\n",
                metadata.package,
                warnings.join(", ")
            ))
            .await?;
        }
    }
    Ok(())
}

async fn write_stdout(text: impl AsRef<[u8]>) -> Result<()> {
    let mut stdout = tokio::io::stdout();
    stdout.write_all(text.as_ref()).await?;
    stdout.flush().await?;
    Ok(())
}

async fn confirm(prompt: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(PhoneError::Device(
            "package changes require an interactive y/N confirmation".to_owned(),
        ));
    }
    let mut stdout = tokio::io::stdout();
    stdout.write_all(prompt.as_bytes()).await?;
    stdout.flush().await?;
    let mut input = String::new();
    BufReader::new(tokio::io::stdin())
        .read_line(&mut input)
        .await?;
    Ok(matches!(
        input.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

async fn confirm_power(prompt: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(PhoneError::Device(
            "power actions require an interactive Y/n confirmation".to_owned(),
        ));
    }
    let mut stdout = tokio::io::stdout();
    stdout.write_all(prompt.as_bytes()).await?;
    stdout.flush().await?;
    let mut input = String::new();
    BufReader::new(tokio::io::stdin())
        .read_line(&mut input)
        .await?;
    Ok(matches!(
        input.trim().to_ascii_lowercase().as_str(),
        "" | "y" | "yes"
    ))
}
