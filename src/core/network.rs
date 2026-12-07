//! 网络测速与验证模块：
//! 1. 并发 TCP 443 延迟测速（16 并发，2 次采样取最小值）
//! 2. 真实 HTTPS 下载吞吐速度实测（直连指定 IP + TLS SNI，统计真实字节/耗时，精确得出 KB/s 与 MB/s）
//! 3. rustls 真实 TLS 握手证书链 + SNI 域名严格校验
//! 4. 多源拉取 hosts 清单
//! 5. 端到端 GitHub 连通性与真实速度诊断

use crate::core::{config, hosts, logger, proxy};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const TEST_PORT: u16 = 443;
pub const TEST_ATTEMPTS: usize = 2;
pub const MAX_TCP_WORKERS: usize = 16;
pub const MAX_TLS_WORKERS: usize = 8;
pub const MAX_SPEED_WORKERS: usize = 4;
pub const TLS_VERIFY_TIMEOUT_SECS: f64 = 3.0;
const SPEED_SAMPLE_TARGET_BYTES: usize = 384 * 1024;
const SPEED_SAMPLE_WINDOW_MS: u64 = 2500;

pub const REASON_TIMEOUT: &str = "超时";
pub const REASON_REFUSED: &str = "拒绝连接";
pub const REASON_RESET: &str = "连接被重置";
pub const REASON_UNREACHABLE: &str = "不可达";
pub const REASON_TLS: &str = "TLS 证书校验失败";
pub const REASON_FAILED: &str = "失败";

pub const TLS_VERIFY_DOMAINS: &[&str] = &[
    "github.com",
    "api.github.com",
    "codeload.github.com",
    "gist.github.com",
    "raw.githubusercontent.com",
    "objects.githubusercontent.com",
    "avatars.githubusercontent.com",
    "user-images.githubusercontent.com",
    "media.githubusercontent.com",
    "private-user-images.githubusercontent.com",
    "camo.githubusercontent.com",
    "github.githubassets.com",
];

