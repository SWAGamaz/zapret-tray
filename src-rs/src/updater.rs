use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::config::AppConfig;
use crate::engine::ZapretEngine;
use crate::lists::ListManager;
use crate::winutil::{read_windows_system_proxy, CREATE_NO_WINDOW};

pub const DEFAULT_CORE_REPO: &str = "Flowseal/zapret-discord-youtube";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct ReleaseCheckResult {
    pub success: bool,
    pub local_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub asset_url: Option<String>,
    pub asset_name: Option<String>,
    pub expected_size: u64,
    pub expected_sha256: Option<String>,
    pub message: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

/// Hardened GitHub Releases updater (inspired by confeden/AI-Unlocker):
/// - ETag (If-None-Match -> 304 Not Modified)
/// - Rate-limit fallback via HEAD https://github.com/{repo}/releases/latest Location header
/// - Direct-first with Windows system proxy fallback
/// - Semantic version comparison (skipping draft/prerelease)
/// - Exact file size + magic bytes (PK / MZ) + SHA-256 verification
pub struct GitHubUpdater {
    core_dir: PathBuf,
    list_manager: ListManager,
    cache: Mutex<(Option<String>, Option<ReleaseCheckResult>)>,
}

impl GitHubUpdater {
    pub fn new(core_dir: PathBuf, list_manager: ListManager) -> Self {
        Self {
            core_dir,
            list_manager,
            cache: Mutex::new((None, None)),
        }
    }

    pub fn is_core_installed(&self) -> bool {
        self.core_dir.join("bin\\winws2.exe").is_file()
            || self.core_dir.join("bin\\winws.exe").is_file()
    }

    pub fn local_core_version(&self) -> String {
        for p in [
            self.core_dir.join(".core-version"),
            self.core_dir.join(".service\\version.txt"),
        ] {
            if let Ok(s) = fs::read_to_string(p) {
                let v = s.trim().to_string();
                if !v.is_empty() {
                    return v;
                }
            }
        }

        if let Ok(bat) = fs::read_to_string(self.core_dir.join("service.bat")) {
            for line in bat.lines().take(25) {
                let lower = line.to_ascii_lowercase();
                if let Some(idx) = lower.find("local_version=") {
                    let rest = &line[idx + "local_version=".len()..];
                    let ver = rest.trim().trim_end_matches('"').trim();
                    if !ver.is_empty() {
                        return ver.to_string();
                    }
                }
            }
        }

        if self.is_core_installed() {
            "unknown".to_string()
        } else {
            "не установлено".to_string()
        }
    }

    pub fn check_core_update(&self, repo_override: &str) -> ReleaseCheckResult {
        let repo = if repo_override.trim().is_empty() {
            DEFAULT_CORE_REPO
        } else {
            repo_override.trim()
        };
        let local_ver = self.local_core_version();
        let installed = self.is_core_installed();

        let (etag, cached) = {
            let g = self.cache.lock().unwrap();
            g.clone()
        };

        match fetch_latest_release(repo, ".zip", etag.as_deref()) {
            FetchOutcome::NotModified => {
                if let Some(mut c) = cached {
                    let avail = !installed
                        || c.latest_version
                            .as_deref()
                            .is_some_and(|v| is_newer_version(v, &local_ver));
                    c.local_version = local_ver.clone();
                    c.update_available = avail;
                    c.message = format_core_msg(installed, avail, &local_ver, c.latest_version.as_deref());
                    return c;
                }
            }
            FetchOutcome::Ok(mut rel, next_etag) => {
                let avail = !installed
                    || rel
                        .latest_version
                        .as_deref()
                        .is_some_and(|v| is_newer_version(v, &local_ver));
                rel.local_version = local_ver.clone();
                rel.update_available = avail;
                rel.message = format_core_msg(installed, avail, &local_ver, rel.latest_version.as_deref());

                if let Ok(mut g) = self.cache.lock() {
                    *g = (next_etag, Some(rel.clone()));
                }
                return rel;
            }
            FetchOutcome::Err(e) => {
                return ReleaseCheckResult {
                    success: false,
                    local_version: local_ver,
                    latest_version: None,
                    update_available: false,
                    asset_url: None,
                    asset_name: None,
                    expected_size: 0,
                    expected_sha256: None,
                    message: format!("Не удалось связаться с GitHub: {e}"),
                };
            }
        }

        ReleaseCheckResult {
            success: false,
            local_version: local_ver,
            latest_version: None,
            update_available: false,
            asset_url: None,
            asset_name: None,
            expected_size: 0,
            expected_sha256: None,
            message: "Не удалось получить релиз с GitHub.".to_string(),
        }
    }

    pub fn download_and_install_core(
        &self,
        config: &AppConfig,
        engine: &ZapretEngine,
        mut on_progress: impl FnMut(u8, &str),
    ) -> (bool, String) {
        on_progress(0, "Проверка обновлений…");
        let check = self.check_core_update(&config.core_git_hub_repo);
        let Some(url) = check.asset_url.as_deref() else {
            return (false, check.message);
        };

        let parent = self
            .core_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let nonce = unique_nonce();
        let temp_zip = std::env::temp_dir().join(format!("zapret_core_{nonce}.zip"));
        let mut staging_dir = parent.join(format!("core._staging_{nonce}"));
        let backup_old = parent.join(format!("core._old_{nonce}"));

        // Preserve user lists in memory
        let mut preserved: Vec<(&str, Vec<u8>)> = Vec::new();
        for name in [
            "list-general-user.txt",
            "list-exclude-user.txt",
            "ipset-exclude-user.txt",
        ] {
            let p = self.core_dir.join("lists").join(name);
            if let Ok(bytes) = fs::read(&p) {
                preserved.push((name, bytes));
            }
        }

        let res = (|| -> Result<String, String> {
            let asset_label = check.asset_name.as_deref().unwrap_or("архива");
            on_progress(5, &format!("Загрузка {asset_label}…"));
            let tag_label = check.latest_version.as_deref().unwrap_or("");
            download_file_with_proxy_fallback(url, &temp_zip, check.expected_size, |done, total| {
                if total > 0 {
                    let pct = (5 + (done.saturating_mul(70) / total).min(70)) as u8;
                    on_progress(pct, &format!("Загрузка {tag_label}: {pct}%"));
                }
            })?;

            on_progress(76, "Проверка целостности SHA-256…");
            verify_downloaded_package(
                &temp_zip,
                &[0x50, 0x4B],
                check.expected_size,
                check.expected_sha256.as_deref(),
            )?;

            on_progress(80, "Распаковка обновления…");
            extract_zip(&temp_zip, &staging_dir)?;

            let root = locate_extracted_root(&staging_dir);
            if !root.join("bin\\winws2.exe").is_file() && !root.join("bin\\winws.exe").is_file() {
                return Err("Архив с GitHub не содержит bin\\winws2.exe.".to_string());
            }

            if root != staging_dir {
                let flat = parent.join(format!("core._flat_{nonce}"));
                fs::rename(&root, &flat).map_err(|e| format!("Ошибка распаковки: {e}"))?;
                let _ = fs::remove_dir_all(&staging_dir);
                staging_dir = flat;
            }

            if let Some(ver) = check.latest_version.as_deref() {
                let _ = fs::write(staging_dir.join(".core-version"), ver.as_bytes());
            }

            on_progress(88, "Остановка обхода и замена файлов…");
            engine.stop(true);
            std::thread::sleep(Duration::from_millis(350));

            let had_old = self.core_dir.exists();
            let mut moved_old = false;
            if had_old {
                for _ in 0..6 {
                    if fs::rename(&self.core_dir, &backup_old).is_ok() {
                        moved_old = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(350));
                }
            }

            if !had_old || moved_old {
                if let Err(e) = fs::rename(&staging_dir, &self.core_dir) {
                    if moved_old && backup_old.exists() && !self.core_dir.exists() {
                        let _ = fs::rename(&backup_old, &self.core_dir);
                    }
                    return Err(format!("Не удалось переместить ядро: {e}"));
                }
            } else {
                // Fallback when Explorer or kernel holds a handle on core_dir: copy files in place
                copy_dir_overwrite(&staging_dir, &self.core_dir)
                    .map_err(|e| format!("Не удалось обновить файлы в папке core: {e}"))?;
            }

            on_progress(95, "Восстановление списков доменов…");
            let _ = fs::create_dir_all(self.core_dir.join("lists"));
            for (name, bytes) in &preserved {
                let _ = fs::write(self.core_dir.join("lists").join(name), bytes);
            }
            self.list_manager.sync_for_config(config);

            if let Ok(mut g) = self.cache.lock() {
                *g = (None, None);
            }

            on_progress(100, "Обновление установлено");
            Ok(format!("Версия {APP_VERSION} · актуальна"))
        })();

        let _ = fs::remove_file(&temp_zip);
        let _ = fs::remove_dir_all(&staging_dir);
        let _ = fs::remove_dir_all(&backup_old);

        match res {
            Ok(msg) => (true, msg),
            Err(e) => (false, e),
        }
    }

    pub fn check_app_update(&self, app_repo: &str) -> ReleaseCheckResult {
        if app_repo.trim().is_empty() {
            return ReleaseCheckResult {
                success: false,
                local_version: APP_VERSION.to_string(),
                latest_version: None,
                update_available: false,
                asset_url: None,
                asset_name: None,
                expected_size: 0,
                expected_sha256: None,
                message: "Репозиторий приложения не задан.".to_string(),
            };
        }

        match fetch_latest_release(app_repo.trim(), ".exe", None) {
            FetchOutcome::Ok(mut rel, _) => {
                let avail = rel.asset_url.is_some()
                    && rel
                        .latest_version
                        .as_deref()
                        .is_some_and(|v| is_newer_version(v, APP_VERSION));
                rel.local_version = APP_VERSION.to_string();
                rel.update_available = avail;
                rel.message = if avail {
                    let clean = rel
                        .latest_version
                        .as_deref()
                        .unwrap_or("")
                        .trim_start_matches(['v', 'V']);
                    format!("Доступна версия {clean}")
                } else {
                    format!("Версия {APP_VERSION} · актуальна")
                };
                rel
            }
            _ => ReleaseCheckResult {
                success: false,
                local_version: APP_VERSION.to_string(),
                latest_version: None,
                update_available: false,
                asset_url: None,
                asset_name: None,
                expected_size: 0,
                expected_sha256: None,
                message: "Не удалось проверить обновление приложения.".to_string(),
            },
        }
    }

    pub fn apply_app_self_update(
        &self,
        release: &ReleaseCheckResult,
        engine: &ZapretEngine,
        mut on_progress: impl FnMut(u8, &str),
    ) -> (bool, String) {
        let Ok(current_exe) = std::env::current_exe() else {
            return (false, "Не удалось определить путь ZapretTray.exe.".to_string());
        };
        let Some(url) = release.asset_url.as_deref() else {
            return (false, "Ссылка на обновление отсутствует.".to_string());
        };

        let staged = current_exe.with_extension("exe.new");
        let helper = std::env::temp_dir().join(format!("zapret_upd_{}.cmd", unique_nonce()));

        on_progress(10, "Загрузка обновления…");
        if let Err(e) = download_file_with_proxy_fallback(url, &staged, release.expected_size, |done, total| {
            if total > 0 {
                let pct = (10 + (done.saturating_mul(80) / total).min(80)) as u8;
                on_progress(pct, &format!("Загрузка обновления: {pct}%"));
            }
        }) {
            let _ = fs::remove_file(&staged);
            return (false, e);
        }

        if let Err(e) = verify_downloaded_package(
            &staged,
            &[0x4D, 0x5A],
            release.expected_size,
            release.expected_sha256.as_deref(),
        ) {
            let _ = fs::remove_file(&staged);
            return (false, e);
        }

        engine.stop(true);
        let pid = std::process::id();
        let script = format!(
            "@echo off\r\n:wait\r\ntasklist /FI \"PID eq {pid}\" 2>nul | find \"{pid}\" >nul\r\nif not errorlevel 1 (\r\n  timeout /t 1 /nobreak >nul\r\n  goto wait\r\n)\r\nmove /y \"{}\" \"{}\" >nul\r\nstart \"\" \"{}\"\r\ndel \"%~f0\"\r\n",
            staged.to_string_lossy(),
            current_exe.to_string_lossy(),
            current_exe.to_string_lossy(),
        );
        if let Err(e) = fs::write(&helper, script.as_bytes()) {
            let _ = fs::remove_file(&staged);
            return (false, format!("Ошибка скрипта обновления: {e}"));
        }

        let _ = Command::new("cmd.exe")
            .args(["/c", &helper.to_string_lossy()])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();

        (true, "Перезапуск для завершения обновления…".to_string())
    }
}

enum FetchOutcome {
    Ok(ReleaseCheckResult, Option<String>),
    NotModified,
    Err(String),
}

fn build_agent(timeout_secs: u64, redirects: u32, proxy_url: Option<&str>) -> ureq::Agent {
    let mut b = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(timeout_secs))
        .redirects(redirects)
        .user_agent(&format!("ZapretTray/{APP_VERSION}"));
    if let Some(p) = proxy_url {
        let normalized = if p.contains("://") {
            p.to_string()
        } else {
            format!("http://{p}")
        };
        if let Ok(proxy) = ureq::Proxy::new(&normalized) {
            b = b.proxy(proxy);
        }
    }
    b.build()
}

