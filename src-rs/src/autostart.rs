use std::fs;
use std::path::Path;

use crate::winutil::run_hidden_command;

pub const TASK_NAME: &str = "ZapretTrayAutostart";

pub fn is_enabled() -> bool {
    let (code, _) = run_hidden_command("schtasks.exe", &["/Query", "/TN", TASK_NAME], 3000);
    code == 0
}

pub fn set_enabled(enable: bool, exe_path: &Path) -> Result<(), String> {
    if !enable {
        let (code, out) = run_hidden_command("schtasks.exe", &["/Delete", "/TN", TASK_NAME, "/F"], 4000);
        if code == 0 || !is_enabled() {
            return Ok(());
        }
        return Err(format!("Не удалось удалить задачу автозапуска: {}", out.trim()));
    }

    let user = current_user_id();
    let exe_str = exe_path.to_string_lossy();
    let work_dir = exe_path
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".to_string());

    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Auto-starts ZapretTray in the system tray with elevated privileges for WinDivert.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
      <Delay>PT4S</Delay>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{cmd}</Command>
      <Arguments>--minimized</Arguments>
      <WorkingDirectory>{wd}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>"#,
        user = xml_escape(&user),
        cmd = xml_escape(&exe_str),
        wd = xml_escape(&work_dir),
    );

    // Task Scheduler requires UTF-16LE with BOM
    let mut utf16 = vec![0xFFu8, 0xFEu8];
    for u in xml.encode_utf16() {
        utf16.extend_from_slice(&u.to_le_bytes());
    }

    let temp_xml = std::env::temp_dir().join(format!("ZapretTray_Task_{}.xml", std::process::id()));
    fs::write(&temp_xml, &utf16).map_err(|e| format!("Ошибка записи XML: {e}"))?;

    let xml_path = temp_xml.to_string_lossy().into_owned();
    let (code, out) = run_hidden_command(
        "schtasks.exe",
        &["/Create", "/TN", TASK_NAME, "/XML", &xml_path, "/F"],
        5000,
    );
    let _ = fs::remove_file(&temp_xml);

    if code == 0 {
        Ok(())
    } else {
        Err(format!("Не удалось создать задачу автозапуска (код {code}): {}", out.trim()))
    }
}

fn current_user_id() -> String {
    let domain = std::env::var("USERDOMAIN").unwrap_or_default();
    let user = std::env::var("USERNAME").unwrap_or_default();
    if domain.is_empty() {
        user
    } else {
        format!("{domain}\\{user}")
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