#[derive(Clone, Debug)]
pub struct ProbeResult {
    pub latency_ms: Option<u32>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SpeedResult {
    pub speed_kbps: Option<f64>,
    pub latency_ms: Option<u32>,
    pub bytes: usize,
    pub elapsed_ms: u32,
    pub reason: Option<String>,
}

impl SpeedResult {
    pub fn format_speed(kbps: f64) -> String {
        if kbps >= 1024.0 {
            format!("{:.2} MB/s", kbps / 1024.0)
        } else if kbps >= 10.0 {
            format!("{:.0} KB/s", kbps)
        } else {
            format!("{:.1} KB/s", kbps)
        }
    }
}

#[derive(Clone, Debug)]
pub struct TlsCheckResult {
    pub ok: bool,
    pub is_cert_error: bool,
    pub reason: Option<String>,
    pub https_ms: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct LinkCheck {
    pub domain: String,
    pub detail: String,
    pub ok: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ConnectivityReport {
    pub summary: String,
    pub level: i32, // 0=未测 1=畅通 2=部分受限 3=不可达
    pub github_detail: String,
    pub raw_detail: String,
    pub overall: String,
    pub proxy_detail: String,
    pub tested_at: String,
    pub proxy_enabled: bool,
    pub links: Vec<LinkCheck>,
}

impl ConnectivityReport {
    /// 根据各链路结果重算总体结论；自动切换后只更新单条链路时复用。
    pub fn recompute_summary(&mut self) {
        let total = self.links.len();
        let ok = self.links.iter().filter(|l| l.ok).count();
        let failed: Vec<&str> = self
            .links
            .iter()
            .filter(|l| !l.ok)
            .map(|l| l.domain.as_str())
            .collect();
        if total == 0 {
            return;
        }
        if ok == total {
            self.level = 1;
            self.summary = "访问畅通".to_string();
            self.overall = format!("{total} 条核心链路均正常");
        } else if ok > 0 {
            self.level = 2;
            self.summary = "部分链路受限".to_string();
            self.overall = format!("{ok}/{total} 条正常，受限：{}", failed.join("、"));
        } else {
            self.level = 3;
            self.summary = "无法直连".to_string();
            self.overall = if self.proxy_enabled {
                "检测到系统代理，可改用 Git 代理或镜像".to_string()
            } else {
                "可点击一键开启加速或切换 Git 镜像".to_string()
            };
        }
    }
}

fn tls_client_config() -> Arc<ClientConfig> {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    Arc::clone(CFG.get_or_init(|| {
        let root_store = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("初始化 rustls 协议版本失败")
            .with_root_certificates(root_store)
            .with_no_client_auth();
        Arc::new(cfg)
    }))
}

pub fn is_tls_verify_domain(domain: &str) -> bool {
    let d = domain.to_ascii_lowercase();
    TLS_VERIFY_DOMAINS.iter().any(|x| *x == d)
}

fn classify_io_error(err: &io::Error) -> &'static str {
    match err.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => REASON_TIMEOUT,
        io::ErrorKind::ConnectionRefused => REASON_REFUSED,
        io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::BrokenPipe
        | io::ErrorKind::UnexpectedEof => REASON_RESET,
        _ => match err.raw_os_error() {
            Some(10060) => REASON_TIMEOUT,
            Some(10061) => REASON_REFUSED,
            Some(10053) | Some(10054) => REASON_RESET,
            Some(10051) | Some(10065) => REASON_UNREACHABLE,
            _ => REASON_FAILED,
        },
    }
}

pub fn tcp_connect_ip(ip_str: &str, port: u16, timeout: Duration) -> ProbeResult {
    let Ok(ip) = ip_str.trim().parse::<IpAddr>() else {
        return ProbeResult {
            latency_ms: None,
            reason: Some("非法 IP".to_string()),
        };
    };
    let addr = SocketAddr::new(ip, port);
    let start = Instant::now();
    match TcpStream::connect_timeout(&addr, timeout) {
        Ok(stream) => {
            let ms = start.elapsed().as_millis().min(u32::MAX as u128) as u32;
            drop(stream);
            ProbeResult {
                latency_ms: Some(ms.max(1)),
                reason: None,
            }
        }
        Err(e) => ProbeResult {
            latency_ms: None,
            reason: Some(classify_io_error(&e).to_string()),
        },
    }
}

fn probe_ip(ip: &str, timeout: Duration, attempts: usize) -> ProbeResult {
    let first = tcp_connect_ip(ip, TEST_PORT, timeout);
    let Some(mut best_ms) = first.latency_ms else {
        logger::debug(format!(
            "TCP 443 失败 {ip}: {}",
            first.reason.as_deref().unwrap_or(REASON_FAILED)
        ));
        return first;
    };
    for _ in 1..attempts.max(1) {
        let extra = tcp_connect_ip(ip, TEST_PORT, timeout);
        if let Some(ms) = extra.latency_ms {
            best_ms = best_ms.min(ms);
        }
    }
    logger::debug(format!("TCP 443 采样 {ip}: {best_ms} ms"));
    ProbeResult {
        latency_ms: Some(best_ms),
        reason: None,
    }
}

/// 并发 TCP 443 延迟测速
pub fn test_ips_concurrent<F>(
    ips: &[String],
    timeout_secs: f64,
    cancel: &Arc<AtomicBool>,
    progress_cb: F,
) -> HashMap<String, ProbeResult>
where
    F: Fn(usize, usize) + Send + Sync,
{
    let mut unique: Vec<String> = ips
        .iter()
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    unique.sort();
    let total = unique.len();
    if total == 0 {
        return HashMap::new();
    }

    let timeout = Duration::from_secs_f64(timeout_secs.clamp(0.3, 10.0));
    let workers = MAX_TCP_WORKERS.min(total);
    let started = Instant::now();
    logger::info(format!(
        "开始对 {total} 个 IP 延迟测速（TCP {TEST_PORT}，超时 {:.1} 秒，并发 {workers}）",
        timeout.as_secs_f64()
    ));

    let next_idx = AtomicUsize::new(0);
    let done_cnt = AtomicUsize::new(0);
    let results: Mutex<HashMap<String, ProbeResult>> = Mutex::new(HashMap::with_capacity(total));
    let cb_ref = &progress_cb;

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                if idx >= total {
                    break;
                }
                let ip = &unique[idx];
                let res = probe_ip(ip, timeout, TEST_ATTEMPTS);
                if let Ok(mut map) = results.lock() {
                    map.insert(ip.clone(), res);
                }
                let done = done_cnt.fetch_add(1, Ordering::AcqRel) + 1;
                cb_ref(done, total);
            });
        }
    });

    let map = results.into_inner().unwrap_or_default();
    let ok_cnt = map.values().filter(|r| r.latency_ms.is_some()).count();
    logger::info(format!(
        "延迟测速{}：{ok_cnt}/{total} 个 IP 可用，耗时 {:.1} 秒",
        if cancel.load(Ordering::Acquire) {
            "已取消"
        } else {
            "完成"
        },
        started.elapsed().as_secs_f64()
    ));
    map
}

