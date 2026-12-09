//! 系统代理检测与 Git 代理一键开关（环境变量 + Windows WinINET 注册表）

use crate::core::{config, fileio, git_accel, logger};
use serde::{Deserialize, Serialize};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const BACKUP_FILE: &str = "git_proxy_backup.json";

#[derive(Clone, Debug, Default)]
pub struct ProxyInfo {
    pub enabled: bool,
    pub server: String,
    pub source: String,
    pub reachable: bool,
    pub latency_ms: Option<u32>,
}

impl ProxyInfo {
    pub fn describe(&self) -> String {
        if !self.enabled {
            return "未检测到系统代理".to_string();
        }
        if self.reachable {
            format!(
                "{}（{}，可达 {}ms）",
                self.server,
                self.source,
                self.latency_ms.unwrap_or(0)
            )
        } else {
            format!("{}（{}，端口不可达）", self.server, self.source)
        }
    }

    pub fn normalized_url(&self) -> String {
        let s = self.server.trim();
        if s.contains("://") {
            s.to_string()
        } else {
            format!("http://{s}")
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct GitProxyBackup {
    http_proxy: Option<String>,
    https_proxy: Option<String>,
}

fn backup_path() -> PathBuf {
    config::config_dir().join(BACKUP_FILE)
}

fn detect_raw_proxy() -> Option<(String, String)> {
    // 1. 环境变量优先
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
    ] {
        if let Ok(val) = std::env::var(key) {
            let v = val.trim();
            if !v.is_empty() {
                return Some((v.to_string(), format!("环境变量 {key}")));
            }
        }
    }
    // 2. Windows WinINET 注册表
    #[cfg(windows)]
    {
        use winreg::enums::*;
        use winreg::RegKey;
        if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        {
            let enabled: u32 = key.get_value("ProxyEnable").unwrap_or(0);
            if enabled != 0 {
                if let Ok(server) = key.get_value::<String, _>("ProxyServer") {
                    let s = parse_wininet_server(&server);
                    if !s.is_empty() {
                        return Some((s, "系统代理".to_string()));
                    }
                }
            }
            if let Ok(pac) = key.get_value::<String, _>("AutoConfigURL") {
                let p = pac.trim();
                if !p.is_empty() {
                    return Some((p.to_string(), "PAC 脚本".to_string()));
                }
            }
        }
    }
    None
}

/// 只返回可直接转发的 HTTP/SOCKS 上游代理，不把 PAC 脚本当成上游。
/// 供 v1.3 本地加速代理“复用系统代理”模式使用。
pub fn detect_upstream_proxy() -> Option<(String, String)> {
    // 1. Windows WinINET 静态代理（ProxyServer），PAC 由本程序自己接管
    #[cfg(windows)]
    {
        use winreg::enums::*;
        use winreg::RegKey;
        if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        {
            let enabled: u32 = key.get_value("ProxyEnable").unwrap_or(0);
            if enabled != 0 {
                if let Ok(server) = key.get_value::<String, _>("ProxyServer") {
                    let s = parse_wininet_server(&server);
                    if !s.is_empty() {
                        return Some((normalize_proxy_url(&s), "系统代理".to_string()));
                    }
                }
            }
        }
    }
    // 2. 环境变量（仅在系统未启用静态代理时兜底）
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
    ] {
        if let Ok(val) = std::env::var(key) {
            let v = val.trim();
            if !v.is_empty() && !v.to_ascii_lowercase().starts_with("pac") {
                return Some((normalize_proxy_url(v), format!("环境变量 {key}")));
            }
        }
    }
    None
}

fn normalize_proxy_url(server: &str) -> String {
    let s = server.trim();
    if s.contains("://") {
        s.to_string()
    } else {
        format!("http://{s}")
    }
}

fn parse_wininet_server(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.contains('=') {
        return trimmed.to_string();
    }
    let mut fallback = String::new();
    for seg in trimmed.split(';') {
        if let Some((proto, addr)) = seg.split_once('=') {
            let p = proto.trim().to_ascii_lowercase();
            let a = addr.trim();
            if p == "https" {
                return a.to_string();
            }
            if p == "http" && fallback.is_empty() {
                fallback = a.to_string();
            }
            if p == "socks" && fallback.is_empty() {
                fallback = format!("socks5://{a}");
            }
        }
    }
    fallback
}

fn extract_host_port(server: &str) -> Option<(String, u16)> {
    let s = server.trim();
    let without_scheme = s.split_once("://").map(|(_, r)| r).unwrap_or(s);
    let without_auth = without_scheme
        .rsplit_once('@')
        .map(|(_, r)| r)
        .unwrap_or(without_scheme);
    let host_port = without_auth.split('/').next()?;
    let (host, port_str) = host_port.rsplit_once(':')?;
    let port: u16 = port_str.parse().ok()?;
    Some((host.trim_matches(&['[', ']'][..]).to_string(), port))
}

pub fn detect_and_verify() -> ProxyInfo {
    let Some((server, source)) = detect_raw_proxy() else {
        return ProxyInfo::default();
    };
    let mut info = ProxyInfo {
        enabled: true,
        server: server.clone(),
        source,
        reachable: false,
        latency_ms: None,
    };
    if let Some((host, port)) = extract_host_port(&server) {
        let start = Instant::now();
        if let Ok(mut addrs) = format!("{host}:{port}").to_socket_addrs() {
            if let Some(addr) = addrs.next() {
                if TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok() {
                    info.reachable = true;
                    info.latency_ms =
                        Some(start.elapsed().as_millis().min(u32::MAX as u128) as u32);
                }
            }
        }
    }
    info
}

pub fn get_git_proxy() -> (Option<String>, Option<String>) {
    let read_key = |k: &str| -> Option<String> {
        git_accel::run_git(&["config", "--global", "--get", k], 5)
            .ok()
            .filter(|(ok, _, _)| *ok)
            .map(|(_, out, _)| out.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    (read_key("http.proxy"), read_key("https.proxy"))
}

pub fn git_proxy_is_enabled() -> bool {
    let (h, s) = get_git_proxy();
    h.is_some() || s.is_some()
}

pub fn toggle_git_proxy() -> Result<(bool, String), String> {
    if git_proxy_is_enabled() {
        clear_git_proxy()?;
        Ok((false, "已清除 Git 代理并恢复原有配置".to_string()))
    } else {
        let info = detect_and_verify();
        if !info.enabled {
            return Err("未检测到系统代理，无法配置 Git 代理".to_string());
        }
        if !info.reachable {
            return Err(format!(
                "检测到系统代理 {} 但端口不可达，请先确认代理软件已启动",
                info.server
            ));
        }
        let url = info.normalized_url();
        set_git_proxy(&url)?;
        Ok((true, format!("已为 Git 配置全局代理：{url}")))
    }
}

fn set_git_proxy(proxy_url: &str) -> Result<(), String> {
    let (old_http, old_https) = get_git_proxy();
    let bp = backup_path();
    if !bp.exists() {
        let bak = GitProxyBackup {
            http_proxy: old_http,
            https_proxy: old_https,
        };
        let _ = crate::core::secure_store::write_json(&bp, &bak);
    }
    for key in ["http.proxy", "https.proxy"] {
        let (ok, _, err) = git_accel::run_git(&["config", "--global", key, proxy_url], 8)?;
        if !ok {
            return Err(format!("写入 git {key} 失败：{err}"));
        }
    }
    logger::info(format!("已启用 Git 代理：{proxy_url}"));
    Ok(())
}

fn clear_git_proxy() -> Result<(), String> {
    let _ = git_accel::run_git(&["config", "--global", "--unset-all", "http.proxy"], 8);
    let _ = git_accel::run_git(&["config", "--global", "--unset-all", "https.proxy"], 8);

    let bp = backup_path();
    if bp.exists() {
        if let Ok(bak) = crate::core::secure_store::read_json::<GitProxyBackup>(&bp) {
            if let Some(h) = bak.http_proxy {
                let _ = git_accel::run_git(&["config", "--global", "http.proxy", &h], 8);
            }
            if let Some(s) = bak.https_proxy {
                let _ = git_accel::run_git(&["config", "--global", "https.proxy", &s], 8);
            }
        }
        let _ = fileio::force_remove_file(&bp);
    }
    logger::info("已关闭 Git 代理并还原备份");
    Ok(())
}
