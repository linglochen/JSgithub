//! GitHub Release 更新检查与便携版自更新
//!
//! - 通过 GitHub Releases API 获取最新版本、更新说明与 exe 资产
//! - 语义化版本比较（支持 `v` 前缀、三段/四段版本）
//! - 下载资产后校验 PE 魔数，生成等待当前进程退出的 cmd 脚本完成替换并重启
//! - 所有网络操作均在后台线程执行，由 `ServiceEvent` 回主线程

use crate::core::config;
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
    /// 可下载的 exe 资产地址
    pub asset_url: Option<String>,
    /// exe 资产文件名
    pub asset_name: Option<String>,
    /// exe 资产字节数（0=未知）
    pub asset_size: u64,
    /// 发布时间
    pub published_at: String,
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

/// 解析版本号中的数字段，忽略 `v` 前缀与预发布后缀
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

/// 查询 GitHub 最新 Release；仓库还没有 Release 时返回 `Ok(None)`
pub fn check_latest() -> Result<Option<UpdateInfo>, String> {
    let url = format!("https://api.github.com/repos/{OWNER}/{REPO}/releases/latest");
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(12))
        .user_agent(&format!("JSgithub/{}", config::APP_VERSION))
        .build();

    let resp = match agent
        .get(&url)
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28")
        .call()
    {
        Ok(r) => r,
        Err(ureq::Error::Status(404, _)) => return Ok(None),
        Err(ureq::Error::Status(code, _)) if code == 403 => {
            return Err("GitHub API 访问频率受限，请稍后重试或前往发布页查看".to_string())
        }
        Err(e) => return Err(format!("检查更新失败：{e}")),
    };

    let text = resp
        .into_string()
        .map_err(|e| format!("读取更新信息失败：{e}"))?;
    let rel: GhRelease =
        serde_json::from_str(&text).map_err(|e| format!("解析更新信息失败：{e}"))?;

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

    let mut chosen: Option<&GhAsset> = None;
    for asset in &rel.assets {
        let name = asset.name.to_ascii_lowercase();
        if !name.ends_with(".exe") || asset.browser_download_url.trim().is_empty() {
            continue;
        }
        let score = if name.contains("jsgithub") { 2 } else { 1 };
        let best_score = chosen
            .map(|a| {
                if a.name.to_ascii_lowercase().contains("jsgithub") {
                    2
                } else {
                    1
                }
            })
            .unwrap_or(0);
        if chosen.is_none() || score > best_score {
            chosen = Some(asset);
        }
    }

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
        asset_url: chosen.map(|a| a.browser_download_url.trim().to_string()),
        asset_name: chosen.map(|a| a.name.clone()),
        asset_size: chosen.map(|a| a.size).unwrap_or(0),
        published_at: rel.published_at,
    }))
}

/// 下载最新 Release 的 exe 资产到临时目录，返回本地路径
pub fn download_asset(
    info: &UpdateInfo,
    mut progress: impl FnMut(u64, u64),
) -> Result<PathBuf, String> {
    let url = info
        .asset_url
        .as_deref()
        .ok_or_else(|| "该版本没有提供 exe 资产，请前往发布页手动下载".to_string())?;
    if !url.starts_with("https://") {
        return Err("更新资产地址不是 HTTPS，已拒绝下载".to_string());
    }

    let raw_name = info.asset_name.as_deref().unwrap_or("JSgithub.exe");
    let name = raw_name
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("JSgithub.exe");
    let dir = std::env::temp_dir().join("JSgithub_update");
    fs::create_dir_all(&dir).map_err(|e| format!("创建更新目录失败：{e}"))?;
    let dest = dir.join(name);
    let _ = fs::remove_file(&dest);

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(60))
        .user_agent(&format!("JSgithub/{}", config::APP_VERSION))
        .build();
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("下载更新失败：{e}"))?;
    let total = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(info.asset_size);
    let mut reader = resp.into_reader();
    let mut file = fs::File::create(&dest).map_err(|e| format!("创建更新文件失败：{e}"))?;
    let mut buf = [0u8; 64 * 1024];
    let mut done = 0u64;
    let mut last_report = 0u64;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("下载更新中断：{e}"))?;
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
        .map_err(|e| format!("保存更新文件失败：{e}"))?;
    drop(file);

    if done < 1024 * 1024 {
        let _ = fs::remove_file(&dest);
        return Err(format!("更新文件过小（{done} 字节），已拒绝安装"));
    }
    let mut head = [0u8; 2];
    let mut f = fs::File::open(&dest).map_err(|e| format!("校验更新文件失败：{e}"))?;
    f.read_exact(&mut head)
        .map_err(|e| format!("校验更新文件失败：{e}"))?;
    if &head != b"MZ" {
        let _ = fs::remove_file(&dest);
        return Err("下载内容不是有效的 Windows 程序，已拒绝安装".to_string());
    }

    Ok(dest)
}

/// 生成并启动替换脚本：等待当前进程退出 → 覆盖 exe → 重启新版本
pub fn launch_installer(downloaded: &Path) -> Result<(), String> {
    if !downloaded.is_file() {
        return Err("更新文件不存在".to_string());
    }
    let target = std::env::current_exe().map_err(|e| format!("获取当前程序路径失败：{e}"))?;
    let target = target.canonicalize().unwrap_or(target);
    let pid = std::process::id();
    let script = std::env::temp_dir().join(format!("JSgithub_apply_update_{pid}.cmd"));

    let esc = |p: &Path| p.to_string_lossy().replace('%', "%%");
    let src = esc(downloaded);
    let dst = esc(&target);
    let body = format!(
        "@echo off\r\n\
         setlocal\r\n\
         :wait\r\n\
         tasklist /FI \"PID eq {pid}\" /NH 2>NUL | find \"{pid}\" >NUL\r\n\
         if not errorlevel 1 (\r\n\
           ping -n 2 127.0.0.1 >NUL\r\n\
           goto wait\r\n\
         )\r\n\
         attrib -R \"{dst}\" >NUL 2>&1\r\n\
         move /Y \"{src}\" \"{dst}\" >NUL 2>&1\r\n\
         if errorlevel 1 copy /Y \"{src}\" \"{dst}\" >NUL 2>&1\r\n\
         if errorlevel 1 (\r\n\
           echo update failed > \"%TEMP%\\JSgithub_update_error.txt\"\r\n\
           start \"\" \"{dst}\"\r\n\
           del /F /Q \"%~f0\" >NUL 2>&1\r\n\
           exit /b 1\r\n\
         )\r\n\
         start \"\" \"{dst}\"\r\n\
         del /F /Q \"%~f0\" >NUL 2>&1\r\n"
    );
    fs::write(&script, body).map_err(|e| format!("创建更新脚本失败：{e}"))?;

    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new("cmd.exe")
        .arg("/C")
        .arg(&script)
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
}