/// 根据目标域名选择对应节点上真实可拉取的 HTTPS 测速载荷 (sni_host, path)
fn speed_probe_target(domain: &str) -> (&'static str, &'static str) {
    let d = domain.to_ascii_lowercase();
    if d == "github.com" || d == "gist.github.com" {
        ("github.com", "/torvalds/linux")
    } else if d == "codeload.github.com" {
        (
            "codeload.github.com",
            "/octocat/Hello-World/zip/refs/heads/master",
        )
    } else if d == "api.github.com" {
        ("api.github.com", "/repos/torvalds/linux")
    } else if d.ends_with("githubusercontent.com") || d.ends_with("fastly.net") {
        // Fastly 共享 CDN 节点：拉取 Linux MAINTAINERS 大文本，准确测出真实下行吞吐
        (
            "raw.githubusercontent.com",
            "/torvalds/linux/master/MAINTAINERS",
        )
    } else if d == "github.githubassets.com" {
        ("github.githubassets.com", "/favicons/favicon.svg")
    } else {
        // 默认直连对应域名根路径
        ("", "/")
    }
}

/// 对指定 (domain, ip) 执行真实 HTTPS 下行带宽测速（不走系统 DNS，精准测量该 IP 的真实网速）
pub fn measure_real_speed(domain: &str, ip_str: &str, timeout_secs: f64) -> SpeedResult {
    let Ok(ip) = ip_str.trim().parse::<IpAddr>() else {
        return SpeedResult {
            speed_kbps: None,
            latency_ms: None,
            bytes: 0,
            elapsed_ms: 0,
            reason: Some("非法 IP".to_string()),
        };
    };

    let (mapped_host, path) = speed_probe_target(domain);
    let host_owned = if mapped_host.is_empty() {
        domain.to_ascii_lowercase()
    } else {
        mapped_host.to_string()
    };

    let Ok(server_name) = ServerName::try_from(host_owned.clone()) else {
        return SpeedResult {
            speed_kbps: None,
            latency_ms: None,
            bytes: 0,
            elapsed_ms: 0,
            reason: Some("无效域名".to_string()),
        };
    };

    let timeout = Duration::from_secs_f64(timeout_secs.clamp(1.5, 8.0));
    let addr = SocketAddr::new(ip, TEST_PORT);
    let tcp_start = Instant::now();
    let tcp = match TcpStream::connect_timeout(&addr, timeout) {
        Ok(s) => s,
        Err(e) => {
            let reason = classify_io_error(&e).to_string();
            logger::debug(format!("真实测速 TCP 失败 {domain} ({ip_str}): {reason}"));
            return SpeedResult {
                speed_kbps: None,
                latency_ms: None,
                bytes: 0,
                elapsed_ms: 0,
                reason: Some(reason),
            };
        }
    };
    let tcp_ms = tcp_start.elapsed().as_millis().max(1).min(u32::MAX as u128) as u32;
    let _ = tcp.set_read_timeout(Some(timeout));
    let _ = tcp.set_write_timeout(Some(timeout));

    let conn = match ClientConnection::new(tls_client_config(), server_name) {
        Ok(c) => c,
        Err(e) => {
            return SpeedResult {
                speed_kbps: None,
                latency_ms: Some(tcp_ms),
                bytes: 0,
                elapsed_ms: 0,
                reason: Some(format!("{REASON_TLS}（{e}）")),
            };
        }
    };

    let mut tls = StreamOwned::new(conn, tcp);
    while tls.conn.is_handshaking() {
        if let Err(e) = tls.conn.complete_io(&mut tls.sock) {
            let reason = classify_io_error(&e).to_string();
            logger::debug(format!(
                "真实测速 TLS 失败 {domain} ({ip_str}): {reason} ({e})"
            ));
            return SpeedResult {
                speed_kbps: None,
                latency_ms: Some(tcp_ms),
                bytes: 0,
                elapsed_ms: 0,
                reason: Some(reason),
            };
        }
    }

    // 禁用压缩，确保拉取到足够体量的真实响应字节流
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_owned}\r\nUser-Agent: JSgithub/{}\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n",
        config::APP_VERSION
    );
    if let Err(e) = tls.write_all(req.as_bytes()).and_then(|_| tls.flush()) {
        let reason = classify_io_error(&e).to_string();
        return SpeedResult {
            speed_kbps: None,
            latency_ms: Some(tcp_ms),
            bytes: 0,
            elapsed_ms: 0,
            reason: Some(reason),
        };
    }

    let dl_start = Instant::now();
    let deadline = dl_start + Duration::from_millis(SPEED_SAMPLE_WINDOW_MS);
    let mut total_bytes: usize = 0;
    let mut header_buf: Vec<u8> = Vec::with_capacity(1024);
    let mut header_done = false;
    let mut buf = [0u8; 16384];

    loop {
        if Instant::now() >= deadline || total_bytes >= SPEED_SAMPLE_TARGET_BYTES {
            break;
        }
        match tls.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if !header_done {
                    header_buf.extend_from_slice(&buf[..n]);
                    if let Some(pos) = header_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_done = true;
                        let body_start = pos + 4;
                        if body_start < header_buf.len() {
                            total_bytes += header_buf.len() - body_start;
                        }
                    } else if header_buf.len() > 8192 {
                        header_done = true;
                        total_bytes += header_buf.len();
                    }
                } else {
                    total_bytes += n;
                }
            }
            Err(e) => {
                if total_bytes > 0 {
                    break;
                }
                let reason = classify_io_error(&e).to_string();
                logger::debug(format!("真实测速读取中断 {domain} ({ip_str}): {reason}"));
                return SpeedResult {
                    speed_kbps: None,
                    latency_ms: Some(tcp_ms),
                    bytes: 0,
                    elapsed_ms: 0,
                    reason: Some(reason),
                };
            }
        }
    }

    // 若响应极小（例如只有响应头或短重定向），退回计入总传输字节避免显示 0
    if total_bytes == 0 && !header_buf.is_empty() {
        total_bytes = header_buf.len();
    }

    let elapsed_secs = dl_start.elapsed().as_secs_f64().max(0.01);
    let elapsed_ms = dl_start.elapsed().as_millis().max(1).min(u32::MAX as u128) as u32;
    let speed_kbps = (total_bytes as f64 / 1024.0) / elapsed_secs;
    logger::debug(format!(
        "真实测速完成 {domain} ({ip_str}) via {host_owned}{path}: TCP={tcp_ms}ms, {total_bytes}B/{elapsed_ms}ms => {}",
        SpeedResult::format_speed(speed_kbps)
    ));

    SpeedResult {
        speed_kbps: Some(speed_kbps),
        latency_ms: Some(tcp_ms),
        bytes: total_bytes,
        elapsed_ms,
        reason: None,
    }
}

