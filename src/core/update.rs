//! GitHub Release 更新检查与便携版自更新
//!
//! - 通过 GitHub Releases API 获取最新版本、更新说明与 exe 资产
//! - 直连失败时自动切换到 gh-proxy 加速链路，规避更新检查失败
//! - 下载资产支持直连 + 多镜像轮询，PE 魔数校验通过后才允许安装
//! - 生成等待当前进程退出的 cmd 脚本完成替换并重启
//! - 所有网络操作均在后台线程执行，由 `ServiceEvent` 回主线程

use crate::core::{config, download, logger};
use serde::Deserialize;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// GitHub 仓库所有者（发布前请确认）
pub const OWNER: &str = "linglochen";
/// GitHub 仓库名
pub const REPO: &str = "JSgithub";
/// 发布页（检查失败或没有 exe 资产时的兜底入口）
pub const RELEASES_PAGE: &str = "https://github.com/linglochen/JSgithub/releases";

const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct UpdateInfo {
    /// 去掉 `v` 前缀后的版本号，例如 `1.1.1`
    pub latest: String,
    /// 原始 tag，例如 `v1.1.1`
    pub tag: String,
    /// Release 说明（纯文本，已截断）
    pub notes: String,
    /// Release 页面
    pub page_url: String,
    /// 当前运行形态对应的更新包类型
    pub kind: UpdateKind,
    /// 可下载的更新资产地址
    pub asset_url: Option<String>,
    /// 更新资产文件名
    pub asset_name: Option<String>,
    /// 更新资产字节数（0=未知）
    pub asset_size: u64,
    /// 发布时间
    pub published_at: String,
}

/// 更新包类型：便携单文件 / 安装版 setup / MSI。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateKind {
    Portable,
    InstallerExe,
    Msi,
}

impl UpdateKind {
    pub fn is_portable(self) -> bool {
        matches!(self, Self::Portable)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Portable => "便携单文件",
            Self::InstallerExe => "安装版 setup",
            Self::Msi => "MSI 安装包",
        }
    }
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
    #[serde(default)]
    published_at: String,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    #[serde(default)]
    name: String,
    #[serde(default)]
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// 提取版本号中的数字段，兼容 `v` 前缀、预发布后缀
pub fn version_parts(v: &str) -> Vec<u64> {
    v.trim()
        .trim_start_matches(['v', 'V'])
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u64>().unwrap_or(0))
        .collect()
}

/// 判断 `latest` 是否比 `current` 新
pub fn is_newer(current: &str, latest: &str) -> bool {
    let cur = version_parts(current);
    let new = version_parts(latest);
    if cur.is_empty() || new.is_empty() {
        return false;
    }
    for i in 0..cur.len().max(new.len()) {
        let a = *cur.get(i).unwrap_or(&0);
        let b = *new.get(i).unwrap_or(&0);
        if b != a {
            return b > a;
        }
    }
    false
}

/// 查询 GitHub 最新 Release；直连失败时自动切换加速链路。
/// `installed` 为 true 时只选择安装版资产，否则只选择便携单文件。
/// 仓库还没有 Release 时返回 `Ok(None)`。
pub fn check_latest(
    cfg: &config::AppConfig,
    installed: bool,
) -> Result<Option<UpdateInfo>, String> {
    let direct = format!("https://api.github.com/repos/{OWNER}/{REPO}/releases/latest");
    let mut endpoints = vec![(direct.clone(), true)];
    for prefix in mirror_prefixes(cfg).into_iter().take(5) {
        endpoints.push((format!("{prefix}{direct}"), false));
    }

    let mut last_err = String::new();
    for (url, is_direct) in endpoints {
        match fetch_release(&url, cfg, installed) {
            Ok(Some(info)) => {
                if !is_direct {
                    logger::info("更新检查已自动切换 GitHub 加速链路");
                }
                return Ok(Some(info));
            }
            Ok(None) => {
                if is_direct {
                    return Ok(None);
                }
                // 镜像返回 404 可能是链路问题，继续尝试下一条链路
                logger::debug(format!("更新加速链路返回 404，继续尝试：{url}"));
                last_err = format!("{url} 返回 HTTP 404");
            }
            Err(e) => {
                if is_direct {
                    logger::warn(format!("GitHub 直连检查失败，尝试加速链路：{e}"));
                } else {
                    logger::debug(format!("更新加速链路失败：{url} -> {e}"));
                }
                last_err = e;
            }
        }
    }

    Err(if last_err.is_empty() {
        "检查更新失败：直连与加速链路均不可用".to_string()
    } else {
        format!("检查更新失败：{last_err}")
    })
}

