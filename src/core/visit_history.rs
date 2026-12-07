//! 浏览器 GitHub 访问记录
//!
//! 兼容 Chromium 内核（Edge、Chrome、Brave、Opera、Vivaldi、360、QQ、UC、搜狗、
//! 华为、猎豹、傲游、Yandex、Chromium、Arc 等）与 Firefox 内核（Firefox、
//! LibreWolf、Waterfox、Pale Moon、SeaMonkey、Zen、Floorp、Tor 等）浏览器的本地历史。
//!
//! 仅筛选可加速的 GitHub 域名（github.com、api.github.com、raw.githubusercontent.com、
//! codeload.github.com 等），合并去重后写入本机数据目录的 visit_history.json。
//! 不上传任何数据，也不修改浏览器历史。

use crate::core::{config, fileio};
use chrono::{Local, TimeZone};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_RECORDS: usize = 500;
const CHROME_EPOCH_OFFSET_US: i64 = 11_644_473_600_000_000;

/// Chromium 内核浏览器默认数据目录（相对 `%LOCALAPPDATA%`）。
const CHROMIUM_LOCAL: &[(&str, &str)] = &[
    ("Edge", r"Microsoft\Edge\User Data"),
    ("Chrome", r"Google\Chrome\User Data"),
    ("Chrome Beta", r"Google\Chrome Beta\User Data"),
    ("Chrome Dev", r"Google\Chrome Dev\User Data"),
    ("Chrome Canary", r"Google\Chrome SxS\User Data"),
    ("Brave", r"BraveSoftware\Brave-Browser\User Data"),
    ("Vivaldi", r"Vivaldi\User Data"),
    ("Chromium", r"Chromium\User Data"),
    ("Yandex", r"Yandex\YandexBrowser\User Data"),
    ("华为浏览器", r"Huawei\HuaweiBrowser\User Data"),
    ("UC浏览器", r"UC\User Data"),
    ("360极速浏览器", r"360ChromeX\User Data"),
    ("QQ浏览器", r"Tencent\QQBrowser\User Data"),
    ("搜狗浏览器", r"SogouExplorer\User Data"),
    ("猎豹浏览器", r"LBBROWSER\User Data"),
    ("傲游浏览器", r"Maxthon3\User Data"),
    ("百度浏览器", r"Baidu\BaiduBrowser\User Data"),
    ("CocCoc", r"CocCoc\Browser\User Data"),
    ("Arc", r"Arc\User Data"),
    ("Sidekick", r"Sidekick\User Data"),
    ("Wavebox", r"Wavebox\User Data"),
    ("Thorium", r"Thorium\User Data"),
    ("Supermium", r"Supermium\User Data"),
];

/// Chromium 内核浏览器默认数据目录（相对 `%APPDATA%`）。
const CHROMIUM_ROAMING: &[(&str, &str)] = &[
    ("Opera", r"Opera Software\Opera Stable"),
    ("Opera GX", r"Opera Software\Opera GX Stable"),
    ("360安全浏览器", r"360se6\User Data"),
];

/// Firefox 内核浏览器默认数据目录（相对 `%APPDATA%`）。
const FIREFOX_ROAMING: &[(&str, &str)] = &[
    ("Firefox", r"Mozilla\Firefox"),
    ("LibreWolf", r"librewolf"),
    ("Waterfox", r"Waterfox"),
    ("Pale Moon", r"Moonchild Productions\Pale Moon"),
    ("SeaMonkey", r"Mozilla\SeaMonkey"),
    ("Zen Browser", r"zen"),
    ("Floorp", r"Floorp"),
    ("Mullvad Browser", r"Mullvad\Mullvad Browser"),
    ("Tor Browser", r"Tor Browser\Browser\TorBrowser\Data\Browser"),
];