/// 并发批量真实下行测速（限制 4 并发避免抢占带宽导致单节点测速失真）
pub fn test_real_speeds_concurrent<F>(
    targets: &[(String, String)], // (ip, domain)
    timeout_secs: f64,
    cancel: &Arc<AtomicBool>,
    progress_cb: F,
) -> HashMap<(String, String), SpeedResult>
where
    F: Fn(usize, usize, &(String, String), &SpeedResult) + Send + Sync,
{
    let total = targets.len();
    if total == 0 {
        return HashMap::new();
    }
    let workers = MAX_SPEED_WORKERS.min(total);
    let started = Instant::now();
    logger::info(format!(
        "开始对 {total} 个节点进行真实下行速度测试（HTTPS 载荷采样，并发 {workers}）"
    ));

    let next_idx = AtomicUsize::new(0);
    let done_cnt = AtomicUsize::new(0);
    let results: Mutex<HashMap<(String, String), SpeedResult>> =
        Mutex::new(HashMap::with_capacity(total));
    let cb_ref = &progress_cb;

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                if idx >= total {
                    break;
                }
                let pair = &targets[idx];
                let res = measure_real_speed(&pair.1, &pair.0, timeout_secs.max(3.0));
                if let Ok(mut map) = results.lock() {
                    map.insert(pair.clone(), res.clone());
                }
                let done = done_cnt.fetch_add(1, Ordering::AcqRel) + 1;
                cb_ref(done, total, pair, &res);
            });
        }
    });

    let map = results.into_inner().unwrap_or_default();
    let ok_cnt = map.values().filter(|r| r.speed_kbps.is_some()).count();
    logger::info(format!(
        "真实测速{}：{ok_cnt}/{total} 个节点测得有效速度，耗时 {:.1} 秒",
        if cancel.load(Ordering::Acquire) {
            "已取消"
        } else {
            "完成"
        },
        started.elapsed().as_secs_f64()
    ));
    map
}

