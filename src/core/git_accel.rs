//! Git 镜像加速引擎（免管理员、跨环境保底可用）：
//! - 通过 `git config --global url.<mirror>https://github.com/.insteadOf https://github.com/`
//!   透明加速 clone/pull；
//! - 自动写入 `url.https://github.com/.pushInsteadOf https://github.com/`，保障 push 仍直连官方；
//! - 修改前备份原有 url.* 规则至 git_mirror_backup.json，验证失败自动回滚。

use crate::core::{config, download, fileio, logger};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const GITHUB_URL: &str = "https://github.com/";
const GIT_TEST_REPO: &str = "https://github.com/octocat/Hello-World.git";
const PUSH_REWRITE_KEY: &str = "url.https://github.com/.pushInsteadOf";
const GITCLONE_PREFIX: &str = "https://gitclone.com/";
const GITCLONE_REWRITE_KEY: &str = "url.https://gitclone.com/github.com/.insteadOf";
const BACKUP_FILE: &str = "git_mirror_backup.json";
const TUNING_BACKUP_FILE: &str = "git_tuning_backup.json";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const TUNING_KEYS: &[(&str, &str)] = &[
    ("http.version", "HTTP/1.1"),
    ("http.postBuffer", "524288000"),
    ("http.lowSpeedLimit", "0"),
    ("http.lowSpeedTime", "999999"),
];

#[derive(Clone, Debug, Default)]
pub struct GitMirrorStatus {
    pub git_installed: bool,
    pub enabled: bool,
    pub mirror: String,
    pub conflict_msg: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct GitMirrorBackup {
    rules: Vec<(String, String)>,
}

fn backup_path() -> PathBuf {
    config::data_dir().join(BACKUP_FILE)
}

pub fn find_git() -> Option<PathBuf> {
    if let Ok(out) = {
        let mut cmd = Command::new("where");
        cmd.arg("git");
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.output()
    } {
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout);
            if let Some(first) = txt.lines().next() {
                let p = PathBuf::from(first.trim());
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    let candidates = [
        std::env::var("ProgramFiles")
            .ok()
            .map(|p| Path::new(&p).join(r"Git\cmd\git.exe")),
        std::env::var("ProgramFiles(x86)")
            .ok()
            .map(|p| Path::new(&p).join(r"Git\cmd\git.exe")),
        std::env::var("LOCALAPPDATA")
            .ok()
            .map(|p| Path::new(&p).join(r"Programs\Git\cmd\git.exe")),
        std::env::var("USERPROFILE")
            .ok()
            .map(|p| Path::new(&p).join(r"scoop\shims\git.exe")),
    ];
    for c in candidates.into_iter().flatten() {
        if c.is_file() {
            return Some(c);
        }
    }
    None
}

/// 带超时控制执行 git 命令（超时自动强制杀整棵进程树防 git-remote-https 悬挂）
pub fn run_git(args: &[&str], timeout_secs: u64) -> Result<(bool, String, String), String> {
    let git = find_git().ok_or_else(|| "未检测到 Git，请先安装 Git for Windows".to_string())?;
    let mut cmd = Command::new(git);
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|e| format!("启动 git 失败：{e}"))?;
    let pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);

    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let out = child
                    .wait_with_output()
                    .map_err(|e| format!("读取 git 输出失败：{e}"))?;
                return Ok((
                    out.status.success(),
                    String::from_utf8_lossy(&out.stdout).to_string(),
                    String::from_utf8_lossy(&out.stderr).to_string(),
                ));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    #[cfg(windows)]
                    {
                        let mut kill = Command::new("taskkill");
                        kill.args(["/F", "/T", "/PID", &pid.to_string()])
                            .creation_flags(CREATE_NO_WINDOW);
                        let _ = kill.output();
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("git 命令超时（{timeout_secs} 秒）"));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(format!("等待 git 失败：{e}")),
        }
    }
}

