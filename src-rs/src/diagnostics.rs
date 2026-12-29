use std::path::Path;

use crate::dns;
use crate::winutil::{is_administrator, read_windows_system_proxy, run_hidden_command};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagSeverity {
    Ok,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct DiagnosticItem {
    pub title: String,
    pub detail: String,
    pub severity: DiagSeverity,
}

pub fn run_all(core_dir: &Path) -> Vec<DiagnosticItem> {
    let mut items = Vec::with_capacity(8);

    // 1. Admin privileges
    let admin = is_administrator();
    items.push(DiagnosticItem {
        title: "Права администратора".to_string(),
        detail: if admin {
            "Активны (WinDivert доступен)".to_string()
        } else {
            "Нет прав администратора — перезапустите от администратора".to_string()
        },
        severity: if admin { DiagSeverity::Ok } else { DiagSeverity::Error },
    });

    // 2. Core binaries
    let has_bin = core_dir.join("bin\\winws2.exe").is_file()
        && core_dir.join("bin\\WinDivert64.sys").is_file();
    items.push(DiagnosticItem {
        title: "Файлы ядра zapret2".to_string(),
        detail: if has_bin {
            "winws2.exe и WinDivert64.sys на месте".to_string()
        } else {
            "Нет winws2.exe или WinDivert64.sys (проверьте антивирус или скачайте с GitHub)".to_string()
        },
        severity: if has_bin { DiagSeverity::Ok } else { DiagSeverity::Error },
    });

    // 3. Install path
    let path_str = core_dir.to_string_lossy();
    let has_cyrillic = path_str.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c));
    let in_onedrive = path_str.to_ascii_lowercase().contains("onedrive");
    items.push(DiagnosticItem {
        title: "Путь установки".to_string(),
        detail: if has_cyrillic || in_onedrive {
            format!("Нежелательный путь ({path_str}) — лучше без кириллицы")
        } else {
            format!("{path_str} (чистый ASCII путь)")
        },
        severity: if has_cyrillic || in_onedrive {
            DiagSeverity::Warning
        } else {
            DiagSeverity::Ok
        },
    });

    // 4. BFE service
    let (_, bfe_out) = run_hidden_command("sc.exe", &["query", "BFE"], 2500);
    let bfe_ok = bfe_out.to_ascii_uppercase().contains("RUNNING");
    items.push(DiagnosticItem {
        title: "Служба BFE (Base Filtering Engine)".to_string(),
        detail: if bfe_ok {
            "Запущена".to_string()
        } else {
            "Остановлена — без BFE перехват WinDivert не работает".to_string()
        },
        severity: if bfe_ok { DiagSeverity::Ok } else { DiagSeverity::Error },
    });

    // 5. System WinINET proxy
    match read_windows_system_proxy() {
        Some(srv) => items.push(DiagnosticItem {
            title: "Системный прокси (WinINET)".to_string(),
            detail: format!("Включён ({srv}) — может мешать обходу или играм"),
            severity: DiagSeverity::Warning,
        }),
        None => items.push(DiagnosticItem {
            title: "Системный прокси (WinINET)".to_string(),
            detail: "Отключён (чистое соединение)".to_string(),
            severity: DiagSeverity::Ok,
        }),
    }

    // 6. WinHTTP proxy (key cause of WARDOGS Error 1147405308)
    let (_, wh_out) = run_hidden_command("netsh.exe", &["winhttp", "show", "proxy"], 2500);
    let has_wh = looks_like_ip_port(&wh_out);
    items.push(DiagnosticItem {
        title: "WinHTTP прокси (WARDOGS / Steam)".to_string(),
        detail: if has_wh {
            "Задан WinHTTP прокси — нажмите «Сбросить WinHTTP»".to_string()
        } else {
            "Прямой доступ (прокси не задан)".to_string()
        },
        severity: if has_wh { DiagSeverity::Warning } else { DiagSeverity::Ok },
    });

    // 7. Windows DoH
    let doh_ok = dns::is_windows_doh_enabled();
    items.push(DiagnosticItem {
        title: "Безопасный DNS (DoH)".to_string(),
        detail: if doh_ok {
            "Включён встроенный DoH в Windows".to_string()
        } else {
            "В Windows DoH не задан — нажмите «Включить DoH» ниже".to_string()
        },
        severity: if doh_ok { DiagSeverity::Ok } else { DiagSeverity::Warning },
    });

    // 8. Conflicting services
    let conflicts = find_conflicting_services();
    items.push(DiagnosticItem {
        title: "Конфликтующие службы".to_string(),
        detail: if conflicts.is_empty() {
            "Конфликтов не обнаружено".to_string()
        } else {
            format!("Найдены: {}", conflicts.join(", "))
        },
        severity: if conflicts.is_empty() {
            DiagSeverity::Ok
        } else {
            DiagSeverity::Warning
        },
    });

    items
}

pub fn reset_winhttp_proxy() -> (bool, String) {
    let (code, _) = run_hidden_command("netsh.exe", &["winhttp", "reset", "proxy"], 4000);
    let _ = run_hidden_command("ipconfig.exe", &["/flushdns"], 4000);
    if code == 0 {
        (true, "WinHTTP прокси сброшен, кэш DNS очищен.".to_string())
    } else {
        (false, "Не удалось сбросить WinHTTP прокси.".to_string())
    }
}

pub fn clean_conflicting_services() -> String {
    let mut removed = Vec::new();
    for svc in ["zapret", "GoodbyeDPI", "discordfix_zapret", "winws1", "WinDivert", "WinDivert14"] {
        let (q, _) = run_hidden_command("sc.exe", &["query", svc], 2000);
        if q == 0 {
            let _ = run_hidden_command("sc.exe", &["stop", svc], 3000);
            let _ = run_hidden_command("sc.exe", &["delete", svc], 3000);
            removed.push(svc);
        }
    }
    if removed.is_empty() {
        "Лишних служб не найдено.".to_string()
    } else {
        format!("Очищены службы: {}.", removed.join(", "))
    }
}

fn find_conflicting_services() -> Vec<String> {
    let mut out = Vec::new();
    for svc in ["zapret", "GoodbyeDPI", "discordfix_zapret", "winws1", "AdguardSvc", "SmartByte", "TracSrvWrapper", "EPWD"] {
        let (code, text) = run_hidden_command("sc.exe", &["query", svc], 2000);
        if code == 0 && text.to_ascii_uppercase().contains("STATE") {
            let state = if text.to_ascii_uppercase().contains("RUNNING") {
                "running"
            } else {
                "installed"
            };
            out.push(format!("{svc} ({state})"));
        }
    }
    out
}

fn looks_like_ip_port(text: &str) -> bool {
    for tok in text.split_whitespace() {
        if let Some((ip, port)) = tok.split_once(':') {
            let octets: Vec<&str> = ip.split('.').collect();
            if octets.len() == 4
                && octets.iter().all(|o| o.parse::<u8>().is_ok())
                && port.trim_end_matches(';').parse::<u16>().is_ok()
            {
                return true;
            }
        }
    }
    false
}