pub fn pick_best_from_results(
    pairs: &[(String, String)],
    results: &HashMap<String, ProbeResult>,
) -> BTreeMap<String, String> {
    let mut best: BTreeMap<String, (String, u32)> = BTreeMap::new();
    for (ip, domain) in pairs {
        if let Some(ms) = results.get(ip).and_then(|r| r.latency_ms) {
            let entry = best.get(domain);
            if entry.is_none() || ms < entry.unwrap().1 {
                best.insert(domain.clone(), (ip.clone(), ms));
            }
        }
    }
    best.into_iter().map(|(d, (ip, _))| (d, ip)).collect()
}

pub fn verify_tls_single(
    domain: &str,
    ip_str: &str,
    timeout: Duration,
    also_probe_https: bool,
) -> TlsCheckResult {
    let Ok(ip) = ip_str.trim().parse::<IpAddr>() else {
        return TlsCheckResult {
            ok: false,
            is_cert_error: false,
            reason: Some("非法 IP".to_string()),
            https_ms: None,
        };
    };
    let Ok(server_name) = ServerName::try_from(domain.to_string()) else {
        return TlsCheckResult {
            ok: false,
            is_cert_error: true,
            reason: Some("无效 SNI 域名".to_string()),
            https_ms: None,
        };
    };

    let start = Instant::now();
    let addr = SocketAddr::new(ip, TEST_PORT);
    let tcp = match TcpStream::connect_timeout(&addr, timeout) {
        Ok(s) => s,
        Err(e) => {
            return TlsCheckResult {
                ok: false,
                is_cert_error: false,
                reason: Some(classify_io_error(&e).to_string()),
                https_ms: None,
            };
        }
    };
    let _ = tcp.set_read_timeout(Some(timeout));
    let _ = tcp.set_write_timeout(Some(timeout));

    let conn = match ClientConnection::new(tls_client_config(), server_name) {
        Ok(c) => c,
        Err(e) => {
            return TlsCheckResult {
                ok: false,
                is_cert_error: true,
                reason: Some(format!("{REASON_TLS}（{e}）")),
                https_ms: None,
            };
        }
    };

    let mut tls = StreamOwned::new(conn, tcp);
    while tls.conn.is_handshaking() {
        if let Err(e) = tls.conn.complete_io(&mut tls.sock) {
            let msg = e.to_string();
            let is_cert = e
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<rustls::Error>())
                .map(|re| {
                    matches!(
                        re,
                        rustls::Error::InvalidCertificate(_)
                            | rustls::Error::NoCertificatesPresented
                            | rustls::Error::InvalidMessage(_)
                    )
                })
                .unwrap_or_else(|| {
                    msg.contains("certificate")
                        || msg.contains("Certificate")
                        || msg.contains("Cert")
                });
            logger::debug(format!(
                "TLS 握手失败 {domain} ({ip_str}): is_cert={is_cert} err={msg}"
            ));
            return TlsCheckResult {
                ok: false,
                is_cert_error: is_cert,
                reason: Some(if is_cert {
                    REASON_TLS.to_string()
                } else {
                    classify_io_error(&e).to_string()
                }),
                https_ms: None,
            };
        }
    }

    if also_probe_https {
        let req = format!(
            "HEAD / HTTP/1.1\r\nHost: {domain}\r\nUser-Agent: JSgithub/{}\r\nConnection: close\r\n\r\n",
            config::APP_VERSION
        );
        if let Err(e) = tls.write_all(req.as_bytes()).and_then(|_| tls.flush()) {
            return TlsCheckResult {
                ok: false,
                is_cert_error: false,
                reason: Some(classify_io_error(&e).to_string()),
                https_ms: None,
            };
        }
        let mut buf = [0u8; 64];
        match tls.read(&mut buf) {
            Ok(n) if n > 0 && buf[..n].starts_with(b"HTTP/") => {
                let ms = start.elapsed().as_millis().min(u32::MAX as u128) as u32;
                logger::debug(format!("HTTPS 首字节通过 {domain} ({ip_str}): {ms} ms"));
                return TlsCheckResult {
                    ok: true,
                    is_cert_error: false,
                    reason: None,
                    https_ms: Some(ms.max(1)),
                };
            }
            Ok(_) => {
                return TlsCheckResult {
                    ok: false,
                    is_cert_error: false,
                    reason: Some(REASON_RESET.to_string()),
                    https_ms: None,
                };
            }
            Err(e) => {
                return TlsCheckResult {
                    ok: false,
                    is_cert_error: false,
                    reason: Some(classify_io_error(&e).to_string()),
                    https_ms: None,
                };
            }
        }
    }

    let ms = start.elapsed().as_millis().min(u32::MAX as u128) as u32;
    logger::debug(format!("TLS 证书通过 {domain} ({ip_str}): {ms} ms"));
    TlsCheckResult {
        ok: true,
        is_cert_error: false,
        reason: None,
        https_ms: Some(ms.max(1)),
    }
}