fn fetch_release(
    url: &str,
    cfg: &config::AppConfig,
    installed: bool,
) -> Result<Option<UpdateInfo>, String> {
    let connect_timeout = Duration::from_secs(cfg.api_connect_timeout_secs.clamp(2, 30) as u64);
    let read_timeout = Duration::from_secs(cfg.api_read_timeout_secs.clamp(3, 60) as u64);
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(connect_timeout)
        .timeout_read(read_timeout)
        .user_agent(&format!("JSgithub/{}", config::APP_VERSION))
        .build();

    let attempts = cfg.api_max_retries.min(3) + 1;
    let mut last_err = String::new();
    for attempt in 0..attempts {
        let resp = agent
            .get(url)
            .set("Accept", "application/vnd.github+json")
            .set("X-GitHub-Api-Version", "2022-11-28")
            .call();
        match resp {
            Ok(r) => {
                let text = r.into_string().map_err(|e| format!("读取响应失败：{e}"))?;
                return parse_release(&text, installed);
            }
            Err(ureq::Error::Status(404, _)) => return Ok(None),
            Err(ureq::Error::Status(403, _)) => {
                last_err = "GitHub API 请求过于频繁（HTTP 403 限流）".to_string();
                if attempt + 1 < attempts {
                    logger::warn(format!(
                        "GitHub API 403 限流，{}ms 后重试（{}/{}）",
                        900,
                        attempt + 1,
                        attempts
                    ));
                    std::thread::sleep(Duration::from_millis(900));
                    continue;
                }
                return Err(last_err);
            }
            Err(ureq::Error::Status(429, _)) => {
                last_err = "GitHub API 请求频率受限（HTTP 429）".to_string();
                if attempt + 1 < attempts {
                    std::thread::sleep(Duration::from_millis(1_200));
                    continue;
                }
                return Err(last_err);
            }
            Err(ureq::Error::Status(code, _)) => {
                return Err(format!("GitHub API 返回 HTTP {code}"));
            }
            Err(e) => {
                let text = e.to_string();
                last_err =
                    if text.to_ascii_lowercase().contains("timed out") || text.contains("超时") {
                        format!(
                            "GitHub API 请求超时（连接 {}s / 读取 {}s）",
                            cfg.api_connect_timeout_secs, cfg.api_read_timeout_secs
                        )
                    } else {
                        format!("连接失败：{e}")
                    };
                if attempt + 1 < attempts {
                    logger::warn(format!(
                        "GitHub API 请求失败，准备重试（{}/{}）：{last_err}",
                        attempt + 1,
                        attempts
                    ));
                    std::thread::sleep(Duration::from_millis(700));
                    continue;
                }
                return Err(last_err);
            }
        }
    }
    Err(last_err)
}