/// 不参与通用探测的顶层目录，避免扫描系统缓存/包目录。
const SKIP_TOP: &[&str] = &[
    "packages",
    "temp",
    "tmp",
    "crashdumps",
    "d3dscache",
    "npm",
    "npm-cache",
    "pip",
    "cache",
    "connecteddevicesplatform",
    "virtualstore",
    "microsoft",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VisitEntry {
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub browser: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub visits: u32,
}

pub struct VisitRefresh {
    pub entries: Vec<VisitEntry>,
    pub summary: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Chromium,
    Firefox,
}

struct DbSource {
    name: String,
    family: Family,
    path: PathBuf,
}

fn history_file() -> PathBuf {
    config::data_dir().join("visit_history.json")
}

fn load_saved() -> Vec<VisitEntry> {
    let path = history_file();
    let Ok(text) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<VisitEntry>>(&text).unwrap_or_default()
}

fn save_saved(entries: &[VisitEntry]) -> Result<(), String> {
    let path = history_file();
    let json = serde_json::to_vec_pretty(entries).map_err(|e| format!("序列化访问记录失败：{e}"))?;
    fileio::safe_write_bytes(&path, &json, true)
        .map(|_| ())
        .map_err(|e| format!("写入访问记录失败：{e}"))
}

fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?.split(':').next()?;
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

fn is_github_visit_host(host: &str) -> bool {
    const DIRECT: &[&str] = &[
        "github.com",
        "github.io",
        "github.blog",
        "github.community",
        "githubstatus.com",
        "githubcopilot.com",
        "githubusercontent.com",
        "githubassets.com",
    ];
    if DIRECT
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
    {
        return true;
    }
    // GitHub 资源 CDN：github.global.ssl.fastly.net、github-com.s3.amazonaws.com 等。
    (host.ends_with(".fastly.net") || host.ends_with(".amazonaws.com")) && host.contains("github")
}

fn is_accel_url(url: &str) -> bool {
    host_of(url).is_some_and(|h| is_github_visit_host(&h))
}

fn chrome_time_to_local(ts: i64) -> String {
    let unix_us = ts.saturating_sub(CHROME_EPOCH_OFFSET_US);
    if unix_us <= 0 {
        return String::new();
    }
    let secs = unix_us / 1_000_000;
    let micros = (unix_us % 1_000_000) as u32;
    Local
        .timestamp_opt(secs, micros.saturating_mul(1_000))
        .single()
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

fn firefox_time_to_local(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let secs = ts / 1_000_000;
    let micros = (ts % 1_000_000) as u32;
    Local
        .timestamp_opt(secs, micros.saturating_mul(1_000))
        .single()
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

fn local_appdata() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

fn appdata() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

fn is_noise_path(path: &Path) -> bool {
    let p = path.to_string_lossy().to_ascii_lowercase();
    [
        "ebwebview",
        "webview2",
        "\\mcp-",
        "playwright",
        "\\packages\\",
        "\\temp\\",
    ]
    .iter()
    .any(|needle| p.contains(needle))
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_ascii_lowercase()
}

/// 在 `dir` 下按深度查找指定文件名的文件。
fn collect_files_named(dir: &Path, name: &str, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if path.file_name().and_then(|s| s.to_str()) == Some(name) {
                out.push(path);
            }
            continue;
        }
        if !path.is_dir() {
            continue;
        }
        let skip = path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| {
                s.eq_ignore_ascii_case("Cache")
                    || s.eq_ignore_ascii_case("Code Cache")
                    || s.eq_ignore_ascii_case("GPUCache")
                    || s.eq_ignore_ascii_case("Service Worker")
                    || s.eq_ignore_ascii_case("Crashpad")
            });
        if !skip {
            collect_files_named(&path, name, depth - 1, out);
        }
    }
}

/// 在 `dir` 下按深度查找指定目录名的目录。
fn collect_dirs_named(dir: &Path, name: &str, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
        {
            out.push(path.clone());
        }
        collect_dirs_named(&path, name, depth - 1, out);
    }
}

/// Chromium 内核浏览器数据根目录（含 `Local State` 与 `Default`）。
fn looks_like_chromium_root(dir: &Path) -> bool {
    dir.join("Local State").is_file() && dir.join("Default").is_dir()
}