fn proxy_attempts() -> Vec<Option<String>> {
    let mut list = vec![None];
    if let Some(sys) = read_windows_system_proxy() {
        list.push(Some(sys));
    }
    list
}

fn fetch_latest_release(repo: &str, asset_ext: &str, etag: Option<&str>) -> FetchOutcome {
    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut last_err = String::new();

    for proxy in proxy_attempts() {
        let agent = build_agent(10, 5, proxy.as_deref());
        let mut req = agent
            .get(&api_url)
            .set("Accept", "application/vnd.github+json");
        if let Some(tag) = etag {
            req = req.set("If-None-Match", tag);
        }

        match req.call() {
            Ok(resp) => {
                if resp.status() == 304 {
                    return FetchOutcome::NotModified;
                }
                let next_etag = resp.header("ETag").map(str::to_string);
                if let Ok(body) = resp.into_string() {
                    if let Some(parsed) = parse_release_json(&body, asset_ext) {
                        return FetchOutcome::Ok(parsed, next_etag);
                    }
                }
            }
            Err(ureq::Error::Status(304, _)) => return FetchOutcome::NotModified,
            Err(ureq::Error::Status(code @ (403 | 429), _)) => {
                if let Some(fb) = fetch_tag_via_redirect(repo, asset_ext, proxy.as_deref()) {
                    return FetchOutcome::Ok(fb, None);
                }
                last_err = format!("GitHub API HTTP {code}");
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
    }

    // Last resort: web redirect fallback without API
    for proxy in proxy_attempts() {
        if let Some(fb) = fetch_tag_via_redirect(repo, asset_ext, proxy.as_deref()) {
            return FetchOutcome::Ok(fb, None);
        }
    }

    FetchOutcome::Err(last_err)
}

fn fetch_tag_via_redirect(repo: &str, asset_ext: &str, proxy: Option<&str>) -> Option<ReleaseCheckResult> {
    let agent = build_agent(8, 0, proxy);
    let url = format!("https://github.com/{repo}/releases/latest");
    let resp = match agent.head(&url).call() {
        Ok(r) => r,
        Err(ureq::Error::Status(301 | 302 | 303 | 307 | 308, r)) => r,
        Err(_) => return None,
    };

    let loc = resp.header("Location")?;
    let marker = "/releases/tag/";
    let idx = loc.find(marker)?;
    let tag = loc[idx + marker.len()..].trim_matches('/').to_string();
    if tag.is_empty() {
        return None;
    }

    let asset_name = if asset_ext.eq_ignore_ascii_case(".zip") {
        format!(
            "zapret-discord-youtube-{}.zip",
            tag.trim_start_matches(['v', 'V'])
        )
    } else {
        "ZapretTray.exe".to_string()
    };

    Some(ReleaseCheckResult {
        success: true,
        local_version: String::new(),
        latest_version: Some(tag.clone()),
        update_available: false,
        asset_url: Some(format!("https://github.com/{repo}/releases/download/{tag}/{asset_name}")),
        asset_name: Some(asset_name),
        expected_size: 0,
        expected_sha256: None,
        message: String::new(),
    })
}

fn parse_release_json(json: &str, asset_ext: &str) -> Option<ReleaseCheckResult> {
    let dto: GhRelease = serde_json::from_str(json).ok()?;
    if dto.draft || dto.prerelease {
        return None;
    }
    let tag = dto.tag_name?.trim().to_string();
    if tag.is_empty() {
        return None;
    }

    let asset = dto.assets.into_iter().find(|a| {
        a.name
            .to_ascii_lowercase()
            .ends_with(&asset_ext.to_ascii_lowercase())
            && !a.browser_download_url.is_empty()
    })?;

    let sha256 = asset.digest.as_deref().and_then(|d| {
        let hex = d.strip_prefix("sha256:")?.trim();
        (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hex.to_string())
    });

    Some(ReleaseCheckResult {
        success: true,
        local_version: String::new(),
        latest_version: Some(tag),
        update_available: false,
        asset_url: Some(asset.browser_download_url),
        asset_name: Some(asset.name),
        expected_size: asset.size,
        expected_sha256: sha256,
        message: String::new(),
    })
}

pub fn download_string_with_proxy_fallback(url: &str, timeout_secs: u64) -> Result<String, String> {
    let mut last_err = String::new();
    for proxy in proxy_attempts() {
        let agent = build_agent(timeout_secs, 5, proxy.as_deref());
        match agent.get(url).call() {
            Ok(resp) => match resp.into_string() {
                Ok(text) => return Ok(text),
                Err(e) => last_err = e.to_string(),
            },
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(last_err)
}

fn download_file_with_proxy_fallback(
    url: &str,
    dest: &Path,
    expected_size: u64,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<(), String> {
    let mut last_err = String::new();
    for proxy in proxy_attempts() {
        let _ = fs::remove_file(dest);
        let agent = build_agent(120, 8, proxy.as_deref());
        match agent.get(url).call() {
            Ok(resp) => {
                let total = resp
                    .header("Content-Length")
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(expected_size);
                let mut reader = resp.into_reader();
                let mut file = File::create(dest).map_err(|e| format!("Ошибка создания файла: {e}"))?;
                let mut buf = [0u8; 32 * 1024];
                let mut downloaded = 0u64;
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            file.write_all(&buf[..n])
                                .map_err(|e| format!("Ошибка записи: {e}"))?;
                            downloaded += n as u64;
                            on_progress(downloaded, total);
                        }
                        Err(e) => {
                            last_err = e.to_string();
                            break;
                        }
                    }
                }
                if last_err.is_empty() && downloaded > 0 {
                    file.flush().map_err(|e| e.to_string())?;
                    return Ok(());
                }
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!("Не удалось скачать файл: {last_err}"))
}

pub fn verify_downloaded_package(
    path: &Path,
    expected_magic: &[u8; 2],
    expected_size: u64,
    expected_sha256: Option<&str>,
) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| format!("Файл не найден: {e}"))?;
    if meta.len() < 2 {
        return Err("Скачанный файл пуст.".to_string());
    }
    if expected_size > 0 && meta.len() != expected_size {
        return Err(format!(
            "Не совпал размер файла ({} вместо {} байт).",
            meta.len(),
            expected_size
        ));
    }

    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut header = [0u8; 2];
    file.read_exact(&mut header)
        .map_err(|_| "Не удалось прочитать заголовок файла.".to_string())?;
    if &header != expected_magic {
        return Err("Неверная сигнатура скачанного файла.".to_string());
    }

    if let Some(want_hex) = expected_sha256 {
        let mut sha = Sha256::new();
        sha.update(header);
        io::copy(&mut file, &mut sha).map_err(|e| e.to_string())?;
        let actual = hex::encode(sha.finalize());
        if !actual.eq_ignore_ascii_case(want_hex) {
            return Err("Ошибка проверки контрольной суммы SHA-256.".to_string());
        }
    }

    Ok(())
}

pub fn is_newer_version(remote: &str, local: &str) -> bool {
    match (parse_version_parts(remote), parse_version_parts(local)) {
        (Some(r), Some(l)) => r > l,
        _ => {
            let a = remote.trim().trim_start_matches(['v', 'V']);
            let b = local.trim().trim_start_matches(['v', 'V']);
            !a.eq_ignore_ascii_case(b)
        }
    }
}

fn parse_version_parts(v: &str) -> Option<[u64; 4]> {
    let clean = v.trim().trim_start_matches(['v', 'V']);
    let mut parts = [0u64; 4];
    let mut count = 0;
    for tok in clean.split(['.', '_', '-']).filter(|s| !s.is_empty()) {
        if count >= 4 {
            break;
        }
        parts[count] = tok.parse::<u64>().ok()?;
        count += 1;
    }
    (count > 0).then_some(parts)
}

fn extract_zip(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let file = File::open(zip_path).map_err(|e| format!("Ошибка открытия zip: {e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("Повреждённый zip: {e}"))?;
    fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let Some(rel_path) = entry.enclosed_name() else {
            continue;
        };
        let out_path = dest_dir.join(rel_path);
        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut out = File::create(&out_path).map_err(|e| e.to_string())?;
            io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn locate_extracted_root(dir: &Path) -> PathBuf {
    if dir.join("bin").is_dir() {
        return dir.to_path_buf();
    }
    if let Ok(entries) = fs::read_dir(dir) {
        let subdirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        if subdirs.len() == 1 && subdirs[0].join("bin").is_dir() {
            return subdirs[0].clone();
        }
    }
    dir.to_path_buf()
}

fn format_core_msg(installed: bool, avail: bool, _local: &str, latest: Option<&str>) -> String {
    let latest_s = latest.unwrap_or("").trim_start_matches(['v', 'V']);
    if !installed {
        return "Требуется загрузка файлов".to_string();
    }
    if avail {
        format!("Доступно обновление {latest_s}")
    } else {
        format!("Версия {APP_VERSION} · актуальна")
    }
}

fn copy_dir_overwrite(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_overwrite(&src_path, &dst_path)?;
        } else {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

fn unique_nonce() -> u64 {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    t ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9)
}