pub fn verify_tls_candidates<F>(
    checks: &[(String, String)],
    timeout_secs: f64,
    also_probe_https: bool,
    cancel: &Arc<AtomicBool>,
    progress_cb: F,
) -> HashMap<(String, String), TlsCheckResult>
where
    F: Fn(usize, usize) + Send + Sync,
{
    let total = checks.len();
    if total == 0 {
        return HashMap::new();
    }
    let timeout = Duration::from_secs_f64(timeout_secs.clamp(1.0, 15.0));
    let workers = MAX_TLS_WORKERS.min(total);
    let next_idx = AtomicUsize::new(0);
    let done_cnt = AtomicUsize::new(0);
    let results: Mutex<HashMap<(String, String), TlsCheckResult>> =
        Mutex::new(HashMap::with_capacity(total));
    let cb_ref = &progress_cb;

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                if idx >= total {
                    break;
                }
                let (domain, ip) = &checks[idx];
                let mut res = verify_tls_single(domain, ip, timeout, also_probe_https);
                if !res.ok && !res.is_cert_error && !cancel.load(Ordering::Acquire) {
                    res = verify_tls_single(domain, ip, timeout, also_probe_https);
                }
                if let Ok(mut map) = results.lock() {
                    map.insert((domain.clone(), ip.clone()), res);
                }
                let done = done_cnt.fetch_add(1, Ordering::AcqRel) + 1;
                cb_ref(done, total);
            });
        }
    });

    results.into_inner().unwrap_or_default()
}

