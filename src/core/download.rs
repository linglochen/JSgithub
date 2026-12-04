//! 下载加速链接生成（gh-proxy 镜像集群 + jsDelivr 全球 CDN Raw 加速）与防假 200 镜像测速

use crate::core::{config, logger};
use std::time::{Duration, Instant};

const MIRROR_PROBE_TARGET: &str =
    "https://github.com/octocat/Hello-World/archive/refs/heads/master.zip";
const FILE_PATH_MARKERS: &[&str] = &["/archive/", "/releases/", "/raw/", "/blob/"];

#[cfg(test)]
pub const JSDELIVR_FASTLY: &str = "https://fastly.jsdelivr.net/gh/";
#[cfg(test)]
pub const JSDELIVR_CF: &str = "https://testingcf.jsdelivr.net/gh/";

#[derive(Clone, Debug)]
pub struct MirrorProbeResult {
    pub prefix: String,
    pub ok: bool,
    pub latency_ms: u32,
    pub error: Option<String>,
}

pub fn normalize_prefix(prefix: &str) -> String {
    format!("{}/", prefix.trim().trim_end_matches('/'))
}

pub fn is_valid_github_url(url: &str) -> bool {
    let u = url.trim();
    let rest = if let Some(r) = u.strip_prefix("https://") {
        r
    } else if let Some(r) = u.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("").to_ascii_lowercase();
    host == "github.com" || host == "raw.githubusercontent.com"
}

/// 尝试将 raw.githubusercontent.com 或 github.com/.../blob/... 转为 jsDelivr 全球 CDN 直链
pub fn try_build_jsdelivr_url(cdn_base: &str, raw_url: &str) -> Option<String> {
    let u = raw_url.trim();
    let stripped = u
        .strip_prefix("https://")
        .or_else(|| u.strip_prefix("http://"))?;

    // 1. raw.githubusercontent.com/<owner>/<repo>/<branch>/<path...>
    if let Some(rest) = stripped.strip_prefix("raw.githubusercontent.com/") {
        let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() >= 4 {
            let owner = segs[0];
            let repo = segs[1];
            let branch = segs[2];
            let file_path = segs[3..].join("/");
            return Some(format!(
                "{}{owner}/{repo}@{branch}/{file_path}",
                normalize_prefix(cdn_base)
            ));
        }
    }

    // 2. github.com/<owner>/<repo>/blob/<branch>/<path...> 或 /raw/<branch>/<path...>
    if let Some(rest) = stripped.strip_prefix("github.com/") {
        let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() >= 5 && (segs[2] == "blob" || segs[2] == "raw") {
            let owner = segs[0];
            let repo = segs[1];
            let branch = segs[3];
            let file_path = segs[4..].join("/");
            return Some(format!(
                "{}{owner}/{repo}@{branch}/{file_path}",
                normalize_prefix(cdn_base)
            ));
        }
    }
    None
}

/// 识别 GitHub 链接类型并生成加速链接（支持 gh-proxy 代理前缀 & jsDelivr CDN）
pub fn resolve_and_build(
    prefix: &str,
    raw_url: &str,
    branch: &str,
) -> Result<(String, String), String> {
    let url = raw_url.trim();
    if url.is_empty() {
        return Err("请先粘贴 GitHub 链接".to_string());
    }
    if !is_valid_github_url(url) {
        return Err("仅支持 github.com 或 raw.githubusercontent.com 链接".to_string());
    }
    let norm_prefix = normalize_prefix(prefix);
    if !norm_prefix.starts_with("https://") {
        return Err("镜像地址必须以 https:// 开头".to_string());
    }

    // 若用户选择了 jsDelivr CDN 节点，转换单文件 Raw/Blob 链接
    if norm_prefix.contains("jsdelivr.net/gh/") {
        return match try_build_jsdelivr_url(&norm_prefix, url) {
            Some(cdn_url) => {
                logger::info(format!("下载加速链接生成（jsDelivr CDN）：{cdn_url}"));
                Ok(("jsDelivr CDN".to_string(), cdn_url))
            }
            None => Err(
                "jsDelivr CDN 仅支持单文件 Raw / Blob 链接，仓库/Release 请改选 gh-proxy 节点"
                    .to_string(),
            ),
        };
    }

    let br = if branch.trim().eq_ignore_ascii_case("master") {
        "master"
    } else {
        "main"
    };

    let (kind, resolved) = if url.contains("raw.githubusercontent.com/")
        || FILE_PATH_MARKERS.iter().any(|m| url.contains(m))
    {
        ("直链文件", url.to_string())
    } else {
        let stripped = url
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_start_matches("github.com/");
        let segs: Vec<&str> = stripped
            .split(&['/', '?', '#'][..])
            .filter(|s| !s.is_empty())
            .collect();
        if segs.len() >= 2 {
            let owner = segs[0];
            let repo = segs[1].trim_end_matches(".git");
            (
                "仓库源码包",
                format!("https://github.com/{owner}/{repo}/archive/refs/heads/{br}.zip"),
            )
        } else {
            ("GitHub 链接", url.to_string())
        }
    };

    let accel = format!("{norm_prefix}{resolved}");
    logger::info(format!("下载加速链接生成（{kind}）：{accel}"));
    Ok((kind.to_string(), accel))
}

