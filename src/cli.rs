use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "phone",
    version,
    about = "Manage Android phones and scrcpy virtual desktops"
)]
pub struct Cli {
    /// Select an ADB device serial explicitly.
    #[arg(long, global = true, value_name = "SERIAL")]
    pub serial: Option<String>,

    /// Double virtual-display width and height.
    #[arg(long, global = true)]
    pub overres: bool,

    /// Use the selected DPI for the virtual display.
    #[arg(long, global = true)]
    pub oversize: bool,

    /// Override the capture frame-rate for this launch.
    #[arg(long, global = true, value_name = "FPS")]
    pub max_fps: Option<u16>,

    /// Override the scrcpy video bitrate for this launch.
    #[arg(long = "video-bit-rate", global = true, value_name = "RATE")]
    pub video_bitrate: Option<String>,

    /// Limit the capture dimensions for this launch.
    #[arg(long, global = true, value_name = "PIXELS")]
    pub max_size: Option<u32>,

    /// Start the scrcpy window fullscreen for this launch.
    #[arg(long, global = true)]
    pub fullscreen: bool,

    /// Keep the scrcpy window above other windows for this launch.
    #[arg(long = "always-on-top", global = true)]
    pub always_on_top: bool,

    /// Launch the target on the physical/default phone display.
    #[arg(long = "phone", global = true)]
    pub physical: bool,

    /// An app alias, package ID, or scrcpy-compatible ?prefix; uses the saved launch mode.
    #[arg(value_name = "TARGET")]
    pub target: Option<String>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Reboot the selected phone, optionally into recovery or bootloader mode.
    Reboot {
        #[arg(value_enum, default_value = "normal")]
        mode: RebootTarget,
    },
    /// Shut down the selected phone.
    Shutdown,
    /// Launch the phone's configured HOME app in a virtual display.
    Home,
    /// Mirror the physical/default display and stay attached.
    Screen,
    /// Alias for screen.
    Mirror,
    /// List ADB devices.
    Devices,
    /// Clean up matching scrcpy virtual-display processes on all phones.
    Cleanup,
    /// Sync launchable Android apps and their icons into the desktop menu.
    Sync,
    /// Scan and install one APK or a split APK directory.
    Install {
        path: PathBuf,
        #[arg(long)]
        system: bool,
    },
    /// Scan and update one APK or a split APK directory.
    Update {
        path: PathBuf,
        #[arg(long)]
        system: bool,
    },
    /// Uninstall a package by exact ID or configured alias.
    Uninstall {
        target: String,
        #[arg(long)]
        system: bool,
    },
    /// Clear package data.
    ClearData {
        target: String,
        #[arg(long)]
        system: bool,
    },
    /// Inspect package metadata and permissions.
    Permissions { target: String },
    /// Grant one runtime permission.
    Grant {
        target: String,
        permission: String,
        #[arg(long)]
        system: bool,
    },
    /// Revoke one runtime permission.
    Revoke {
        target: String,
        permission: String,
        #[arg(long)]
        system: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum RebootTarget {
    #[default]
    Normal,
    Recovery,
    Bootloader,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_is_no_longer_a_subcommand() {
        let cli = Cli::try_parse_from(["phone", "sessions"]).expect("sessions target parses");
        assert!(cli.command.is_none());
        assert_eq!(cli.target.as_deref(), Some("sessions"));
    }

    #[test]
    fn cleanup_command_remains_available() {
        assert!(matches!(
            Cli::try_parse_from(["phone", "cleanup"])
                .expect("cleanup command should parse")
                .command,
            Some(Command::Cleanup)
        ));
    }

    #[test]
    fn sync_command_remains_available() {
        assert!(matches!(
            Cli::try_parse_from(["phone", "sync"])
                .expect("sync command should parse")
                .command,
            Some(Command::Sync)
        ));
    }

    #[test]
    fn reboot_defaults_to_normal_and_accepts_explicit_modes() {
        for (args, expected) in [
            (vec!["phone", "reboot"], RebootTarget::Normal),
            (vec!["phone", "reboot", "normal"], RebootTarget::Normal),
            (vec!["phone", "reboot", "recovery"], RebootTarget::Recovery),
            (
                vec!["phone", "reboot", "bootloader"],
                RebootTarget::Bootloader,
            ),
        ] {
            let cli = Cli::try_parse_from(args).expect("reboot command should parse");
            assert!(matches!(cli.command, Some(Command::Reboot { mode }) if mode == expected));
        }
    }

    #[test]
    fn power_commands_accept_global_serial_before_or_after_the_subcommand() {
        for args in [
            vec!["phone", "--serial", "phone-a", "reboot"],
            vec!["phone", "reboot", "--serial", "phone-a"],
            vec!["phone", "--serial", "phone-a", "shutdown"],
            vec!["phone", "shutdown", "--serial", "phone-a"],
        ] {
            let cli = Cli::try_parse_from(args).expect("power command should parse");
            assert_eq!(cli.serial.as_deref(), Some("phone-a"));
            assert!(matches!(
                cli.command,
                Some(Command::Reboot { .. } | Command::Shutdown)
            ));
        }
    }
}