const DOH_CORE_DOMAINS: &[&str] = &[
    "github.com",
    "api.github.com",
    "codeload.github.com",
    "gist.github.com",
    "raw.githubusercontent.com",
    "objects.githubusercontent.com",
    "avatars.githubusercontent.com",
    "user-images.githubusercontent.com",
    "media.githubusercontent.com",
    "private-user-images.githubusercontent.com",
    "github.githubassets.com",
    "github.io",
    "assets-cdn.github.com",
    "alive.github.com",
    "vscode.dev",
];

/// 多源并发聚合拉取全网 Hosts 源（汇总不同维护团队的高质量边缘 IP，而非仅取单源）
pub fn fetch_multi_source_hosts(
    sources: &[String],
) -> Result<(usize, Vec<(String, String)>), String> {
    // 优先并发拉取前 4 个独立维护源，若均失败再顺序试剩余 CDN 兜底源
    let primary: Vec<String> = sources
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if primary.is_empty() {
        return Err("未配置在线 Hosts 源".to_string());
    }

    let split_at = primary.len().min(4);
    let (batch1, batch2) = primary.split_at(split_at);

    let fetch_one = |url: &str| -> Result<(String, Vec<(String, String)>), String> {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout_read(Duration::from_secs(8))
            .user_agent(&format!("JSgithub/{}", config::APP_VERSION))
            .build();
        let resp = agent.get(url).call().map_err(|e| format!("{url}（{e}）"))?;
        let body = resp
            .into_string()
            .map_err(|e| format!("{url}（读取失败：{e}）"))?;
        let pairs = hosts::parse_pairs(&body);
        if pairs.is_empty() {
            return Err(format!("{url}（无有效条目）"));
        }
        logger::debug(format!("在线源拉取成功：{url}（解析 {} 条）", pairs.len()));
        Ok((url.to_string(), pairs))
    };

    let mut merged: Vec<(String, String)> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut ok_sources = 0usize;
    let mut errors = Vec::new();

    std::thread::scope(|s| {
        let handles: Vec<_> = batch1
            .iter()
            .map(|u| {
                let u = u.clone();
                s.spawn(move || fetch_one(&u))
            })
            .collect();
        for h in handles {
            match h.join() {
                Ok(Ok((_u, pairs))) => {
                    ok_sources += 1;
                    for p in pairs {
                        if seen.insert(p.clone()) {
                            merged.push(p);
                        }
                    }
                }
                Ok(Err(e)) => errors.push(e),
                Err(_) => {}
            }
        }
    });

    // 若前 4 个源全部失败，回退尝试剩余 CDN 镜像源
    if ok_sources == 0 {
        for u in batch2 {
            match fetch_one(u) {
                Ok((_u, pairs)) => {
                    ok_sources += 1;
                    for p in pairs {
                        if seen.insert(p.clone()) {
                            merged.push(p);
                        }
                    }
                    break;
                }
                Err(e) => errors.push(e),
            }
        }
    }

    if ok_sources == 0 {
        Err(format!("全部在线源拉取失败：{}", errors.join("；")))
    } else {
        Ok((ok_sources, merged))
    }
}

/// 通过加密 DoH（AliDNS / DNSPod JSON API）无污染实时发现核心 GitHub 域名全球边缘 IP
pub fn discover_ips_via_doh() -> Vec<(String, String)> {
    let endpoints = config::DEFAULT_DOH_ENDPOINTS;
    let out: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
    let seen: Mutex<HashSet<(String, String)>> = Mutex::new(HashSet::new());
    let out_ref = &out;
    let seen_ref = &seen;

    std::thread::scope(|s| {
        for &domain in DOH_CORE_DOMAINS {
            s.spawn(move || {
                let agent = ureq::AgentBuilder::new()
                    .timeout_connect(Duration::from_secs(3))
                    .timeout_read(Duration::from_secs(4))
                    .user_agent(&format!("JSgithub/{}", config::APP_VERSION))
                    .build();
                for &ep in endpoints {
                    let url = format!("{ep}?name={domain}&type=A");
                    let Ok(resp) = agent.get(&url).set("Accept", "application/dns-json").call()
                    else {
                        continue;
                    };
                    let Ok(text) = resp.into_string() else {
                        continue;
                    };
                    let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
                        continue;
                    };
                    let Some(answers) = val.get("Answer").and_then(|v| v.as_array()) else {
                        continue;
                    };
                    let mut got = 0usize;
                    for ans in answers {
                        let rtype = ans.get("type").and_then(|v| v.as_u64()).unwrap_or(0);
                        if rtype != 1 && rtype != 28 {
                            continue;
                        }
                        if let Some(data) = ans.get("data").and_then(|v| v.as_str()) {
                            let ip = data.trim();
                            if hosts::is_public_ip(ip) {
                                let key = (ip.to_string(), domain.to_string());
                                if seen_ref.lock().unwrap().insert(key.clone()) {
                                    out_ref.lock().unwrap().push(key);
                                    got += 1;
                                }
                            }
                        }
                    }
                    if got > 0 {
                        logger::debug(format!(
                            "DoH 实时解析 {domain} ({ep})：新增 {got} 个公网 IP"
                        ));
                    }
                }
            });
        }
    });

    let list = out.into_inner().unwrap_or_default();
    if !list.is_empty() {
        logger::info(format!(
            "DoH 无污染实时解析发现 {} 条最新边缘 IP",
            list.len()
        ));
    }
    list
}

