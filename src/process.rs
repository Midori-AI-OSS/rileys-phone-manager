use std::path::Path;
use std::time::Duration;

use tokio::fs;
use tokio::process::Command;
use tokio::time::sleep;

use crate::device::{Device, virtual_display_count};
use crate::error::{PhoneError, Result};

pub async fn process_alive(pid: u32) -> bool {
    pid > 1
        && fs::try_exists(Path::new(&format!("/proc/{pid}")))
            .await
            .unwrap_or(false)
}

pub async fn terminate_process(pid: u32) -> Result<()> {
    if pid <= 1 || pid == std::process::id() {
        return Err(PhoneError::Device(format!(
            "refusing to terminate process {pid}"
        )));
    }
    let _ = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .await;
    for _ in 0..30 {
        if !process_alive(pid).await {
            return Ok(());
        }
        sleep(Duration::from_millis(100)).await;
    }
    let _ = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status()
        .await;
    for _ in 0..10 {
        if !process_alive(pid).await {
            return Ok(());
        }
        sleep(Duration::from_millis(100)).await;
    }
    Err(PhoneError::Device(format!("process {pid} did not stop")))
}

pub async fn matching_virtual_scrcpy_pids() -> Result<Vec<u32>> {
    matching_scrcpy_pids("--new-display").await
}

pub async fn matching_package_scrcpy_pids(package: &str) -> Result<Vec<u32>> {
    matching_scrcpy_pids(&format!("--start-app={package}")).await
}

async fn matching_scrcpy_pids(marker: &str) -> Result<Vec<u32>> {
    let uid = current_uid().await;
    let output = Command::new("ps")
        .args(["-u", &uid, "-o", "pid=,args="])
        .output()
        .await?;
    if !output.status.success() {
        return Err(PhoneError::Device(
            "unable to inspect current scrcpy processes".to_owned(),
        ));
    }
    Ok(parse_scrcpy_pids(
        &String::from_utf8_lossy(&output.stdout),
        marker,
    ))
}

fn parse_scrcpy_pids(text: &str, marker: &str) -> Vec<u32> {
    let mut pids = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let mut fields = trimmed.splitn(2, char::is_whitespace);
        let Some(pid) = fields.next() else { continue };
        let Some(command) = fields.next() else {
            continue;
        };
        let Ok(pid) = pid.trim().parse::<u32>() else {
            continue;
        };
        if command
            .split_whitespace()
            .any(|field| field == "scrcpy" || field.ends_with("/scrcpy"))
            && command.split_whitespace().any(|field| {
                field == marker
                    || (!marker.contains('=') && field.starts_with(&format!("{marker}=")))
            })
        {
            pids.push(pid);
        }
    }
    pids.sort_unstable();
    pids.dedup();
    pids
}

pub fn parse_virtual_scrcpy_pids(text: &str) -> Vec<u32> {
    parse_scrcpy_pids(text, "--new-display")
}

pub fn parse_scrcpy_pids_for_package(text: &str, package: &str) -> Vec<u32> {
    parse_scrcpy_pids(text, &format!("--start-app={package}"))
}

pub async fn cleanup_all_devices(devices: &[Device]) -> Result<()> {
    if devices.is_empty() {
        return Err(PhoneError::Device("no ready ADB devices found".to_owned()));
    }
    for pid in matching_virtual_scrcpy_pids().await? {
        terminate_process(pid).await?;
    }
    sleep(Duration::from_millis(300)).await;
    let mut remaining = Vec::new();
    for device in devices {
        match virtual_display_count(device).await {
            Ok(count) if count > 0 => remaining.push(format!("{}: {count}", device.display_name())),
            Ok(_) => {}
            Err(error) => {
                return Err(PhoneError::Device(format!(
                    "{}: {error}",
                    device.display_name()
                )));
            }
        }
    }
    if remaining.is_empty() {
        Ok(())
    } else {
        Err(PhoneError::Device(format!(
            "secondary virtual displays remain ({})",
            remaining.join(", ")
        )))
    }
}

pub async fn stop_for_package(package: &str) -> Result<()> {
    for pid in matching_package_scrcpy_pids(package).await? {
        terminate_process(pid).await?;
    }
    Ok(())
}

async fn current_uid() -> String {
    fs::read_to_string("/proc/self/status")
        .await
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find(|line| line.starts_with("Uid:"))
                .and_then(|line| line.split_whitespace().nth(1))
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "0".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_matching_requires_an_exact_start_app_argument() {
        let pids = parse_scrcpy_pids_for_package(
            " 101 scrcpy --serial phone --start-app=com.example.app --new-display=1920x1080\n 102 scrcpy --start-app=com.example.application\n 103 scrcpy --start-app=com.example.app-extra\n 104 other --start-app=com.example.app\n",
            "com.example.app",
        );
        assert_eq!(pids, vec![101]);
    }

    #[test]
    fn virtual_display_matching_keeps_only_scrcpy_new_display_processes() {
        let pids = parse_virtual_scrcpy_pids(
            " 101 scrcpy --new-display=1920x1080\n 102 scrcpy --stay-awake\n 103 other --new-display=1920x1080\n",
        );
        assert_eq!(pids, vec![101]);
    }
}
