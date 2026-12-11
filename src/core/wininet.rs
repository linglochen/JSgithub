//! Windows WinINET 系统代理设置备份 / PAC 应用 / 原样还原
//!
//! v1.3 只把 GitHub 域名交给本地加速代理，因此不能粗暴地全局改写系统代理：
//! 1. 应用前先完整备份 HKCU 下的 ProxyEnable / ProxyServer / AutoConfigURL；
//! 2. PAC 只分流 GitHub，其余流量仍走用户原有静态代理（没有则 DIRECT）；
//! 3. 停用、退出、卸载时按备份精确还原，绝不把用户原本的 Clash/v2ray 配置弄丢。

use crate::core::{config, fileio, gh_domains, logger, secure_store};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const BACKUP_FILE: &str = "wininet_backup.json";
const INTERNET_SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct WinInetBackup {
    /// 应用前的 ProxyEnable（缺省表示原值不存在）
    proxy_enable: Option<u32>,
    proxy_server: Option<String>,
    auto_config_url: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SystemProxySnapshot {
    pub proxy_enable: u32,
    pub proxy_server: Option<String>,
    pub auto_config_url: Option<String>,
}

fn backup_path() -> PathBuf {
    config::config_dir().join(BACKUP_FILE)
}

pub fn pac_path() -> PathBuf {
    config::runtime_dir().join(gh_domains::PAC_FILENAME)
}

#[cfg(windows)]
fn open_settings_key(write: bool) -> Result<winreg::RegKey, String> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
    use winreg::RegKey;
    let flags = if write {
        KEY_READ | KEY_WRITE
    } else {
        KEY_READ
    };
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(INTERNET_SETTINGS, flags)
        .map_err(|e| format!("打开 Internet Settings 失败：{e}"))
}

pub fn read_system_proxy() -> SystemProxySnapshot {
    #[cfg(windows)]
    {
        if let Ok(key) = open_settings_key(false) {
            return SystemProxySnapshot {
                proxy_enable: key.get_value("ProxyEnable").unwrap_or(0),
                proxy_server: key.get_value::<String, _>("ProxyServer").ok(),
                auto_config_url: key.get_value::<String, _>("AutoConfigURL").ok(),
            };
        }
    }
    SystemProxySnapshot::default()
}

/// 检测当前 AutoConfigURL 是否就是本程序写入的 PAC。
pub fn is_our_pac_active() -> bool {
    read_system_proxy()
        .auto_config_url
        .as_deref()
        .is_some_and(|url| url.contains(gh_domains::PAC_FILENAME))
}

/// 是否存在系统代理备份（用于判断是否需要执行还原）。
pub fn backup_exists() -> bool {
    backup_path().exists()
}

fn save_backup(snapshot: &SystemProxySnapshot) -> Result<(), String> {
    let backup = WinInetBackup {
        proxy_enable: Some(snapshot.proxy_enable),
        proxy_server: snapshot.proxy_server.clone(),
        auto_config_url: snapshot.auto_config_url.clone(),
    };
    let json = serde_json::to_string_pretty(&backup).map_err(|e| e.to_string())?;
    secure_store::write_string(&backup_path(), &json)?;
    Ok(())
}

/// 首次应用 PAC 前保存原始设置；已经是我们的 PAC 时不重复覆盖备份。
///
/// 若备份丢失但本程序 PAC 仍生效，先把 AutoConfigURL 清掉再取快照，
/// 避免把“自己的 PAC”误当成用户的原始设置备份下来。
pub fn ensure_backup() -> Result<SystemProxySnapshot, String> {
    if !backup_path().exists() && is_our_pac_active() {
        #[cfg(windows)]
        {
            if let Ok(key) = open_settings_key(true) {
                let _ = key.delete_value("AutoConfigURL");
                refresh_wininet();
            }
        }
    }
    let snapshot = read_system_proxy();
    if backup_path().exists() {
        if let Err(e) = secure_store::read_json::<WinInetBackup>(&backup_path()) {
            return Err(format!(
                "系统代理备份损坏，为保护现有设置已中止应用 PAC：{e}"
            ));
        }
        return Ok(snapshot);
    }
    save_backup(&snapshot)?;
    Ok(snapshot)
}

