use std::path::{Path, PathBuf};

use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_READ,
};

use crate::winutil::{run_powershell_encoded, to_wide_null};

const BACKUP_FILE: &str = "dns-backup.json";

pub fn backup_path(base_dir: &Path) -> PathBuf {
    base_dir.join(BACKUP_FILE)
}

pub fn has_backup(base_dir: &Path) -> bool {
    backup_path(base_dir).is_file()
}

pub fn is_windows_doh_enabled() -> bool {
    let root_path = to_wide_null(
        r"SYSTEM\CurrentControlSet\Services\Dnscache\InterfaceSpecificParameters",
    );
    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, root_path.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let found = has_doh_flags_recursive(hkey, 0);
        RegCloseKey(hkey);
        found
    }
}

unsafe fn has_doh_flags_recursive(hkey: HKEY, depth: u32) -> bool {
    if depth > 4 {
        return false;
    }

    let val_name = to_wide_null("DohFlags");
    let mut reg_type = 0u32;
    let mut val = 0u64;
    let mut len = std::mem::size_of::<u64>() as u32;
    let rc = RegQueryValueExW(
        hkey,
        val_name.as_ptr(),
        std::ptr::null(),
        &mut reg_type,
        &mut val as *mut u64 as *mut u8,
        &mut len,
    );
    if rc == 0 && val > 0 {
        return true;
    }

    let mut idx = 0u32;
    let mut name_buf = [0u16; 256];
    loop {
        let mut name_len = name_buf.len() as u32;
        let rc = RegEnumKeyExW(
            hkey,
            idx,
            name_buf.as_mut_ptr(),
            &mut name_len,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        if rc != 0 {
            break;
        }
        idx += 1;

        let mut child: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(hkey, name_buf.as_ptr(), 0, KEY_READ, &mut child) == 0 {
            let found = has_doh_flags_recursive(child, depth + 1);
            RegCloseKey(child);
            if found {
                return true;
            }
        }
    }
    false
}

pub fn enable_windows11_doh(base_dir: &Path) -> (bool, String) {
    let bp = backup_path(base_dir).to_string_lossy().replace('\'', "''");
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$backupPath = '{bp}'
$adapters = @(Get-NetAdapter | Where-Object {{ $_.Status -eq 'Up' -and $_.HardwareInterface -eq $true }})
if ($adapters.Count -eq 0) {{ throw 'Нет активных физических адаптеров.' }}
if (!(Test-Path -LiteralPath $backupPath)) {{
    $backup = @()
    foreach ($a in $adapters) {{
        $ipKey = "HKLM:\SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\$($a.InterfaceGuid)"
        $staticNs = ''
        if (Test-Path -LiteralPath $ipKey) {{
            $staticNs = (Get-ItemProperty -LiteralPath $ipKey -Name NameServer -ErrorAction SilentlyContinue).NameServer
        }}
        $backup += [PSCustomObject]@{{
            InterfaceAlias = $a.Name
            InterfaceGuid  = $a.InterfaceGuid
            WasStatic      = -not [string]::IsNullOrWhiteSpace($staticNs)
            StaticServers  = if ($staticNs) {{ $staticNs }} else {{ '' }}
        }}
    }}
    $backup | ConvertTo-Json -Depth 3 | Set-Content -LiteralPath $backupPath -Encoding UTF8
}}
netsh dns add encryption server=8.8.8.8 dohtemplate=https://dns.google/dns-query autoupgrade=yes udpfallback=yes | Out-Null
netsh dns add encryption server=8.8.4.4 dohtemplate=https://dns.google/dns-query autoupgrade=yes udpfallback=yes | Out-Null
foreach ($a in $adapters) {{
    Set-DnsClientServerAddress -InterfaceIndex $a.ifIndex -ServerAddresses @('8.8.8.8','8.8.4.4')
    $baseKey = "HKLM:\SYSTEM\CurrentControlSet\Services\Dnscache\InterfaceSpecificParameters\$($a.InterfaceGuid)\DohInterfaceSettings\Doh"
    foreach ($ip in @('8.8.8.8','8.8.4.4')) {{
        $ipKey = Join-Path $baseKey $ip
        New-Item -Path $ipKey -Force | Out-Null
        Set-ItemProperty -Path $ipKey -Name 'DohFlags' -Value ([uint64]1) -Type QWord
        Set-ItemProperty -Path $ipKey -Name 'DohTemplate' -Value 'https://dns.google/dns-query' -Type String
    }}
}}
ipconfig /flushdns | Out-Null
Write-Output "OK:$($adapters.Count)""#
    );

    let (code, out) = run_powershell_encoded(&script, 12000);
    if code == 0 && out.contains("OK:") {
        (true, "DoH включён (Google 8.8.8.8 · бэкап DNS сохранён).".to_string())
    } else {
        let first = out.lines().find(|l| !l.trim().is_empty()).unwrap_or("ошибка");
        (false, format!("Не удалось включить DoH: {first}"))
    }
}