fn read_url_rules() -> Vec<(String, String)> {
    let Ok((true, out, _)) = run_git(&["config", "--global", "--get-regexp", r"^url\."], 6) else {
        return Vec::new();
    };
    out.lines()
        .filter_map(|line| {
            let (k, v) = line.trim().split_once(char::is_whitespace)?;
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}

fn is_our_rule(key: &str, val: &str, allowed_mirrors: &[String]) -> Option<String> {
    if !val.eq_ignore_ascii_case(GITHUB_URL) {
        return None;
    }
    let lower = key.to_ascii_lowercase();
    if !lower.ends_with(".insteadof") {
        return None;
    }
    if lower == GITCLONE_REWRITE_KEY.to_ascii_lowercase() {
        return Some(GITCLONE_PREFIX.to_string());
    }
    for m in allowed_mirrors {
        let norm = download::normalize_prefix(m);
        let expected = format!("url.{norm}{GITHUB_URL}.insteadof").to_ascii_lowercase();
        if lower == expected {
            return Some(norm);
        }
    }
    None
}

pub fn status(cfg: &config::AppConfig) -> GitMirrorStatus {
    if find_git().is_none() {
        return GitMirrorStatus::default();
    }
    let mirrors = cfg.all_mirrors();
    let rules = read_url_rules();
    let mut st = GitMirrorStatus {
        git_installed: true,
        ..Default::default()
    };
    for (k, v) in &rules {
        if let Some(m) = is_our_rule(k, v, &mirrors) {
            st.enabled = true;
            st.mirror = m;
            return st;
        }
        if v.eq_ignore_ascii_case(GITHUB_URL)
            && k.to_ascii_lowercase().ends_with(".insteadof")
            && !k.eq_ignore_ascii_case(PUSH_REWRITE_KEY)
        {
            st.conflict_msg = Some(format!("存在已有自定义 Git 规则：{k}"));
        }
    }
    st
}

fn probe_git_mirror(prefix: &str) -> (String, bool, u32) {
    let norm = download::normalize_prefix(prefix);
    let url = if norm == GITCLONE_PREFIX {
        format!("{GITCLONE_PREFIX}github.com/octocat/Hello-World.git")
    } else {
        format!("{norm}{GIT_TEST_REPO}")
    };
    let start = Instant::now();
    match run_git(&["ls-remote", "--heads", &url], 12) {
        Ok((true, out, _)) if !out.trim().is_empty() => (
            norm,
            true,
            start.elapsed().as_millis().min(u32::MAX as u128) as u32,
        ),
        _ => (
            norm,
            false,
            start.elapsed().as_millis().min(u32::MAX as u128) as u32,
        ),
    }
}

pub fn enable(cfg: &config::AppConfig) -> Result<String, String> {
    let st = status(cfg);
    if !st.git_installed {
        return Err("未检测到 Git，请先安装 Git for Windows".to_string());
    }
    if let Some(conflict) = st.conflict_msg {
        return Err(format!("{conflict}，为避免覆盖您的自定义配置，已中止"));
    }

    let mut mirrors = cfg.all_mirrors();
    if !mirrors.iter().any(|m| m == GITCLONE_PREFIX) {
        mirrors.push(GITCLONE_PREFIX.to_string());
    }
    logger::info(format!(
        "开始并发测速 {} 个 Git 镜像节点（含 gitclone 保底）…",
        mirrors.len()
    ));

    let mut results = Vec::new();
    std::thread::scope(|s| {
        let handles: Vec<_> = mirrors
            .iter()
            .map(|m| {
                let m = m.clone();
                s.spawn(move || probe_git_mirror(&m))
            })
            .collect();
        for h in handles {
            if let Ok(r) = h.join() {
                results.push(r);
            }
        }
    });
    results.sort_by(|a, b| match (a.1, b.1) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.2.cmp(&b.2),
    });

    let Some((best_mirror, true, ms)) = results.into_iter().next() else {
        return Err(
            "所有 Git 镜像节点均测速失败，可在「偏好设置」中添加自定义镜像后重试".to_string(),
        );
    };

    // 备份原规则（仅首次）
    let bp = backup_path();
    if !bp.exists() {
        let bak = GitMirrorBackup {
            rules: read_url_rules(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&bak) {
            let _ = fileio::safe_write_bytes(&bp, json.as_bytes(), true);
        }
    }

    // 清理旧的本程序规则，再写入最优镜像 + pushInsteadOf 安全保护
    unset_our_rules(&mirrors);
    let key = if best_mirror == GITCLONE_PREFIX {
        GITCLONE_REWRITE_KEY.to_string()
    } else {
        format!("url.{best_mirror}{GITHUB_URL}.insteadOf")
    };
    let (ok1, _, err1) = run_git(&["config", "--global", &key, GITHUB_URL], 8)?;
    if !ok1 {
        let _ = disable(cfg);
        return Err(format!("写入 Git 镜像规则失败：{err1}"));
    }
    let _ = run_git(&["config", "--global", PUSH_REWRITE_KEY, GITHUB_URL], 8);

    // 验证生效
    match run_git(&["ls-remote", "--heads", GIT_TEST_REPO], 15) {
        Ok((true, out, _)) if !out.trim().is_empty() => {
            logger::info(format!(
                "Git 镜像加速已启用：{best_mirror}（{ms}ms，push 仍直连官方）"
            ));
            Ok(format!("Git 镜像加速已启用：{best_mirror}（{ms}ms）"))
        }
        Ok((_, _, err)) => {
            let _ = disable(cfg);
            Err(format!("Git 镜像验证未通过，已自动回滚：{}", err.trim()))
        }
        Err(e) => {
            let _ = disable(cfg);
            Err(format!("Git 镜像验证失败，已自动回滚：{e}"))
        }
    }
}

fn unset_our_rules(mirrors: &[String]) {
    let rules = read_url_rules();
    for (k, v) in rules {
        if is_our_rule(&k, &v, mirrors).is_some() || k.eq_ignore_ascii_case(PUSH_REWRITE_KEY) {
            let _ = run_git(&["config", "--global", "--unset-all", &k], 6);
        }
    }
}

pub fn disable(cfg: &config::AppConfig) -> Result<String, String> {
    if find_git().is_none() {
        return Err("未检测到 Git".to_string());
    }
    let mirrors = cfg.all_mirrors();
    unset_our_rules(&mirrors);

    let bp = backup_path();
    if bp.exists() {
        if let Ok(txt) = fs::read_to_string(&bp) {
            if let Ok(bak) = serde_json::from_str::<GitMirrorBackup>(&txt) {
                for (k, v) in bak.rules {
                    if is_our_rule(&k, &v, &mirrors).is_none() {
                        let _ = run_git(&["config", "--global", &k, &v], 6);
                    }
                }
            }
        }
        let _ = fileio::force_remove_file(&bp);
    }
    logger::info("Git 镜像加速已停用并恢复原有配置");
    Ok("Git 镜像加速已停用".to_string())
}

// ---------------------------------------------------------------------------
// Git 协议级传输调优（免管理员：HTTP/1.1 防 curl 92 断流 + 500MB Buffer + 防弱网超时）
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Default)]
struct GitTuningBackup {
    entries: Vec<(String, Option<String>)>,
}