/// 将 ProxyServer 的 WinINET 形式转成 PAC 可识别的返回串。
fn pac_fallback(snapshot: &SystemProxySnapshot) -> Option<String> {
    if snapshot.proxy_enable == 0 {
        return None;
    }
    let raw = snapshot.proxy_server.as_deref().map(str::trim)?;
    if raw.is_empty() {
        return None;
    }
    let mut http_fallback = None;
    let mut socks_fallback = None;
    for segment in raw.split(';') {
        if let Some((proto, addr)) = segment.split_once('=') {
            let p = proto.trim().to_ascii_lowercase();
            let a = addr.trim();
            if a.is_empty() {
                continue;
            }
            match p.as_str() {
                "https" | "http" if http_fallback.is_none() => {
                    http_fallback = Some(format!("PROXY {a}"));
                }
                "socks" | "socks5" if socks_fallback.is_none() => {
                    socks_fallback = Some(format!("SOCKS5 {a}"));
                }
                _ => {}
            }
        } else if http_fallback.is_none() {
            http_fallback = Some(format!("PROXY {}", raw));
            break;
        }
    }
    http_fallback.or(socks_fallback)
}

#[cfg(test)]
fn file_url(path: &std::path::Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text);
    let text = text.strip_prefix("//").unwrap_or(text);
    let mut out = String::with_capacity(text.len() + 12);
    out.push_str("file:///");
    for byte in text.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':' | b'?');
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// 读取用户启用本程序 PAC 之前的非 GitHub 兜底代理（供本地 HTTP PAC 端点生成分流脚本）
pub fn read_pac_fallback_from_backup_or_system() -> Option<String> {
    if backup_path().exists() {
        if let Ok(bak) = secure_store::read_json::<WinInetBackup>(&backup_path()) {
            let snap = SystemProxySnapshot {
                proxy_enable: bak.proxy_enable.unwrap_or(0),
                proxy_server: bak.proxy_server,
                auto_config_url: bak.auto_config_url,
            };
            return pac_fallback(&snap);
        }
    }
    pac_fallback(&read_system_proxy())
}

/// 生成本地 HTTP PAC URL（现代 Windows 10/11 + Chrome/Edge 已禁用 file:// PAC，必须走 http://127.0.0.1）
pub fn http_pac_url(port: u16) -> String {
    let ver = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1);
    format!(
        "http://127.0.0.1:{port}/{}?v={ver}",
        gh_domains::PAC_FILENAME
    )
}

/// 应用指向本地代理 HTTP 端点的 GitHub-only PAC。
///
/// 返回 `(PAC URL, 原系统代理兜底串)`。
pub fn apply_pac(port: u16) -> Result<(String, Option<String>), String> {
    let snapshot = ensure_backup()?;
    let fallback = read_pac_fallback_from_backup_or_system().or_else(|| pac_fallback(&snapshot));
    if snapshot.auto_config_url.is_some() && fallback.is_none() && !is_our_pac_active() {
        logger::warn("检测到原有 PAC 脚本：已备份，但无法链式调用；停用/退出时将完整还原。");
    }
    // 清理旧版本残留在磁盘的 file:// PAC 文件，彻底改走本地 HTTP PAC 服务
    let _ = fileio::force_remove_file(&pac_path());
    let url = http_pac_url(port);

    #[cfg(windows)]
    {
        let key = open_settings_key(true)?;
        key.set_value("AutoConfigURL", &url)
            .map_err(|e| format!("写入 AutoConfigURL 失败：{e}"))?;
        // 保留 ProxyEnable/ProxyServer 不动：PAC 未命中 GitHub 时由 PAC 自己
        // 返回原代理，确保用户原有的 Clash/v2ray 分流不被破坏。
        refresh_wininet();
    }
    logger::info(format!(
        "GitHub-only HTTP PAC 已应用：{url}（端口 {port}，非 GitHub 兜底：{}）",
        fallback.as_deref().unwrap_or("DIRECT")
    ));
    Ok((url, fallback))
}