pub fn restore_dns(base_dir: &Path) -> (bool, String) {
    let bp = backup_path(base_dir).to_string_lossy().replace('\'', "''");
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$backupPath = '{bp}'
$restored = 0
if (Test-Path -LiteralPath $backupPath) {{
    $raw = Get-Content -LiteralPath $backupPath -Raw -Encoding UTF8 | ConvertFrom-Json
    foreach ($item in @($raw)) {{
        $a = Get-NetAdapter | Where-Object {{ $_.InterfaceGuid -eq $item.InterfaceGuid }} | Select-Object -First 1
        if ($a) {{
            if ($item.WasStatic -and -not [string]::IsNullOrWhiteSpace($item.StaticServers)) {{
                $addrs = $item.StaticServers -split '[,\s]+' | Where-Object {{ $_ }}
                Set-DnsClientServerAddress -InterfaceIndex $a.ifIndex -ServerAddresses $addrs
            }} else {{
                Set-DnsClientServerAddress -InterfaceIndex $a.ifIndex -ResetServerAddresses
            }}
            $dohBase = "HKLM:\SYSTEM\CurrentControlSet\Services\Dnscache\InterfaceSpecificParameters\$($a.InterfaceGuid)\DohInterfaceSettings\Doh"
            foreach ($ip in @('8.8.8.8','8.8.4.4')) {{
                $k = Join-Path $dohBase $ip
                if (Test-Path -LiteralPath $k) {{ Remove-Item -LiteralPath $k -Recurse -Force -ErrorAction SilentlyContinue }}
            }}
            $restored++
        }}
    }}
    Remove-Item -LiteralPath $backupPath -Force -ErrorAction SilentlyContinue
}} else {{
    foreach ($a in @(Get-NetAdapter | Where-Object {{ $_.Status -eq 'Up' -and $_.HardwareInterface -eq $true }})) {{
        Set-DnsClientServerAddress -InterfaceIndex $a.ifIndex -ResetServerAddresses
        $dohBase = "HKLM:\SYSTEM\CurrentControlSet\Services\Dnscache\InterfaceSpecificParameters\$($a.InterfaceGuid)\DohInterfaceSettings\Doh"
        foreach ($ip in @('8.8.8.8','8.8.4.4')) {{
            $k = Join-Path $dohBase $ip
            if (Test-Path -LiteralPath $k) {{ Remove-Item -LiteralPath $k -Recurse -Force -ErrorAction SilentlyContinue }}
        }}
        $restored++
    }}
}}
ipconfig /flushdns | Out-Null
Write-Output "RESTORED:$restored""#
    );

    let (code, out) = run_powershell_encoded(&script, 12000);
    if code == 0 && out.contains("RESTORED:") {
        (true, "Исходные настройки DNS восстановлены.".to_string())
    } else {
        let first = out.lines().find(|l| !l.trim().is_empty()).unwrap_or("ошибка");
        (false, format!("Не удалось откатить DNS: {first}"))
    }
}