fn friendly_chromium_name(path: &Path) -> String {
    let p = path_key(path);
    let table: &[(&str, &str)] = &[
        ("brave-browser", "Brave"),
        ("microsoft\\edge", "Edge"),
        ("google\\chrome sx", "Chrome Canary"),
        ("google\\chrome beta", "Chrome Beta"),
        ("google\\chrome dev", "Chrome Dev"),
        ("google\\chrome", "Chrome"),
        ("opera gx", "Opera GX"),
        ("opera stable", "Opera"),
        ("vivaldi", "Vivaldi"),
        ("yandexbrowser", "Yandex"),
        ("huaweibrowser", "华为浏览器"),
        ("360se6", "360安全浏览器"),
        ("360chromex", "360极速浏览器"),
        ("qqbrowser", "QQ浏览器"),
        ("sogouexplorer", "搜狗浏览器"),
        ("lbbrowser", "猎豹浏览器"),
        ("maxthon", "傲游浏览器"),
        ("baidubrowser", "百度浏览器"),
        ("coccoc", "CocCoc"),
        ("chromium", "Chromium"),
        ("arc\\user data", "Arc"),
        ("sidekick", "Sidekick"),
        ("wavebox", "Wavebox"),
        ("thorium", "Thorium"),
        ("supermium", "Supermium"),
    ];
    for (needle, name) in table {
        if p.contains(needle) {
            return (*name).to_string();
        }
    }
    // 未知浏览器：用 User Data 的上一级目录名作为显示名。
    path.parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("Application"))
        .unwrap_or("Chromium")
        .to_string()
}

fn friendly_firefox_name(path: &Path) -> String {
    let p = path_key(path);
    let table: &[(&str, &str)] = &[
        ("librewolf", "LibreWolf"),
        ("waterfox", "Waterfox"),
        ("pale moon", "Pale Moon"),
        ("seamonkey", "SeaMonkey"),
        ("zen", "Zen Browser"),
        ("floorp", "Floorp"),
        ("mullvad browser", "Mullvad Browser"),
        ("tor browser", "Tor Browser"),
        ("firefox", "Firefox"),
    ];
    for (needle, name) in table {
        if p.contains(needle) {
            return (*name).to_string();
        }
    }
    path.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Firefox")
        .to_string()
}

/// 通用探测：在 `%LOCALAPPDATA%` / `%APPDATA%` 下浅层搜索 Chromium 数据根。
fn discover_chromium_roots(known: &[(String, PathBuf)]) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let mut seen: BTreeSet<String> = known.iter().map(|(_, p)| path_key(p)).collect();

    for base in [local_appdata(), appdata()].into_iter().flatten() {
        let Ok(entries) = fs::read_dir(&base) else {
            continue;
        };
        for entry in entries.flatten() {
            let top = entry.path();
            if !top.is_dir() {
                continue;
            }
            let top_name = top
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if SKIP_TOP.contains(&top_name.as_str()) || is_noise_path(&top) {
                continue;
            }
            let mut found = Vec::new();
            collect_chromium_candidates(&top, 0, 2, &mut found);
            for root in found {
                let key = path_key(&root);
                if seen.contains(&key) || is_noise_path(&root) {
                    continue;
                }
                seen.insert(key);
                out.push((friendly_chromium_name(&root), root));
                if out.len() >= 48 {
                    return out;
                }
            }
        }
    }
    out
}

fn collect_chromium_candidates(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<PathBuf>,
) {
    if looks_like_chromium_root(dir) {
        out.push(dir.to_path_buf());
        return;
    }
    if depth >= max_depth {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if name.eq_ignore_ascii_case("Cache")
            || name.eq_ignore_ascii_case("Code Cache")
            || name.eq_ignore_ascii_case("GPUCache")
            || name.eq_ignore_ascii_case("Crashpad")
            || name.eq_ignore_ascii_case("node_modules")
        {
            continue;
        }
        collect_chromium_candidates(&path, depth + 1, max_depth, out);
    }
}

fn chromium_sources() -> Vec<DbSource> {
    let mut roots: Vec<(String, PathBuf)> = Vec::new();
    if let Some(local) = local_appdata() {
        for (name, rel) in CHROMIUM_LOCAL {
            let path = local.join(rel);
            if path.is_dir() {
                roots.push(((*name).to_string(), path));
            }
        }
    }
    if let Some(roaming) = appdata() {
        for (name, rel) in CHROMIUM_ROAMING {
            let path = roaming.join(rel);
            if path.is_dir() {
                roots.push(((*name).to_string(), path));
            }
        }
    }

    let known = roots.clone();
    roots.extend(discover_chromium_roots(&known));

    let mut seen_db: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    for (name, root) in roots {
        let mut files = Vec::new();
        collect_files_named(&root, "History", 2, &mut files);
        for db in files {
            let key = path_key(&db);
            if !seen_db.insert(key) {
                continue;
            }
            out.push(DbSource {
                name: name.clone(),
                family: Family::Chromium,
                path: db,
            });
        }
    }
    out
}