/// 精确还原应用前的系统代理设置。
pub fn restore() -> Result<String, String> {
    let backup_exists = backup_path().exists();
    if !backup_exists && !is_our_pac_active() {
        return Ok("系统代理无需还原".to_string());
    }

    #[cfg(windows)]
    {
        let backup = if backup_exists {
            match secure_store::read_json::<WinInetBackup>(&backup_path()) {
                Ok(b) => Some(b),
                Err(e) => {
                    logger::error(format!("系统代理备份损坏，已中止还原以保护现有设置：{e}"));
                    return Err(format!("读取系统代理备份失败：{e}"));
                }
            }
        } else {
            None
        };
        let key = open_settings_key(true)?;
        if let Some(bak) = backup {
            match bak.proxy_enable {
                Some(v) => {
                    let _ = key.set_value("ProxyEnable", &v);
                }
                None => {
                    let _ = key.delete_value("ProxyEnable");
                }
            }
            match bak.proxy_server.as_deref() {
                Some(v) => {
                    let _ = key.set_value("ProxyServer", &v);
                }
                None => {
                    let _ = key.delete_value("ProxyServer");
                }
            }
            match bak.auto_config_url.as_deref() {
                Some(v) => {
                    let _ = key.set_value("AutoConfigURL", &v);
                }
                None => {
                    let _ = key.delete_value("AutoConfigURL");
                }
            }
        } else {
            // 没有备份但我们的 PAC 仍在：只移除自己写入的 AutoConfigURL
            if is_our_pac_active() {
                let _ = key.delete_value("AutoConfigURL");
            }
        }
        refresh_wininet();
    }

    if backup_exists {
        let _ = fileio::force_remove_file(&backup_path());
    }
    let _ = fileio::force_remove_file(&pac_path());
    logger::info("系统代理/PAC 已按原始备份还原");
    Ok("系统代理与 PAC 已还原".to_string())
}

#[cfg(windows)]
fn refresh_wininet() {
    use std::ffi::c_void;
    #[link(name = "wininet")]
    extern "system" {
        fn InternetSetOptionW(
            h_internet: *mut c_void,
            dw_option: u32,
            lp_buffer: *mut c_void,
            dw_buffer_length: u32,
        ) -> i32;
    }
    const INTERNET_OPTION_REFRESH: u32 = 37;
    const INTERNET_OPTION_SETTINGS_CHANGED: u32 = 39;
    unsafe {
        let _ = InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_SETTINGS_CHANGED,
            std::ptr::null_mut(),
            0,
        );
        let _ = InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_REFRESH,
            std::ptr::null_mut(),
            0,
        );
    }
}

#[cfg(not(windows))]
fn refresh_wininet() {}

/// 当前系统代理的简要描述（诊断页/设置页共用）。
pub fn describe_system_proxy() -> String {
    let s = read_system_proxy();
    let mut parts = Vec::new();
    if s.proxy_enable != 0 {
        if let Some(server) = s.proxy_server.as_deref().filter(|v| !v.trim().is_empty()) {
            parts.push(format!("静态代理 {server}"));
        }
    }
    if let Some(pac) = s
        .auto_config_url
        .as_deref()
        .filter(|v| !v.trim().is_empty())
    {
        if pac.contains(gh_domains::PAC_FILENAME) {
            parts.push("GitHub PAC（本程序）".to_string());
        } else {
            parts.push(format!("PAC {pac}"));
        }
    }
    if parts.is_empty() {
        "未启用系统代理".to_string()
    } else {
        parts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_url_escapes_spaces_and_keeps_drive_colon() {
        let url = file_url(std::path::Path::new(
            r"C:\ProgramData\LanQiao\JS github\a.pac",
        ));
        assert!(url.starts_with("file:///C:/ProgramData/"));
        assert!(url.contains("%20"));
        assert!(url.ends_with("a.pac"));
    }

    #[test]
    fn pac_fallback_preserves_static_proxy() {
        let snap = SystemProxySnapshot {
            proxy_enable: 1,
            proxy_server: Some("http=127.0.0.1:7890;https=127.0.0.1:7890".to_string()),
            auto_config_url: None,
        };
        assert_eq!(pac_fallback(&snap).as_deref(), Some("PROXY 127.0.0.1:7890"));
    }

    #[test]
    fn pac_fallback_ignores_disabled_proxy() {
        let snap = SystemProxySnapshot {
            proxy_enable: 0,
            proxy_server: Some("127.0.0.1:7890".to_string()),
            auto_config_url: None,
        };
        assert!(pac_fallback(&snap).is_none());
    }
}