fn parse_release(text: &str, installed: bool) -> Result<Option<UpdateInfo>, String> {
    let rel: GhRelease =
        serde_json::from_str(text).map_err(|e| format!("解析更新信息失败：{e}"))?;

    if rel.tag_name.trim().is_empty() {
        return Ok(None);
    }

    let latest = rel
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let tag = rel.tag_name.trim().to_string();
    let page_url = if rel.html_url.trim().is_empty() {
        format!("https://github.com/{OWNER}/{REPO}/releases/tag/{tag}")
    } else {
        rel.html_url.trim().to_string()
    };

    // 严格区分更新通道：便携版只认 JSgithub.exe，安装版只认 setup.exe / MSI。
    // 绝不允许安装版下载便携 exe 覆盖 Program Files，也绝不允许便携版误跑安装器。
    let mut portable: Option<&GhAsset> = None;
    let mut setup: Option<&GhAsset> = None;
    let mut msi: Option<&GhAsset> = None;
    for asset in &rel.assets {
        let name = asset.name.to_ascii_lowercase();
        if asset.browser_download_url.trim().is_empty() {
            continue;
        }
        if name.ends_with(".msi") {
            if msi.is_none() {
                msi = Some(asset);
            }
        } else if name.ends_with(".exe") {
            if name.contains("setup") {
                if setup.is_none() {
                    setup = Some(asset);
                }
            } else if (name == "jsgithub.exe" || name.contains("jsgithub")) && portable.is_none() {
                portable = Some(asset);
            }
        }
    }

    let (kind, chosen) = if installed {
        match (setup, msi) {
            (Some(a), _) => (UpdateKind::InstallerExe, Some(a)),
            (None, Some(a)) => (UpdateKind::Msi, Some(a)),
            (None, None) => (UpdateKind::InstallerExe, None),
        }
    } else {
        (UpdateKind::Portable, portable)
    };

    let mut notes = rel.body.unwrap_or_default();
    if notes.trim().is_empty() {
        notes = "该版本未填写更新说明。".to_string();
    } else if notes.chars().count() > 4000 {
        notes = notes.chars().take(4000).collect::<String>() + "\n…";
    }

    Ok(Some(UpdateInfo {
        latest,
        tag,
        notes,
        page_url,
        kind,
        asset_url: chosen.map(|a| a.browser_download_url.trim().to_string()),
        asset_name: chosen.map(|a| a.name.clone()),
        asset_size: chosen.map(|a| a.size).unwrap_or(0),
        published_at: rel.published_at,
    }))
}

/// 下载当前运行形态对应的更新包到临时目录；直连失败时自动轮询加速链路。
pub fn download_asset(
    info: &UpdateInfo,
    cfg: &config::AppConfig,
    mut progress: impl FnMut(u64, u64),
) -> Result<PathBuf, String> {
    let direct = info.asset_url.as_deref().ok_or_else(|| {
        if info.kind.is_portable() {
            "该版本没有提供 JSgithub.exe 便携资产，请前往发布页手动下载".to_string()
        } else {
            "该版本没有提供 setup.exe 或 MSI 安装包，请前往发布页手动下载".to_string()
        }
    })?;
    if !direct.starts_with("https://") {
        return Err("更新资产地址不是 HTTPS，已拒绝下载".to_string());
    }

    let fallback_name = if info.kind.is_portable() {
        "JSgithub.exe"
    } else {
        "JSgithub-setup.exe"
    };
    let raw_name = info.asset_name.as_deref().unwrap_or(fallback_name);
    let name = raw_name
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name);
    let dir = std::env::temp_dir().join("JSgithub_update");
    fs::create_dir_all(&dir).map_err(|e| format!("创建更新目录失败：{e}"))?;
    let dest = dir.join(name);
    let _ = fs::remove_file(&dest);

    let mut urls = vec![direct.to_string()];
    for prefix in mirror_prefixes(cfg) {
        let url = format!("{prefix}{direct}");
        if !urls.contains(&url) {
            urls.push(url);
        }
    }

    let attempts = urls.len();
    let mut last_err = String::new();
    for (index, url) in urls.iter().enumerate() {
        let _ = fs::remove_file(&dest);
        match download_once(url, &dest, info.asset_size, info.kind, &mut progress) {
            Ok(()) => {
                if index > 0 {
                    logger::info(format!("更新包已通过加速链路下载：{url}"));
                }
                return Ok(dest);
            }
            Err(e) => {
                logger::warn(format!(
                    "更新包下载链路失败（{}/{}）：{e}",
                    index + 1,
                    attempts
                ));
                last_err = e;
            }
        }
    }
    let _ = fs::remove_file(&dest);
    Err(format!(
        "更新包下载失败（已尝试直连与 {} 个加速链路）：{last_err}",
        attempts.saturating_sub(1)
    ))
}