/// 真实探测镜像节点：严格校验 ZIP 魔数 `PK`（0x50 0x4B），过滤返回 HTML 报错/广告页的“假 200”节点
pub fn probe_mirror(prefix: &str, timeout_secs: u64) -> MirrorProbeResult {
    let norm = normalize_prefix(prefix);
    let url = format!("{norm}{MIRROR_PROBE_TARGET}");
    let start = Instant::now();
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(timeout_secs))
        .timeout_read(Duration::from_secs(timeout_secs))
        .user_agent(&format!("JSgithub/{}", config::APP_VERSION))
        .build();

    match agent.get(&url).call() {
        Ok(resp) => {
            let mut buf = [0u8; 64];
            let mut reader = resp.into_reader();
            let n = std::io::Read::read(&mut reader, &mut buf).unwrap_or(0);
            let ms = start.elapsed().as_millis().min(u32::MAX as u128) as u32;
            if n >= 2 && buf[0] == b'P' && buf[1] == b'K' {
                logger::debug(format!("镜像节点验证通过（ZIP 魔数匹配）：{norm} ({ms}ms)"));
                MirrorProbeResult {
                    prefix: norm,
                    ok: true,
                    latency_ms: ms.max(1),
                    error: None,
                }
            } else {
                logger::debug(format!(
                    "镜像节点返回非 ZIP 内容（疑似广告/限流页）：{norm}"
                ));
                MirrorProbeResult {
                    prefix: norm,
                    ok: false,
                    latency_ms: ms.max(1),
                    error: Some("返回非有效 ZIP（被限流或已失效）".to_string()),
                }
            }
        }
        Err(e) => MirrorProbeResult {
            prefix: norm,
            ok: false,
            latency_ms: start.elapsed().as_millis().min(u32::MAX as u128) as u32,
            error: Some(e.to_string().chars().take(80).collect()),
        },
    }
}

pub fn probe_mirrors(prefixes: &[String]) -> Vec<MirrorProbeResult> {
    let mut results = Vec::new();
    std::thread::scope(|s| {
        let handles: Vec<_> = prefixes
            .iter()
            .map(|p| {
                let p = p.clone();
                s.spawn(move || probe_mirror(&p, 5))
            })
            .collect();
        for h in handles {
            if let Ok(r) = h.join() {
                results.push(r);
            }
        }
    });
    results.sort_by(|a, b| match (a.ok, b.ok) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.latency_ms.cmp(&b.latency_ms),
    });
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_jsdelivr_cdn_conversion() {
        let raw = "https://raw.githubusercontent.com/octocat/Hello-World/master/README";
        assert_eq!(
            try_build_jsdelivr_url(JSDELIVR_FASTLY, raw).as_deref(),
            Some("https://fastly.jsdelivr.net/gh/octocat/Hello-World@master/README")
        );
        let blob = "https://github.com/octocat/Hello-World/blob/main/dir/a.txt";
        assert_eq!(
            try_build_jsdelivr_url(JSDELIVR_CF, blob).as_deref(),
            Some("https://testingcf.jsdelivr.net/gh/octocat/Hello-World@main/dir/a.txt")
        );
    }
}