fn gecko_sources() -> Vec<DbSource> {
    let mut roots: Vec<(String, PathBuf)> = Vec::new();
    if let Some(roaming) = appdata() {
        for (name, rel) in FIREFOX_ROAMING {
            let path = roaming.join(rel);
            if path.is_dir() {
                roots.push(((*name).to_string(), path));
            }
        }
        // 通用探测：Mozilla 系浏览器的 Profiles 目录。
        if let Ok(entries) = fs::read_dir(&roaming) {
            for entry in entries.flatten() {
                let top = entry.path();
                if !top.is_dir() || is_noise_path(&top) {
                    continue;
                }
                let mut profiles = Vec::new();
                collect_dirs_named(&top, "Profiles", 2, &mut profiles);
                for profile_root in profiles {
                    let name = if let Some(parent) = profile_root.parent() {
                        friendly_firefox_name(parent)
                    } else {
                        friendly_firefox_name(&top)
                    };
                    roots.push((name, profile_root));
                }
            }
        }
    }

    let mut seen_db: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    for (name, root) in roots {
        let mut files = Vec::new();
        collect_files_named(&root, "places.sqlite", 3, &mut files);
        for db in files {
            let key = path_key(&db);
            if !seen_db.insert(key) {
                continue;
            }
            out.push(DbSource {
                name: name.clone(),
                family: Family::Firefox,
                path: db,
            });
        }
    }
    out
}