fn download_once(
    url: &str,
    dest: &Path,
    expected: u64,
    kind: UpdateKind,
    progress: &mut impl FnMut(u64, u64),
) -> Result<(), String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(DOWNLOAD_CONNECT_TIMEOUT)
        .timeout_read(DOWNLOAD_READ_TIMEOUT)
        .user_agent(&format!("JSgithub/{}", config::APP_VERSION))
        .build();

    let resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("连接失败：{e}"))?;
    let total = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(expected);
    progress(0, total);

    let mut reader = resp.into_reader();
    let mut file = fs::File::create(dest).map_err(|e| format!("创建临时文件失败：{e}"))?;
    let mut buf = [0u8; 64 * 1024];
    let mut done = 0u64;
    let mut last_report = 0u64;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("下载中断：{e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("写入更新文件失败：{e}"))?;
        done += n as u64;
        if done - last_report >= 512 * 1024 || (total > 0 && done >= total) {
            last_report = done;
            progress(done, total);
        }
    }
    file.sync_all()
        .map_err(|e| format!("刷新更新文件失败：{e}"))?;
    drop(file);

    if done < 1024 * 1024 {
        return Err(format!("下载文件仅 {done} 字节，已拒绝安装"));
    }
    if expected > 0 && done != expected {
        return Err(format!(
            "下载大小不一致（期望 {expected} 字节，实际 {done} 字节）"
        ));
    }
    let mut head = [0u8; 8];
    let mut f = fs::File::open(dest).map_err(|e| format!("校验更新文件失败：{e}"))?;
    f.read_exact(&mut head)
        .map_err(|e| format!("校验更新文件失败：{e}"))?;
    match kind {
        UpdateKind::Portable | UpdateKind::InstallerExe => {
            if &head[..2] != b"MZ" {
                return Err("下载内容不是有效的 Windows 程序，已拒绝安装".to_string());
            }
        }
        UpdateKind::Msi => {
            // MSI 是 OLE 复合文档，魔数 D0 CF 11 E0 A1 B1 1A E1。
            if head != [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1] {
                return Err("下载内容不是有效的 MSI 安装包，已拒绝安装".to_string());
            }
        }
    }
    Ok(())
}

fn mirror_prefixes(cfg: &config::AppConfig) -> Vec<String> {
    let mut out = Vec::new();
    push_prefix(&mut out, "https://gh-proxy.com/");
    push_prefix(&mut out, &cfg.preferred_mirror);
    for mirror in cfg.all_mirrors() {
        push_prefix(&mut out, &mirror);
    }
    out
}

fn push_prefix(out: &mut Vec<String>, prefix: &str) {
    let normalized = download::normalize_prefix(prefix);
    if normalized.starts_with("https://") && !out.contains(&normalized) {
        out.push(normalized);
    }
}