pub fn resolve_system_ip(domain: &str) -> Result<String, String> {
    let target = format!("{}:443", domain.trim());
    let mut addrs = target
        .to_socket_addrs()
        .map_err(|e| format!("DNS 解析失败：{e}"))?;
    addrs
        .next()
        .map(|a| a.ip().to_string())
        .ok_or_else(|| "未解析到任何 IP 地址".to_string())
}

/// 端到端连通性与真实下行速度诊断
///
/// 主站与资源链路并发实测，固定顺序返回 5 条结果；单条最长 4 秒，整体耗时不变。
pub fn run_connectivity_test() -> ConnectivityReport {
    const LINKS: &[&str] = &[
        "github.com",
        "api.github.com",
        "raw.githubusercontent.com",
        "codeload.github.com",
        "github.githubassets.com",
    ];

    let now = chrono::Local::now()
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let pinfo = proxy::detect_and_verify();
    let proxy_detail = pinfo.describe();

    let links: Vec<LinkCheck> = std::thread::scope(|scope| {
        let handles: Vec<_> = LINKS
            .iter()
            .map(|domain| {
                scope.spawn(move || {
                    let domain = *domain;
                    let hosts_ip = hosts::find_hosts_ip(domain);
                    let resolved_ip = hosts_ip.clone().or_else(|| resolve_system_ip(domain).ok());
                    let Some(ip) = resolved_ip else {
                        return LinkCheck {
                            domain: domain.to_string(),
                            detail: "DNS 解析失败".to_string(),
                            ok: false,
                        };
                    };
                    let src_tag = if hosts_ip.is_some() { "hosts" } else { "DNS" };
                    let sp = measure_real_speed(domain, &ip, 4.0);
                    match sp.speed_kbps {
                        Some(kbps) => LinkCheck {
                            domain: domain.to_string(),
                            detail: format!(
                                "{ip} ({src_tag}) · {}ms · {}",
                                sp.latency_ms.unwrap_or(0),
                                SpeedResult::format_speed(kbps)
                            ),
                            ok: true,
                        },
                        None => LinkCheck {
                            domain: domain.to_string(),
                            detail: format!(
                                "{ip} ({src_tag}) 不可达（{}）",
                                sp.reason.unwrap_or_else(|| REASON_FAILED.to_string())
                            ),
                            ok: false,
                        },
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect()
    });

    let detail_of = |domain: &str| {
        links
            .iter()
            .find(|l| l.domain == domain)
            .map(|l| l.detail.clone())
            .unwrap_or_else(|| "—".to_string())
    };
    let gh_detail = detail_of("github.com");
    let raw_detail = detail_of("raw.githubusercontent.com");

    let mut report = ConnectivityReport {
        summary: String::new(),
        level: 0,
        github_detail: gh_detail,
        raw_detail,
        overall: String::new(),
        proxy_detail,
        tested_at: now,
        proxy_enabled: pinfo.enabled,
        links,
    };
    report.recompute_summary();
    report
}