fn scan_database(source: &DbSource, out: &mut Vec<VisitEntry>) -> Result<(), String> {
    let temp_root = std::env::temp_dir().join(format!(
        "jsgithub-history-{}-{}",
        std::process::id(),
        chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    fs::create_dir_all(&temp_root).map_err(|e| format!("创建临时目录失败：{e}"))?;

    let file_name = source
        .path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| OsString::from("History"));
    let temp_db = temp_root.join(&file_name);

    let result = (|| -> Result<(), String> {
        fs::copy(&source.path, &temp_db).map_err(|e| format!("复制浏览器历史失败：{e}"))?;
        for suffix in ["-wal", "-shm"] {
            let mut src_name = file_name.clone();
            src_name.push(suffix);
            let src = source.path.with_file_name(&src_name);
            if src.is_file() {
                let mut dst_name = file_name.clone();
                dst_name.push(suffix);
                let _ = fs::copy(&src, temp_root.join(dst_name));
            }
        }

        let conn = Connection::open_with_flags(
            &temp_db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("打开浏览器历史失败：{e}"))?;

        let sql = match source.family {
            Family::Chromium => {
                "SELECT url, COALESCE(title, ''), visit_count, last_visit_time
                 FROM urls
                 WHERE last_visit_time > 0 AND url LIKE '%github%'
                 ORDER BY last_visit_time DESC LIMIT 3000"
            }
            Family::Firefox => {
                "SELECT url, COALESCE(title, ''), visit_count, last_visit_date
                 FROM moz_places
                 WHERE last_visit_date > 0 AND url LIKE '%github%'
                 ORDER BY last_visit_date DESC LIMIT 3000"
            }
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| format!("查询浏览器历史失败：{e}"))?;
        let rows = stmt
            .query_map([], |row| {
                let url: String = row.get(0)?;
                let title: String = row.get(1)?;
                let visits: i64 = row.get(2).unwrap_or(0);
                let ts: i64 = row.get(3).unwrap_or(0);
                Ok((url, title, visits.max(0) as u32, ts))
            })
            .map_err(|e| format!("读取浏览器历史失败：{e}"))?;

        for row in rows.flatten() {
            let (url, title, visits, ts) = row;
            if !is_accel_url(&url) {
                continue;
            }
            let time = match source.family {
                Family::Chromium => chrome_time_to_local(ts),
                Family::Firefox => firefox_time_to_local(ts),
            };
            if time.is_empty() {
                continue;
            }
            out.push(VisitEntry {
                time,
                browser: source.name.clone(),
                title: if title.trim().is_empty() {
                    url.clone()
                } else {
                    title
                },
                url,
                visits,
            });
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&temp_root);
    result
}

fn merge_entry(saved: &mut Vec<VisitEntry>, entry: VisitEntry) {
    if let Some(old) = saved.iter_mut().find(|e| e.url == entry.url) {
        if entry.time > old.time {
            old.time = entry.time;
            old.browser = entry.browser;
            old.title = entry.title;
        }
        old.visits = old.visits.max(entry.visits);
    } else {
        saved.push(entry);
    }
}

/// 扫描所有已安装浏览器的配置目录，合并本机旧记录并返回最新列表。
pub fn refresh() -> VisitRefresh {
    let mut entries = load_saved();
    let mut browsers: BTreeSet<String> = BTreeSet::new();
    let mut scanned = 0usize;
    let mut errors: Vec<String> = Vec::new();

    let mut sources = chromium_sources();
    sources.extend(gecko_sources());

    for source in &sources {
        scanned += 1;
        let mut found = Vec::new();
        match scan_database(source, &mut found) {
            Ok(()) => {
                browsers.insert(source.name.clone());
                for e in found {
                    merge_entry(&mut entries, e);
                }
            }
            Err(e) => {
                if errors.len() < 3 {
                    errors.push(format!("{}：{e}", source.name));
                }
            }
        }
    }

    entries.sort_by(|a, b| b.time.cmp(&a.time));
    entries.truncate(MAX_RECORDS);
    let _ = save_saved(&entries);

    let summary = if sources.is_empty() {
        "未找到可读取的浏览器历史数据库".to_string()
    } else if entries.is_empty() {
        if errors.is_empty() {
            format!("已扫描 {scanned} 个浏览器配置，未发现 GitHub 相关访问记录")
        } else {
            format!(
                "已扫描 {scanned} 个浏览器配置，读取失败：{}",
                errors.join("；")
            )
        }
    } else {
        let last = entries
            .first()
            .map(|e| e.time.as_str())
            .unwrap_or("—");
        format!(
            "共 {} 条 · {} 个浏览器 · 最近 {}",
            entries.len(),
            browsers.len().max(1),
            last
        )
    };

    VisitRefresh { entries, summary }
}

/// 只清空本地访问记录缓存，不修改任何浏览器历史。
pub fn clear() -> bool {
    fs::remove_file(history_file()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_github_related_hosts_are_recorded() {
        assert!(is_accel_url("https://github.com/linglochen/JSgithub"));
        assert!(is_accel_url("https://api.github.com/repos"));
        assert!(is_accel_url("https://raw.githubusercontent.com/a/b/main/x"));
        assert!(is_accel_url("https://codeload.github.com/a/b/zip/main"));
        assert!(is_accel_url("https://gist.github.com/user/abc"));
        assert!(is_accel_url(
            "https://github-com.s3.amazonaws.com/linglochen/JSgithub/releases/x.exe"
        ));
        assert!(is_accel_url(
            "https://github.global.ssl.fastly.net/assets/app.js"
        ));
        assert!(!is_accel_url("https://example.com/github"));
        assert!(!is_accel_url("https://github.com.evil.example/a"));
        assert!(!is_accel_url("https://evil.amazonaws.com/github"));
        assert!(!is_accel_url("https://vscode.dev/github"));
        assert!(!is_accel_url("https://notgithub.com/a"));
    }

    #[test]
    fn chromium_time_converts_recent_timestamp() {
        let time = chrome_time_to_local(CHROME_EPOCH_OFFSET_US + 1_700_000_000_000_000);
        assert!(time.starts_with("2023-"), "unexpected time: {time}");
    }

    #[test]
    fn firefox_time_converts_recent_timestamp() {
        let time = firefox_time_to_local(1_700_000_000_000_000);
        assert!(time.starts_with("2023-"), "unexpected time: {time}");
    }

    #[test]
    fn browser_names_cover_common_vendors() {
        assert_eq!(
            friendly_chromium_name(Path::new(r"C:\Users\a\AppData\Local\Microsoft\Edge\User Data")),
            "Edge"
        );
        assert_eq!(
            friendly_chromium_name(Path::new(r"C:\Users\a\AppData\Roaming\360se6\User Data")),
            "360安全浏览器"
        );
        assert_eq!(
            friendly_chromium_name(Path::new(r"C:\Users\a\AppData\Local\Opera Software\Opera Stable")),
            "Opera"
        );
        assert_eq!(
            friendly_firefox_name(Path::new(r"C:\Users\a\AppData\Roaming\Mozilla\Firefox")),
            "Firefox"
        );
        assert_eq!(
            friendly_firefox_name(Path::new(r"C:\Users\a\AppData\Roaming\zen")),
            "Zen Browser"
        );
    }
}