/// 生成并启动更新脚本。
///
/// - 便携版：等待当前进程退出 → 停止守护服务释放文件 → 覆盖 `JSgithub.exe`
///   → 按需保留 `.old` 备份 → 恢复服务 → 启动新版本。
/// - 安装版：等待当前进程退出 → 启动 setup.exe 或 msiexec，由安装器完成升级。
pub fn launch_installer(
    downloaded: &Path,
    kind: UpdateKind,
    keep_old: bool,
    restart_service: bool,
) -> Result<(), String> {
    if !downloaded.is_file() {
        return Err("更新文件不存在".to_string());
    }
    let ext = downloaded
        .extension()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let ext_ok = match kind {
        UpdateKind::Portable | UpdateKind::InstallerExe => ext == "exe",
        UpdateKind::Msi => ext == "msi",
    };
    if !ext_ok {
        return Err(format!(
            "更新包类型与当前运行形态不匹配（{}，期望 .{}），已拒绝执行",
            downloaded.display(),
            if kind == UpdateKind::Msi {
                "msi"
            } else {
                "exe"
            }
        ));
    }
    let target = std::env::current_exe().map_err(|e| format!("获取当前程序路径失败：{e}"))?;
    let target = target.canonicalize().unwrap_or(target);
    let pid = std::process::id();
    let script = std::env::temp_dir().join(format!("JSgithub_apply_update_{pid}.cmd"));
    // 关键：脚本正文只保留 ASCII，所有可能含中文/空格的路径通过环境变量传入。
    // cmd.exe 按系统 ANSI 代码页读取 .cmd，直接写入 UTF-8 中文路径会变成乱码。
    let src = "\"%JSG_SRC%\"";
    let dst = "\"%JSG_DST%\"";
    let old = "\"%JSG_OLD%\"";
    let err = "\"%JSG_ERR%\"";
    let file_name = target
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "JSgithub.exe".to_string());
    let old_path = target.with_file_name(format!("{file_name}.old"));
    let err_path = std::env::temp_dir().join("JSgithub_update_error.txt");

    let body = if kind.is_portable() {
        let stop_service = if restart_service {
            "sc stop GithubJS >NUL 2>&1\r\n\
             for /L %%i in (1,1,30) do (\r\n\
               sc query GithubJS 2>NUL | find /I \"STOPPED\" >NUL && goto svc_stopped\r\n\
               ping -n 2 127.0.0.1 >NUL\r\n\
             )\r\n\
             :svc_stopped\r\n"
        } else {
            ""
        };
        let keep_old_cmd = if keep_old {
            format!(
                "move /Y {dst} {old} >NUL 2>&1\r\n\
                 if errorlevel 1 goto fail\r\n"
            )
        } else {
            String::new()
        };
        let restore_start = if keep_old {
            format!("if exist {old} move /Y {old} {dst} >NUL 2>&1\r\nstart \"\" {dst}\r\n")
        } else {
            format!("start \"\" {dst}\r\n")
        };
        let start_service = if restart_service {
            "sc start GithubJS >NUL 2>&1\r\n"
        } else {
            ""
        };
        format!(
            "@echo off\r\n\
             setlocal\r\n\
             :wait\r\n\
             tasklist /FI \"PID eq {pid}\" /NH 2>NUL | find \"{pid}\" >NUL\r\n\
             if not errorlevel 1 (\r\n\
               ping -n 2 127.0.0.1 >NUL\r\n\
               goto wait\r\n\
             )\r\n\
             {stop_service}\
             attrib -R {dst} >NUL 2>&1\r\n\
             {keep_old_cmd}\
             copy /Y {src} {dst} >NUL 2>&1\r\n\
             if errorlevel 1 goto fail\r\n\
             del /F /Q {src} >NUL 2>&1\r\n\
             {start_service}\
             start \"\" {dst}\r\n\
             del /F /Q \"%~f0\" >NUL 2>&1\r\n\
             exit /b 0\r\n\
             :fail\r\n\
             echo update failed > {err}\r\n\
             {restore_start}\
             del /F /Q \"%~f0\" >NUL 2>&1\r\n\
             exit /b 1\r\n"
        )
    } else {
        let run = match kind {
            UpdateKind::InstallerExe => format!("start \"\" {src}\r\n"),
            UpdateKind::Msi => {
                format!("start \"\" msiexec.exe /i {src} /passive /norestart\r\n")
            }
            UpdateKind::Portable => unreachable!(),
        };
        format!(
            "@echo off\r\n\
             setlocal\r\n\
             :wait\r\n\
             tasklist /FI \"PID eq {pid}\" /NH 2>NUL | find \"{pid}\" >NUL\r\n\
             if not errorlevel 1 (\r\n\
               ping -n 2 127.0.0.1 >NUL\r\n\
               goto wait\r\n\
             )\r\n\
             {run}\
             del /F /Q \"%~f0\" >NUL 2>&1\r\n\
             exit /b 0\r\n"
        )
    };

    fs::write(&script, body).map_err(|e| format!("生成更新脚本失败：{e}"))?;

    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new("cmd.exe")
        .arg("/C")
        .arg(&script)
        .env("JSG_SRC", downloaded)
        .env("JSG_DST", &target)
        .env("JSG_OLD", &old_path)
        .env("JSG_ERR", &err_path)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("启动更新脚本失败：{e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_compare() {
        assert!(is_newer("1.1.0", "1.1.1"));
        assert!(is_newer("1.1.0", "v1.2.0"));
        assert!(is_newer("1.1.0", "2.0"));
        assert!(!is_newer("1.1.0", "1.1.0"));
        assert!(!is_newer("1.1.0", "v1.0.9"));
        assert!(!is_newer("1.1.0", "1.1.0-beta"));
        assert!(is_newer("1.0.0.1", "1.0.0.2"));
        assert!(!is_newer("1.0.0.1", "v1.0.0.1"));
    }

    #[test]
    fn test_version_parts() {
        assert_eq!(version_parts("v1.2.3"), vec![1, 2, 3]);
        assert_eq!(version_parts("1.2.3.4"), vec![1, 2, 3, 4]);
        assert_eq!(version_parts(""), Vec::<u64>::new());
    }

    #[test]
    fn test_mirror_prefixes_known_good_first() {
        let cfg = config::AppConfig::default();
        let prefixes = mirror_prefixes(&cfg);
        assert_eq!(
            prefixes.first().map(String::as_str),
            Some("https://gh-proxy.com/")
        );
        assert!(prefixes
            .iter()
            .all(|p| p.starts_with("https://") && p.ends_with('/')));
    }

    #[test]
    fn test_parse_release_asset() {
        let json = r#"{
            "tag_name": "v1.0.0.2",
            "body": "notes",
            "html_url": "https://github.com/linglochen/JSgithub/releases/tag/v1.0.0.2",
            "assets": [
                {"name": "JSgithub.exe", "browser_download_url": "https://github.com/linglochen/JSgithub/releases/download/v1.0.0.2/JSgithub.exe", "size": 12345678},
                {"name": "JSgithub-1.0.0.2-setup.exe", "browser_download_url": "https://github.com/linglochen/JSgithub/releases/download/v1.0.0.2/JSgithub-1.0.0.2-setup.exe", "size": 22345678},
                {"name": "JSgithub-1.0.0.2.msi", "browser_download_url": "https://github.com/linglochen/JSgithub/releases/download/v1.0.0.2/JSgithub-1.0.0.2.msi", "size": 32345678}
            ],
            "published_at": "2026-12-05T00:00:00Z"
        }"#;

        let portable = parse_release(json, false).unwrap().unwrap();
        assert_eq!(portable.kind, UpdateKind::Portable);
        assert_eq!(portable.asset_name.as_deref(), Some("JSgithub.exe"));

        let installed = parse_release(json, true).unwrap().unwrap();
        assert_eq!(installed.kind, UpdateKind::InstallerExe);
        assert_eq!(
            installed.asset_name.as_deref(),
            Some("JSgithub-1.0.0.2-setup.exe")
        );
    }

    #[test]
    fn test_parse_release_never_crosses_channels() {
        let setup_only = r#"{
            "tag_name": "v1.0.0.2",
            "assets": [
                {"name": "JSgithub-1.0.0.2-setup.exe", "browser_download_url": "https://github.com/x/setup.exe", "size": 1}
            ]
        }"#;
        let portable = parse_release(setup_only, false).unwrap().unwrap();
        assert_eq!(portable.kind, UpdateKind::Portable);
        assert!(portable.asset_url.is_none());

        let exe_only = r#"{
            "tag_name": "v1.0.0.2",
            "assets": [
                {"name": "JSgithub.exe", "browser_download_url": "https://github.com/x/JSgithub.exe", "size": 1}
            ]
        }"#;
        let installed = parse_release(exe_only, true).unwrap().unwrap();
        assert_eq!(installed.kind, UpdateKind::InstallerExe);
        assert!(installed.asset_url.is_none());
    }
}