fn tuning_backup_path() -> PathBuf {
    config::data_dir().join(TUNING_BACKUP_FILE)
}

pub fn git_tuning_is_enabled() -> bool {
    if find_git().is_none() {
        return false;
    }
    let ver = run_git(&["config", "--global", "--get", "http.version"], 5)
        .ok()
        .filter(|(ok, _, _)| *ok)
        .map(|(_, o, _)| o.trim().to_string());
    let buf = run_git(&["config", "--global", "--get", "http.postBuffer"], 5)
        .ok()
        .filter(|(ok, _, _)| *ok)
        .map(|(_, o, _)| o.trim().to_string());
    ver.as_deref() == Some("HTTP/1.1") && buf.as_deref() == Some("524288000")
}

pub fn toggle_git_tuning() -> Result<(bool, String), String> {
    if find_git().is_none() {
        return Err("未检测到 Git，请先安装 Git for Windows".to_string());
    }
    if git_tuning_is_enabled() {
        let bp = tuning_backup_path();
        if bp.exists() {
            if let Ok(txt) = fs::read_to_string(&bp) {
                if let Ok(bak) = serde_json::from_str::<GitTuningBackup>(&txt) {
                    for (k, old_v) in bak.entries {
                        match old_v {
                            Some(v) => {
                                let _ = run_git(&["config", "--global", &k, &v], 6);
                            }
                            None => {
                                let _ = run_git(&["config", "--global", "--unset-all", &k], 6);
                            }
                        }
                    }
                }
            }
            let _ = fileio::force_remove_file(&bp);
        } else {
            for (k, _) in TUNING_KEYS {
                let _ = run_git(&["config", "--global", "--unset-all", k], 6);
            }
        }
        logger::info("Git 传输调优已关闭并恢复原配置");
        Ok((false, "已还原 Git 传输参数".to_string()))
    } else {
        let bp = tuning_backup_path();
        if !bp.exists() {
            let mut entries = Vec::new();
            for (k, _) in TUNING_KEYS {
                let old = run_git(&["config", "--global", "--get", k], 5)
                    .ok()
                    .filter(|(ok, _, _)| *ok)
                    .map(|(_, o, _)| o.trim().to_string())
                    .filter(|s| !s.is_empty());
                entries.push(((*k).to_string(), old));
            }
            if let Ok(json) = serde_json::to_string_pretty(&GitTuningBackup { entries }) {
                let _ = fileio::safe_write_bytes(&bp, json.as_bytes(), true);
            }
        }
        for (k, v) in TUNING_KEYS {
            let (ok, _, err) = run_git(&["config", "--global", k, v], 6)?;
            if !ok {
                return Err(format!("设置 git {k} 失败：{err}"));
            }
        }
        logger::info("已启用 Git 传输调优（HTTP/1.1 + 500MB Buffer + 防弱网断流）");
        Ok((
            true,
            "Git 传输调优已启用（HTTP/1.1 + 500MB 缓冲）".to_string(),
        ))
    }
}
