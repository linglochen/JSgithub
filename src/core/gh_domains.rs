//! GitHub 专属域名判定（代理 / PAC / 访问记录共用）
//!
//! 注意：这里刻意不复用 `hosts::ALLOWED_DOMAIN_SUFFIXES`。
//! hosts 白名单为了兼容 GitHub 的 CDN 资源，包含 `fastly.net`、`amazonaws.com`
//! 等泛后缀；若直接用于代理分流，会把大量非 GitHub 流量也送进本地代理。
//! 本模块只承认 GitHub 自有域名，以及“域名中确实含 github”的 Fastly/S3 资源域。

/// 明确属于 GitHub 的域名后缀（含子域名）。
pub const GITHUB_HOST_SUFFIXES: &[&str] = &[
    "github.com",
    "github.io",
    "github.blog",
    "github.community",
    "githubstatus.com",
    "githubcopilot.com",
    "githubusercontent.com",
    "githubassets.com",
];

/// PAC 文件名（放在数据目录，file:// 方式交给 WinINET）。
pub const PAC_FILENAME: &str = "jsgithub_proxy.pac";

/// 判断 host 是否应走 GitHub 加速代理。
///
/// 规则与「访问记录」保持一致，避免出现“记录里算 GitHub、代理却不接管”的割裂。
pub fn is_github_host(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    if GITHUB_HOST_SUFFIXES
        .iter()
        .any(|suffix| h == *suffix || h.ends_with(&format!(".{suffix}")))
    {
        return true;
    }
    // GitHub 资源 CDN：github.global.ssl.fastly.net、github-com.s3.amazonaws.com 等。
    // 只用“含 github”约束，绝不能把整个 fastly/amazonaws 都代理掉。
    (h.ends_with(".fastly.net") || h.ends_with(".amazonaws.com")) && h.contains("github")
}

/// 从 `host:port` / `[ipv6]:port` 中取出 host。
pub fn host_of_authority(authority: &str) -> Option<String> {
    let auth = authority.trim();
    if auth.is_empty() {
        return None;
    }
    if let Some(rest) = auth.strip_prefix('[') {
        let (host, _) = rest.split_once(']')?;
        return (!host.is_empty()).then(|| host.to_ascii_lowercase());
    }
    let host = auth.rsplit_once(':').map(|(h, _)| h).unwrap_or(auth);
    let host = host.trim().trim_end_matches('.');
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// 从绝对 URL 中取出 host。
#[allow(dead_code)]
pub fn host_of_url(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r)?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority
        .rsplit_once('@')
        .map(|(_, r)| r)
        .unwrap_or(authority);
    host_of_authority(authority)
}

/// 生成仅供 GitHub 域名使用的 PAC 脚本。
///
/// - GitHub 域名 → 本地 HTTP 代理；代理不可用时回落 DIRECT（避免把用户网络打死）。
/// - 其它域名、内网、localhost → DIRECT，绝不影响系统正常流量。
#[allow(dead_code)]
pub fn pac_script(port: u16) -> String {
    pac_script_with_fallback(port, None)
}

/// 生成 PAC 脚本，并可保留用户原有的静态代理作为非 GitHub 流量的默认出口。
///
/// 当用户原本就开着 Clash/v2ray 系统代理时，直接把非 GitHub 流量改成 DIRECT
/// 会破坏用户现有网络；因此这里把原代理原样写回 PAC 的兜底分支。PAC 自身仍只
/// 把 GitHub 域名交给本地加速代理，其余域名行为与启用前保持一致。
pub fn pac_script_with_fallback(port: u16, fallback_proxy: Option<&str>) -> String {
    let proxy = format!("PROXY 127.0.0.1:{port}; DIRECT");
    let default_route = fallback_proxy
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("DIRECT");
    let mut github_rules = String::new();
    for suffix in GITHUB_HOST_SUFFIXES {
        github_rules.push_str(&format!(
            "  if (host == \"{suffix}\" || shExpMatch(host, \"*.{suffix}\")) return \"{proxy}\";\n"
        ));
    }
    format!(
        r#"// JSgithub v1.3 · GitHub-only PAC
// 仅接管 GitHub 域名；其余流量保持用户原有出口（无系统代理时 DIRECT）。
function FindProxyForURL(url, host) {{
  host = host.toLowerCase();
  // 本机与内网一律直连，避免任何回环/局域网访问被代理。
  if (isPlainHostName(host) ||
      shExpMatch(host, "localhost") ||
      shExpMatch(host, "127.*") ||
      shExpMatch(host, "10.*") ||
      shExpMatch(host, "192.168.*") ||
      shExpMatch(host, "172.16.*") || shExpMatch(host, "172.17.*") ||
      shExpMatch(host, "172.18.*") || shExpMatch(host, "172.19.*") ||
      shExpMatch(host, "172.2?.*") || shExpMatch(host, "172.30.*") ||
      shExpMatch(host, "172.31.*") ||
      shExpMatch(host, "169.254.*") ||
      shExpMatch(host, "*.local")) return "DIRECT";

{github_rules}  // 仅 GitHub 自有 CDN：域名里必须含 github，避免误伤整个 Fastly/S3。
  if ((shExpMatch(host, "*.fastly.net") || shExpMatch(host, "*.amazonaws.com")) &&
      shExpMatch(host, "*github*")) return "{proxy}";

  return "{default_route}";
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_github_hosts_and_rejects_lookalikes() {
        for h in [
            "github.com",
            "api.github.com",
            "codeload.github.com",
            "raw.githubusercontent.com",
            "github.githubassets.com",
            "github.global.ssl.fastly.net",
            "github-com.s3.amazonaws.com",
            "alice.github.io",
        ] {
            assert!(is_github_host(h), "{h} 应判定为 GitHub");
        }
        for h in [
            "example.com",
            "github.com.evil.example",
            "notgithub.com",
            "example.fastly.net",
            "s3.amazonaws.com",
            "github.io.evil.example",
            "",
        ] {
            assert!(!is_github_host(h), "{h} 不应判定为 GitHub");
        }
    }

    #[test]
    fn host_parsing_handles_ports_and_ipv6() {
        assert_eq!(
            host_of_authority("api.github.com:443").as_deref(),
            Some("api.github.com")
        );
        assert_eq!(host_of_authority("[::1]:8080").as_deref(), Some("::1"));
        assert_eq!(
            host_of_url("https://user@github.com:443/a/b?x=1#f").as_deref(),
            Some("github.com")
        );
        assert!(host_of_url("not-a-url").is_none());
    }

    #[test]
    fn pac_only_routes_github_domains() {
        let pac = pac_script(17890);
        assert!(pac.contains("PROXY 127.0.0.1:17890; DIRECT"));
        assert!(pac.contains("host == \"github.com\""));
        assert!(pac.contains("*.githubusercontent.com"));
        assert!(pac.contains("return \"DIRECT\";"));
        // 泛 CDN 必须带 github 约束
        assert!(pac.contains("shExpMatch(host, \"*github*\")"));
    }
}
