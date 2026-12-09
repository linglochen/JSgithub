//! GitHub 专属本地加速代理（127.0.0.1）
//!
//! 设计红线：
//! - 只接受 GitHub 相关域名，其它 CONNECT/HTTP 目标一律 403，绝不做全局代理；
//! - 不做 TLS MITM，HTTPS 只建 CONNECT 隧道，证书校验仍在浏览器/客户端完成；
//! - 三条上游线路：内置优选 IP、复用系统 HTTP/SOCKS 代理、自定义上游；
//! - 每个连接记录应用名/PID、URL、建连延迟、传输字节、均速、结果与完整时间线；
//! - 所有网络操作在独立线程，主线程只消费 `ServiceEvent::ProxyLog`。

use crate::core::service::ServiceEvent;
use crate::core::{gh_domains, logger, proxy};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MAX_HEADER_BYTES: usize = 64 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_secs(20);
const RELAY_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpstreamMode {
    Builtin,
    System,
    Custom,
}

impl UpstreamMode {
    pub fn from_str(s: &str) -> Self {
        match s {
            "system" => Self::System,
            "custom" => Self::Custom,
            _ => Self::Builtin,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Builtin => "内置优选 IP",
            Self::System => "复用系统代理",
            Self::Custom => "自定义上游",
        }
    }
}

#[derive(Clone, Debug)]
pub struct RouteConfig {
    pub mode: UpstreamMode,
    pub custom_url: String,
    pub connect_timeout: Duration,
    pub retries: u32,
    /// 小写域名 -> 按优先级排序的优选 IP
    pub ip_map: HashMap<String, Vec<String>>,
    /// 复用系统代理时缓存的上游 URL；为空则连接时实时探测
    pub system_proxy: Option<String>,
    /// 本地监听端口（用于防止上游误指向自身）
    pub listen_port: u16,
}

impl Default for RouteConfig {
    fn default() -> Self {
        Self {
            mode: UpstreamMode::Builtin,
            custom_url: String::new(),
            connect_timeout: Duration::from_millis(8_000),
            retries: 2,
            ip_map: HashMap::new(),
            system_proxy: None,
            listen_port: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProxyLogEntry {
    pub time: String,
    pub app: String,
    pub pid: u32,
    pub method: String,
    pub host: String,
    pub url: String,
    pub route: String,
    pub status: String,
    /// 1=成功 2=客户端/HTTP 4xx 3=失败 4=超时
    pub status_kind: i32,
    pub latency_ms: u32,
    pub duration_ms: u64,
    pub up_bytes: u64,
    pub down_bytes: u64,
    pub speed_text: String,
    pub result: String,
    /// 0=普通 1=GitHub API 超时 2=GitHub API 限流(403/429)
    pub api_kind: i32,
    pub detail: String,
}

impl ProxyLogEntry {
    pub fn to_text(&self) -> String {
        format!(
            "{} [{}] {} {} {} {} {}ms {} ↑{} ↓{} {} | {}",
            self.time,
            self.app,
            self.method,
            self.url,
            self.status,
            self.route,
            self.latency_ms,
            self.speed_text,
            self.up_bytes,
            self.down_bytes,
            self.result,
            self.detail.replace('\n', " / ")
        )
    }
}

struct Shared {
    tx: Sender<ServiceEvent>,
    cfg: RwLock<RouteConfig>,
    stop: AtomicBool,
    port: u16,
    names: Mutex<HashMap<u32, String>>,
}

pub struct ProxyHandle {
    shared: Arc<Shared>,
    accept: Option<JoinHandle<()>>,
}

impl ProxyHandle {
    pub fn start(port: u16, tx: Sender<ServiceEvent>, route: RouteConfig) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .map_err(|e| format!("本地代理端口 {port} 绑定失败：{e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("设置代理监听为非阻塞失败：{e}"))?;
        let actual_port = listener
            .local_addr()
            .map_err(|e| format!("读取代理监听地址失败：{e}"))?
            .port();
        let mut route = route;
        route.listen_port = actual_port;
        let shared = Arc::new(Shared {
            tx,
            cfg: RwLock::new(route),
            stop: AtomicBool::new(false),
            port: actual_port,
            names: Mutex::new(HashMap::new()),
        });
        let accept_shared = shared.clone();
        let accept = thread::Builder::new()
            .name("jsgithub-proxy-accept".to_string())
            .spawn(move || accept_loop(listener, accept_shared))
            .map_err(|e| format!("启动本地代理线程失败：{e}"))?;
        logger::info(format!(
            "GitHub 加速代理已启动：127.0.0.1:{actual_port}（{}）",
            route_label(&shared.cfg.read().unwrap())
        ));
        Ok(Self {
            shared,
            accept: Some(accept),
        })
    }

    pub fn port(&self) -> u16 {
        self.shared.port
    }

    pub fn update_route(&self, route: RouteConfig) {
        if let Ok(mut cfg) = self.shared.cfg.write() {
            *cfg = route;
        }
    }

    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(handle) = self.accept.take() {
            let _ = handle.join();
        }
        logger::info("GitHub 加速代理已停止");
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(handle) = self.accept.take() {
            let _ = handle.join();
        }
    }
}

fn points_to_self(raw: &str, port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let lower = raw.trim().to_ascii_lowercase();
    lower.contains(&format!("127.0.0.1:{port}"))
        || lower.contains(&format!("localhost:{port}"))
        || lower.contains(&format!("[::1]:{port}"))
}

fn route_label(cfg: &RouteConfig) -> String {
    match cfg.mode {
        UpstreamMode::Builtin => format!(
            "内置优选 IP · {} 个域名映射 · 超时 {}ms",
            cfg.ip_map.len(),
            cfg.connect_timeout.as_millis()
        ),
        UpstreamMode::System => format!(
            "复用系统代理 {}",
            cfg.system_proxy.as_deref().unwrap_or("（实时探测）")
        ),
        UpstreamMode::Custom => format!("自定义上游 {}", cfg.custom_url),
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<Shared>) {
    while !shared.stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_nodelay(true);
                let conn_shared = shared.clone();
                let _ = thread::Builder::new()
                    .name("jsgithub-proxy-conn".to_string())
                    .spawn(move || handle_client(stream, conn_shared));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(60));
            }
            Err(e) => {
                logger::warn(format!("本地代理 accept 失败：{e}"));
                thread::sleep(Duration::from_millis(120));
            }
        }
    }
}

struct OpenLink {
    stream: TcpStream,
    route: String,
    latency_ms: u32,
    /// 明文 HTTP 走 HTTP 上游时需要 absolute-form 请求行
    absolute_form: bool,
}

fn handle_client(mut client: TcpStream, shared: Arc<Shared>) {
    let peer_port = client.peer_addr().ok().map(|p| p.port()).unwrap_or(0);
    let (app, pid) = resolve_client_app(&shared, peer_port);
    let started = Instant::now();
    let _ = client.set_read_timeout(Some(HEADER_TIMEOUT));
    let _ = client.set_write_timeout(Some(HEADER_TIMEOUT));

    let (buffer, header_len) = match read_headers(&mut client) {
        Ok(v) => v,
        Err(e) => {
            logger::debug(format!("读取代理请求头失败：{e}"));
            return;
        }
    };
    let text = String::from_utf8_lossy(&buffer[..header_len]);
    let mut lines = text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let target = parts.next().unwrap_or("");
    if method.is_empty() || target.is_empty() {
        let _ = write_error_response(&mut client, 400, "Bad Request", "无效的代理请求");
        return;
    }

    if method == "CONNECT" {
        let Some(host) = gh_domains::host_of_authority(target) else {
            let _ = write_error_response(&mut client, 400, "Bad Request", "无效的 CONNECT 目标");
            return;
        };
        let port = authority_port(target).unwrap_or(443);
        let url = format!("https://{host}/");
        if !gh_domains::is_github_host(&host) {
            let _ = write_error_response(
                &mut client,
                403,
                "Forbidden",
                "JSgithub 只代理 GitHub 域名，非 GitHub 流量已拒绝",
            );
            emit_log(
                &shared,
                LogDraft {
                    app: app.clone(),
                    pid,
                    method,
                    host,
                    url,
                    route: "—".to_string(),
                    status: "403".to_string(),
                    status_kind: 2,
                    latency_ms: started.elapsed().as_millis() as u32,
                    duration_ms: started.elapsed().as_millis() as u64,
                    up_bytes: 0,
                    down_bytes: 0,
                    result: "非 GitHub 目标已拒绝".to_string(),
                    api_kind: 0,
                    detail: vec!["策略：仅允许 GitHub 域名，非白名单目标直接拒绝".to_string()],
                },
            );
            return;
        }

        let cfg = shared.cfg.read().map(|c| c.clone()).unwrap_or_default();
        let mut details = vec![format!(
            "+0ms 命中 GitHub 分流：{host}:{port}（{}）",
            cfg.mode.label()
        )];
        match connect_target(&host, port, &cfg, &mut details, true) {
            Ok(link) => {
                let latency_ms = link.latency_ms;
                details.push(format!(
                    "+{}ms 隧道建立：HTTP 200（{}）",
                    started.elapsed().as_millis(),
                    link.route
                ));
                if write_all(
                    &mut client,
                    b"HTTP/1.1 200 Connection Established\r\nProxy-Agent: JSgithub/1.3\r\n\r\n",
                )
                .is_err()
                {
                    return;
                }
                let _ = client.set_read_timeout(Some(RELAY_IDLE_TIMEOUT));
                let _ = client.set_write_timeout(Some(RELAY_IDLE_TIMEOUT));
                let (up, down, relay_err) = relay(client, link.stream);
                let duration_ms = started.elapsed().as_millis() as u64;
                if let Some(ref err) = relay_err {
                    details.push(format!("+{duration_ms}ms 传输结束：{err}"));
                }
                details.push(format!(
                    "+{duration_ms}ms 传输完成：↑{} ↓{}，均速 {}",
                    format_bytes(up),
                    format_bytes(down),
                    format_speed(down, duration_ms)
                ));
                emit_log(
                    &shared,
                    LogDraft {
                        app,
                        pid,
                        method,
                        host: host.clone(),
                        url: format!("https://{host}/"),
                        route: link.route,
                        status: "200 隧道".to_string(),
                        status_kind: 1,
                        latency_ms,
                        duration_ms,
                        up_bytes: up,
                        down_bytes: down,
                        result: if relay_err.is_some() {
                            "隧道中断".to_string()
                        } else {
                            "隧道完成".to_string()
                        },
                        api_kind: 0,
                        detail: details,
                    },
                );
            }
            Err(e) => {
                let timeout = is_timeout(&e);
                let code = if timeout { 504 } else { 502 };
                let _ = write_error_response(
                    &mut client,
                    code,
                    if timeout {
                        "Gateway Timeout"
                    } else {
                        "Bad Gateway"
                    },
                    &e,
                );
                details.push(format!(
                    "+{}ms 建连失败：{e}",
                    started.elapsed().as_millis()
                ));
                emit_log(
                    &shared,
                    LogDraft {
                        app,
                        pid,
                        method,
                        host,
                        url,
                        route: cfg.mode.label().to_string(),
                        status: code.to_string(),
                        status_kind: if timeout { 4 } else { 3 },
                        latency_ms: started.elapsed().as_millis() as u32,
                        duration_ms: started.elapsed().as_millis() as u64,
                        up_bytes: 0,
                        down_bytes: 0,
                        result: e,
                        api_kind: 0,
                        detail: details,
                    },
                );
            }
        }
        return;
    }

    // 明文 HTTP：GitHub 现在大多 301 到 HTTPS，但仍需正确转发并显示 200/301/404。
    let header_text = String::from_utf8_lossy(&buffer[..header_len]).to_string();
    let (host, port, path, absolute_url) = match parse_http_target(target, &header_text) {
        Some(v) => v,
        None => {
            let _ = write_error_response(&mut client, 400, "Bad Request", "无法解析 HTTP 目标");
            return;
        }
    };
    if !gh_domains::is_github_host(&host) {
        let _ = write_error_response(
            &mut client,
            403,
            "Forbidden",
            "JSgithub 只代理 GitHub 域名，非 GitHub 流量已拒绝",
        );
        emit_log(
            &shared,
            LogDraft {
                app,
                pid,
                method,
                host: host.clone(),
                url: absolute_url.clone(),
                route: "—".to_string(),
                status: "403".to_string(),
                status_kind: 2,
                latency_ms: started.elapsed().as_millis() as u32,
                duration_ms: started.elapsed().as_millis() as u64,
                up_bytes: 0,
                down_bytes: 0,
                result: "非 GitHub 目标已拒绝".to_string(),
                api_kind: 0,
                detail: vec!["策略：仅允许 GitHub 域名，非白名单目标直接拒绝".to_string()],
            },
        );
        return;
    }

    let cfg = shared.cfg.read().map(|c| c.clone()).unwrap_or_default();
    let mut details = vec![format!(
        "+0ms 命中 GitHub 明文 HTTP：{host}:{port}（{}）",
        cfg.mode.label()
    )];
    let link = match connect_target(&host, port, &cfg, &mut details, false) {
        Ok(v) => v,
        Err(e) => {
            let timeout = is_timeout(&e);
            let code = if timeout { 504 } else { 502 };
            let _ = write_error_response(
                &mut client,
                code,
                if timeout {
                    "Gateway Timeout"
                } else {
                    "Bad Gateway"
                },
                &e,
            );
            details.push(format!(
                "+{}ms 建连失败：{e}",
                started.elapsed().as_millis()
            ));
            emit_log(
                &shared,
                LogDraft {
                    app,
                    pid,
                    method,
                    host,
                    url: absolute_url,
                    route: cfg.mode.label().to_string(),
                    status: code.to_string(),
                    status_kind: if timeout { 4 } else { 3 },
                    latency_ms: started.elapsed().as_millis() as u32,
                    duration_ms: started.elapsed().as_millis() as u64,
                    up_bytes: 0,
                    down_bytes: 0,
                    result: e,
                    api_kind: 0,
                    detail: details,
                },
            );
            return;
        }
    };

    let latency_ms = link.latency_ms;
    let route = link.route.clone();
    let mut upstream = link.stream;
    let _ = upstream.set_read_timeout(Some(RELAY_IDLE_TIMEOUT));
    let _ = upstream.set_write_timeout(Some(RELAY_IDLE_TIMEOUT));

    let request = match build_http_request(
        &method,
        if link.absolute_form {
            &absolute_url
        } else {
            &path
        },
        &header_text,
        &buffer[header_len..],
        &mut client,
    ) {
        Ok(v) => v,
        Err(e) => {
            let _ = write_error_response(&mut client, 400, "Bad Request", &e);
            return;
        }
    };
    if let Err(e) = write_all(&mut upstream, &request) {
        let _ = write_error_response(
            &mut client,
            502,
            "Bad Gateway",
            &format!("发送请求失败：{e}"),
        );
        emit_log(
            &shared,
            LogDraft {
                app,
                pid,
                method,
                host: host.clone(),
                url: absolute_url.clone(),
                route,
                status: "502".to_string(),
                status_kind: 3,
                latency_ms,
                duration_ms: started.elapsed().as_millis() as u64,
                up_bytes: request.len() as u64,
                down_bytes: 0,
                result: "发送上游请求失败".to_string(),
                api_kind: 0,
                detail: details,
            },
        );
        return;
    }
    let _ = upstream.shutdown(Shutdown::Write);
    details.push(format!(
        "+{}ms 已发送 HTTP 请求：{}",
        started.elapsed().as_millis(),
        path
    ));

    let mut status_code: u16 = 0;
    let mut down = 0u64;
    let mut response_head = Vec::with_capacity(4096);
    let mut buf = [0u8; 16 * 1024];
    let mut head_done = false;
    loop {
        match upstream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if !head_done {
                    response_head.extend_from_slice(&buf[..n]);
                    if let Some(pos) = find_bytes(&response_head, b"\r\n\r\n") {
                        head_done = true;
                        status_code = parse_status_code(&response_head[..pos]).unwrap_or(0);
                    } else if response_head.len() > MAX_HEADER_BYTES {
                        head_done = true;
                    }
                }
                if write_all(&mut client, &buf[..n]).is_err() {
                    break;
                }
                down += n as u64;
            }
            Err(e) if is_timeout(&e.to_string()) => {
                if down == 0 {
                    let _ =
                        write_error_response(&mut client, 504, "Gateway Timeout", "上游响应超时");
                }
                break;
            }
            Err(_) => break,
        }
    }

    let duration_ms = started.elapsed().as_millis() as u64;
    let status_text = if status_code > 0 {
        format!("{status_code}")
    } else {
        "无响应".to_string()
    };
    let status_kind = match status_code {
        0 => 3,
        200..=399 => 1,
        400..=499 => 2,
        _ => 3,
    };
    let speed_text = format_speed(down, duration_ms);
    details.push(format!(
        "+{duration_ms}ms 响应完成：HTTP {status_text}，↓{}，均速 {speed_text}",
        format_bytes(down)
    ));
    emit_log(
        &shared,
        LogDraft {
            app,
            pid,
            method,
            host: host.clone(),
            url: absolute_url,
            route,
            status: status_text,
            status_kind,
            latency_ms,
            duration_ms,
            up_bytes: request.len() as u64,
            down_bytes: down,
            result: if status_code > 0 {
                "HTTP 响应完成".to_string()
            } else {
                "上游未返回有效响应".to_string()
            },
            api_kind: 0,
            detail: details,
        },
    );
}

fn connect_target(
    host: &str,
    port: u16,
    cfg: &RouteConfig,
    details: &mut Vec<String>,
    tunnel: bool,
) -> Result<OpenLink, String> {
    match cfg.mode {
        UpstreamMode::Builtin => connect_builtin(host, port, cfg, details),
        UpstreamMode::System => {
            let upstream = cfg
                .system_proxy
                .clone()
                .or_else(|| proxy::detect_upstream_proxy().map(|(url, _)| url));
            match upstream {
                Some(url) if points_to_self(&url, cfg.listen_port) => {
                    details.push("系统上游指向本地代理自身，已自动回退内置优选 IP".to_string());
                    connect_builtin(host, port, cfg, details)
                }
                Some(url) => connect_via_upstream(host, port, &url, cfg, details, tunnel),
                None => {
                    details.push("未检测到系统 HTTP/SOCKS 代理，自动回退内置优选 IP".to_string());
                    connect_builtin(host, port, cfg, details)
                }
            }
        }
        UpstreamMode::Custom => {
            if cfg.custom_url.trim().is_empty() {
                details.push("自定义上游为空，自动回退内置优选 IP".to_string());
                connect_builtin(host, port, cfg, details)
            } else if points_to_self(&cfg.custom_url, cfg.listen_port) {
                details.push("自定义上游指向本地代理自身，已自动回退内置优选 IP".to_string());
                connect_builtin(host, port, cfg, details)
            } else {
                connect_via_upstream(host, port, &cfg.custom_url, cfg, details, tunnel)
            }
        }
    }
}

fn connect_builtin(
    host: &str,
    port: u16,
    cfg: &RouteConfig,
    details: &mut Vec<String>,
) -> Result<OpenLink, String> {
    let key = host.to_ascii_lowercase();
    let mut candidates: Vec<String> = cfg
        .ip_map
        .get(&key)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|ip| ip.parse::<IpAddr>().is_ok())
        .collect();
    if candidates.is_empty() && key.ends_with(".github.com") {
        // 子域没有单独优选结果时，复用 github.com 的可用 IP（证书按 SNI 校验，不受影响）。
        candidates = cfg
            .ip_map
            .get("github.com")
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|ip| ip.parse::<IpAddr>().is_ok())
            .collect();
        if !candidates.is_empty() {
            details.push(format!("{host} 复用 github.com 的优选 IP"));
        }
    }
    if candidates.is_empty() {
        details.push(format!("{host} 无缓存优选 IP，使用系统 DNS 解析"));
        if let Ok(addrs) = (host, port).to_socket_addrs() {
            for addr in addrs.take(4) {
                candidates.push(addr.ip().to_string());
            }
        }
    }
    if candidates.is_empty() {
        return Err(format!("{host} 没有可用的解析结果"));
    }

    let attempts = (cfg.retries + 1).max(1) as usize;
    let mut last_err = "未知错误".to_string();
    for (idx, ip) in candidates.iter().take(attempts.max(1)).enumerate() {
        let Ok(addr_ip) = ip.parse::<IpAddr>() else {
            continue;
        };
        let addr = SocketAddr::new(addr_ip, port);
        let t0 = Instant::now();
        match TcpStream::connect_timeout(&addr, cfg.connect_timeout) {
            Ok(stream) => {
                let ms = t0.elapsed().as_millis().max(1).min(u32::MAX as u128) as u32;
                details.push(format!(
                    "第 {}/{} 次 内置线路 {ip}:{port} 建连成功（{ms}ms）",
                    idx + 1,
                    attempts
                ));
                let _ = stream.set_nodelay(true);
                return Ok(OpenLink {
                    stream,
                    route: format!("内置优选 {ip}:{port}"),
                    latency_ms: ms,
                    absolute_form: false,
                });
            }
            Err(e) => {
                last_err = format!("{ip}:{port}：{e}");
                details.push(format!(
                    "第 {}/{} 次 内置线路 {ip} 失败：{e}",
                    idx + 1,
                    attempts
                ));
            }
        }
    }
    Err(format!("内置优选 IP 全部失败（{last_err}）"))
}

fn connect_via_upstream(
    host: &str,
    port: u16,
    raw_url: &str,
    cfg: &RouteConfig,
    details: &mut Vec<String>,
    _tunnel: bool,
) -> Result<OpenLink, String> {
    let parsed = parse_proxy_url(raw_url)?;
    let proxy_addr = (parsed.host.as_str(), parsed.port)
        .to_socket_addrs()
        .map_err(|e| format!("解析上游代理主机 {} 失败：{e}", parsed.host))?
        .next()
        .ok_or_else(|| format!("上游代理主机无解析结果：{}", parsed.host))?;
    let t0 = Instant::now();
    let stream = TcpStream::connect_timeout(&proxy_addr, cfg.connect_timeout)
        .map_err(|e| format!("连接上游代理 {raw_url} 失败：{e}"))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(cfg.connect_timeout));
    let _ = stream.set_write_timeout(Some(cfg.connect_timeout));
    let latency_ms = t0.elapsed().as_millis().max(1).min(u32::MAX as u128) as u32;
    details.push(format!(
        "+{}ms 连接上游代理 {}（{}）成功",
        latency_ms,
        raw_url,
        parsed.proto.label()
    ));

    let stream = match parsed.proto {
        ProxyProto::Http => http_proxy_connect(stream, host, port, parsed.auth.as_ref())?,
        ProxyProto::Socks5 => socks5_connect(stream, host, port, parsed.auth.as_ref())?,
    };
    details.push(format!(
        "+{}ms 上游代理隧道已建立：{host}:{port}",
        t0.elapsed().as_millis()
    ));
    Ok(OpenLink {
        stream,
        route: format!("{} {}", parsed.proto.label(), raw_url),
        latency_ms,
        absolute_form: false,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProxyProto {
    Http,
    Socks5,
}

impl ProxyProto {
    fn label(self) -> &'static str {
        match self {
            Self::Http => "HTTP",
            Self::Socks5 => "SOCKS5",
        }
    }
}

struct ParsedProxy {
    proto: ProxyProto,
    host: String,
    port: u16,
    auth: Option<(String, String)>,
}

fn parse_proxy_url(raw: &str) -> Result<ParsedProxy, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("上游代理地址为空".to_string());
    }
    let (proto, rest) = match raw.split_once("://") {
        Some((scheme, rest)) => match scheme.to_ascii_lowercase().as_str() {
            "http" | "https" => (ProxyProto::Http, rest),
            "socks5" | "socks5h" => (ProxyProto::Socks5, rest),
            other => return Err(format!("不支持的上游代理协议：{other}")),
        },
        None => (ProxyProto::Http, raw),
    };
    let rest = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let (auth, host_port) = match rest.rsplit_once('@') {
        Some((auth, host_port)) => {
            let (user, pass) = auth.split_once(':').unwrap_or((auth, ""));
            (Some((user.to_string(), pass.to_string())), host_port)
        }
        None => (None, rest),
    };
    let (host, port) = if let Some(stripped) = host_port.strip_prefix('[') {
        let (host, tail) = stripped
            .split_once(']')
            .ok_or_else(|| format!("非法上游代理地址：{raw}"))?;
        let port = tail
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(8080);
        (host.to_string(), port)
    } else if let Some((host, port)) = host_port.rsplit_once(':') {
        (
            host.to_string(),
            port.parse::<u16>()
                .map_err(|_| format!("非法上游代理端口：{raw}"))?,
        )
    } else {
        (host_port.to_string(), 8080)
    };
    if host.is_empty() {
        return Err(format!("非法上游代理主机：{raw}"));
    }
    Ok(ParsedProxy {
        proto,
        host,
        port,
        auth,
    })
}

fn http_proxy_connect(
    mut stream: TcpStream,
    host: &str,
    port: u16,
    auth: Option<&(String, String)>,
) -> Result<TcpStream, String> {
    let mut req = format!(
        "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\nProxy-Connection: Keep-Alive\r\n"
    );
    if let Some((user, pass)) = auth {
        req.push_str(&format!(
            "Proxy-Authorization: Basic {}\r\n",
            base64_encode(&format!("{user}:{pass}"))
        ));
    }
    req.push_str("\r\n");
    write_all(&mut stream, req.as_bytes())
        .map_err(|e| format!("向上游 HTTP 代理发送 CONNECT 失败：{e}"))?;
    let (buffer, _) =
        read_headers(&mut stream).map_err(|e| format!("读取上游 HTTP 代理响应失败：{e}"))?;
    let text = String::from_utf8_lossy(&buffer);
    let first = text.lines().next().unwrap_or_default();
    let code = first
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if code != 200 {
        return Err(format!("上游 HTTP 代理拒绝 CONNECT：{first}"));
    }
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);
    Ok(stream)
}

fn socks5_connect(
    mut stream: TcpStream,
    host: &str,
    port: u16,
    auth: Option<&(String, String)>,
) -> Result<TcpStream, String> {
    let greeting: &[u8] = if auth.is_some() {
        &[0x05, 0x02, 0x00, 0x02]
    } else {
        &[0x05, 0x01, 0x00]
    };
    write_all(&mut stream, greeting).map_err(|e| format!("SOCKS5 握手发送失败：{e}"))?;
    let mut resp = [0u8; 2];
    stream
        .read_exact(&mut resp)
        .map_err(|e| format!("SOCKS5 握手响应失败：{e}"))?;
    if resp[0] != 0x05 {
        return Err("SOCKS5 代理版本不匹配".to_string());
    }
    if resp[1] == 0x02 {
        let (user, pass) = auth.ok_or_else(|| "SOCKS5 要求认证但未配置账号".to_string())?;
        let mut req = vec![0x01, user.len().min(255) as u8];
        req.extend_from_slice(&user.as_bytes()[..user.len().min(255)]);
        req.push(pass.len().min(255) as u8);
        req.extend_from_slice(&pass.as_bytes()[..pass.len().min(255)]);
        write_all(&mut stream, &req).map_err(|e| format!("SOCKS5 认证发送失败：{e}"))?;
        let mut auth_resp = [0u8; 2];
        stream
            .read_exact(&mut auth_resp)
            .map_err(|e| format!("SOCKS5 认证响应失败：{e}"))?;
        if auth_resp[1] != 0x00 {
            return Err("SOCKS5 用户名或密码错误".to_string());
        }
    } else if resp[1] != 0x00 {
        return Err(format!("SOCKS5 不支持的无认证方式：{}", resp[1]));
    }

    let mut req = vec![0x05, 0x01, 0x00, 0x03, host.len().min(255) as u8];
    req.extend_from_slice(&host.as_bytes()[..host.len().min(255)]);
    req.extend_from_slice(&port.to_be_bytes());
    write_all(&mut stream, &req).map_err(|e| format!("SOCKS5 CONNECT 发送失败：{e}"))?;
    let mut head = [0u8; 4];
    stream
        .read_exact(&mut head)
        .map_err(|e| format!("SOCKS5 CONNECT 响应失败：{e}"))?;
    if head[0] != 0x05 || head[1] != 0x00 {
        return Err(format!("SOCKS5 CONNECT 被拒绝（code={}）", head[1]));
    }
    let skip = match head[3] {
        0x01 => 4,
        0x03 => {
            let mut len = [0u8; 1];
            stream
                .read_exact(&mut len)
                .map_err(|e| format!("SOCKS5 读取地址长度失败：{e}"))?;
            len[0] as usize
        }
        0x04 => 16,
        _ => return Err("SOCKS5 返回未知地址类型".to_string()),
    };
    let mut discard = vec![0u8; skip + 2];
    stream
        .read_exact(&mut discard)
        .map_err(|e| format!("SOCKS5 读取绑定地址失败：{e}"))?;
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);
    Ok(stream)
}

fn build_http_request(
    method: &str,
    target: &str,
    header_text: &str,
    leftover: &[u8],
    client: &mut TcpStream,
) -> Result<Vec<u8>, String> {
    let mut head = format!("{method} {target} HTTP/1.1\r\n");
    let mut content_length = 0usize;
    for line in header_text.split("\r\n").skip(1) {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let lower = name.trim().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "proxy-connection" | "connection" | "keep-alive" | "proxy-authorization"
        ) {
            continue;
        }
        if lower == "content-length" {
            content_length = value.trim().parse::<usize>().unwrap_or(0);
        }
        head.push_str(line);
        head.push_str("\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    let mut out = head.into_bytes();
    let mut body = leftover.to_vec();
    if content_length > body.len() {
        let need = content_length - body.len();
        if need > 32 * 1024 * 1024 {
            return Err("请求体过大".to_string());
        }
        let mut rest = vec![0u8; need];
        client
            .read_exact(&mut rest)
            .map_err(|e| format!("读取请求体失败：{e}"))?;
        body.extend_from_slice(&rest);
    }
    out.extend_from_slice(&body);
    Ok(out)
}

fn parse_http_target(target: &str, header_text: &str) -> Option<(String, u16, String, String)> {
    if let Some(rest) = target.strip_prefix("http://") {
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        let host = gh_domains::host_of_authority(authority)?;
        let port = authority_port(authority).unwrap_or(80);
        return Some((
            host.clone(),
            port,
            path.to_string(),
            format!("http://{authority}{path}"),
        ));
    }
    if target.starts_with("https://") {
        // HTTPS 必须走 CONNECT；明文代理端口上的 https:// 绝对地址不予处理。
        return None;
    }
    let host = header_text
        .split("\r\n")
        .find_map(|line| {
            line.split_once(':')
                .filter(|(name, _)| name.eq_ignore_ascii_case("host"))
                .map(|(_, value)| value.trim().to_string())
        })
        .and_then(|authority| gh_domains::host_of_authority(&authority))?;
    let port = header_text
        .split("\r\n")
        .find_map(|line| {
            line.split_once(':')
                .filter(|(name, _)| name.eq_ignore_ascii_case("host"))
                .map(|(_, value)| authority_port(value.trim()).unwrap_or(80))
        })
        .unwrap_or(80);
    Some((
        host.clone(),
        port,
        target.to_string(),
        format!("http://{host}{target}"),
    ))
}

fn authority_port(authority: &str) -> Option<u16> {
    let auth = authority.trim();
    if auth.starts_with('[') {
        return auth
            .split_once("]:")
            .and_then(|(_, p)| p.trim().parse::<u16>().ok());
    }
    auth.rsplit_once(':')
        .and_then(|(_, p)| p.trim().parse::<u16>().ok())
}

fn relay(client: TcpStream, upstream: TcpStream) -> (u64, u64, Option<String>) {
    let Ok(client_read) = client.try_clone() else {
        return (0, 0, Some("复制客户端句柄失败".to_string()));
    };
    let Ok(upstream_write) = upstream.try_clone() else {
        return (0, 0, Some("复制上游句柄失败".to_string()));
    };
    let Ok(upstream_read) = upstream.try_clone() else {
        return (0, 0, Some("复制上游句柄失败".to_string()));
    };
    let Ok(client_write) = client.try_clone() else {
        return (0, 0, Some("复制客户端句柄失败".to_string()));
    };
    let up = Arc::new(AtomicU64::new(0));
    let down = Arc::new(AtomicU64::new(0));
    let (done_tx, done_rx) = std::sync::mpsc::channel::<Option<String>>();

    let up_counter = up.clone();
    let done_tx1 = done_tx.clone();
    let t1 = thread::spawn(move || {
        let mut src = client_read;
        let mut dst = upstream_write;
        let result = copy_stream(&mut src, &mut dst, &up_counter);
        let _ = dst.shutdown(Shutdown::Write);
        let _ = done_tx1.send(result);
    });
    let down_counter = down.clone();
    let t2 = thread::spawn(move || {
        let mut src = upstream_read;
        let mut dst = client_write;
        let result = copy_stream(&mut src, &mut dst, &down_counter);
        let _ = dst.shutdown(Shutdown::Write);
        let _ = done_tx.send(result);
    });

    let first = done_rx.recv_timeout(RELAY_IDLE_TIMEOUT + Duration::from_secs(5));
    let _ = client.shutdown(Shutdown::Both);
    let _ = upstream.shutdown(Shutdown::Both);
    let _ = t1.join();
    let _ = t2.join();
    let err = match first {
        Ok(Some(e)) if !e.is_empty() => Some(e),
        Err(_) => Some("隧道空闲超时".to_string()),
        _ => None,
    };
    (
        up.load(Ordering::Relaxed),
        down.load(Ordering::Relaxed),
        err,
    )
}

fn copy_stream(src: &mut TcpStream, dst: &mut TcpStream, counter: &AtomicU64) -> Option<String> {
    let mut buf = [0u8; 32 * 1024];
    loop {
        match src.read(&mut buf) {
            Ok(0) => return None,
            Ok(n) => {
                if let Err(e) = dst.write_all(&buf[..n]) {
                    return Some(format!("写入失败：{e}"));
                }
                counter.fetch_add(n as u64, Ordering::Relaxed);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) if e.kind() == io::ErrorKind::TimedOut => return Some("传输超时".to_string()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Some(format!("读取失败：{e}")),
        }
    }
}

fn read_headers(stream: &mut TcpStream) -> io::Result<(Vec<u8>, usize)> {
    let mut buffer = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "连接在请求头完成前关闭",
            ));
        }
        buffer.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_bytes(&buffer, b"\r\n\r\n") {
            return Ok((buffer, pos + 4));
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "请求头超过 64KB",
            ));
        }
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn write_all(stream: &mut TcpStream, data: &[u8]) -> io::Result<()> {
    stream.write_all(data)?;
    stream.flush()
}

fn write_error_response(
    stream: &mut TcpStream,
    code: u16,
    reason: &str,
    message: &str,
) -> io::Result<()> {
    let body = message.replace('"', "'");
    let response = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    write_all(stream, response.as_bytes())
}

fn parse_status_code(head: &[u8]) -> Option<u16> {
    let text = String::from_utf8_lossy(head);
    text.lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()
}

fn is_timeout(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("超时")
        || lower.contains("10060")
}

struct LogDraft {
    app: String,
    pid: u32,
    method: String,
    host: String,
    url: String,
    route: String,
    status: String,
    status_kind: i32,
    latency_ms: u32,
    duration_ms: u64,
    up_bytes: u64,
    down_bytes: u64,
    result: String,
    api_kind: i32,
    detail: Vec<String>,
}

fn emit_log(shared: &Shared, mut draft: LogDraft) {
    let api_kind = if draft.host.eq_ignore_ascii_case("api.github.com") {
        let status = draft.status.parse::<u16>().unwrap_or(0);
        if status == 403 || status == 429 {
            2
        } else if draft.status_kind == 4
            || is_timeout(&draft.result)
            || is_timeout(&draft.detail.join(" "))
        {
            1
        } else {
            draft.api_kind
        }
    } else {
        draft.api_kind
    };
    if api_kind == 1 {
        draft
            .detail
            .push("API 分类：GitHub API 超时，可在偏好设置调整超时与重试次数".to_string());
    } else if api_kind == 2 {
        draft
            .detail
            .push("API 分类：GitHub API 限流（403/429），建议稍后重试或降低请求频率".to_string());
    }
    let entry = ProxyLogEntry {
        time: chrono::Local::now().format("%H:%M:%S").to_string(),
        app: draft.app,
        pid: draft.pid,
        method: draft.method,
        host: draft.host,
        url: draft.url,
        route: draft.route,
        status: draft.status,
        status_kind: draft.status_kind,
        latency_ms: draft.latency_ms,
        duration_ms: draft.duration_ms,
        up_bytes: draft.up_bytes,
        down_bytes: draft.down_bytes,
        speed_text: format_speed(draft.down_bytes, draft.duration_ms),
        result: draft.result,
        api_kind,
        detail: draft.detail.join("\n"),
    };
    logger::debug(format!("代理连接 {}", entry.to_text()));
    let _ = shared.tx.send(ServiceEvent::ProxyLog(entry));
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / 1024.0 / 1024.0)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn format_speed(down_bytes: u64, duration_ms: u64) -> String {
    if down_bytes == 0 || duration_ms == 0 {
        return "—".to_string();
    }
    let kbps = down_bytes as f64 / 1024.0 / (duration_ms as f64 / 1000.0);
    if kbps >= 1024.0 {
        format!("{:.2} MB/s", kbps / 1024.0)
    } else {
        format!("{kbps:.0} KB/s")
    }
}

fn base64_encode(text: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

// ===== 客户端应用识别 =====

fn resolve_client_app(shared: &Shared, client_port: u16) -> (String, u32) {
    if client_port == 0 {
        return ("未知".to_string(), 0);
    }
    let Some(pid) = pid_for_local_port(shared.port, client_port) else {
        return ("未知".to_string(), 0);
    };
    if let Ok(cache) = shared.names.lock() {
        if let Some(name) = cache.get(&pid) {
            return (name.clone(), pid);
        }
    }
    let name = process_name(pid).unwrap_or_else(|| format!("PID {pid}"));
    if let Ok(mut cache) = shared.names.lock() {
        cache.insert(pid, name.clone());
    }
    (name, pid)
}

#[cfg(windows)]
fn pid_for_local_port(proxy_port: u16, client_port: u16) -> Option<u32> {
    use std::ffi::c_void;
    #[repr(C)]
    struct MibTcpRowOwnerPid {
        state: u32,
        local_addr: u32,
        local_port: u32,
        remote_addr: u32,
        remote_port: u32,
        pid: u32,
    }
    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetExtendedTcpTable(
            table: *mut c_void,
            size: *mut u32,
            order: i32,
            af: u32,
            table_class: u32,
            reserved: u32,
        ) -> u32;
    }
    const AF_INET: u32 = 2;
    const TCP_TABLE_OWNER_PID_ALL: u32 = 5;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

    let mut size: u32 = 0;
    let first = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            AF_INET,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    };
    if first != ERROR_INSUFFICIENT_BUFFER || size == 0 {
        return None;
    }
    let mut buffer = vec![0u8; size as usize];
    let rc = unsafe {
        GetExtendedTcpTable(
            buffer.as_mut_ptr() as *mut c_void,
            &mut size,
            0,
            AF_INET,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let count = u32::from_ne_bytes(buffer.get(0..4)?.try_into().ok()?);
    let entry_size = std::mem::size_of::<MibTcpRowOwnerPid>();
    for index in 0..count as usize {
        let offset = 4 + index * entry_size;
        let row = buffer.get(offset..offset + entry_size)?;
        let local_port_raw = u32::from_ne_bytes(row.get(8..12)?.try_into().ok()?);
        let remote_port_raw = u32::from_ne_bytes(row.get(16..20)?.try_into().ok()?);
        let local_port = u16::from_be((local_port_raw & 0xffff) as u16);
        let remote_port = u16::from_be((remote_port_raw & 0xffff) as u16);
        if local_port == client_port && remote_port == proxy_port {
            return Some(u32::from_ne_bytes(row.get(20..24)?.try_into().ok()?));
        }
    }
    None
}

#[cfg(windows)]
fn process_name(pid: u32) -> Option<String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::Path;
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> usize;
        fn CloseHandle(handle: usize) -> i32;
        fn QueryFullProcessImageNameW(
            process: usize,
            flags: u32,
            buffer: *mut u16,
            size: *mut u32,
        ) -> i32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle == 0 {
        return None;
    }
    let mut buffer = vec![0u16; 1024];
    let mut size = buffer.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok == 0 || size == 0 {
        return None;
    }
    let path = Path::new(&OsString::from_wide(&buffer[..size as usize])).to_path_buf();
    let file = path.file_name()?.to_string_lossy().to_string();
    Some(friendly_app_name(&file))
}

fn friendly_app_name(file: &str) -> String {
    match file.to_ascii_lowercase().as_str() {
        "chrome.exe" => "Chrome".to_string(),
        "msedge.exe" => "Edge".to_string(),
        "firefox.exe" => "Firefox".to_string(),
        "opera.exe" => "Opera".to_string(),
        "brave.exe" => "Brave".to_string(),
        "360se.exe" | "360chrome.exe" => "360 浏览器".to_string(),
        "qqbrowser.exe" => "QQ 浏览器".to_string(),
        "code.exe" => "VS Code".to_string(),
        "git.exe" => "Git".to_string(),
        "curl.exe" => "curl".to_string(),
        "powershell.exe" => "PowerShell".to_string(),
        "windowsterminal.exe" => "Windows Terminal".to_string(),
        "jsgithub.exe" => "JSgithub".to_string(),
        other => other.to_string(),
    }
}

#[cfg(not(windows))]
fn pid_for_local_port(_proxy_port: u16, _client_port: u16) -> Option<u32> {
    None
}

#[cfg(not(windows))]
fn process_name(_pid: u32) -> Option<String> {
    None
}

// ===== 全局控制器（主线程/服务/卸载清理共用） =====

static GLOBAL: OnceLock<Mutex<Option<ProxyHandle>>> = OnceLock::new();

fn global_slot() -> &'static Mutex<Option<ProxyHandle>> {
    GLOBAL.get_or_init(|| Mutex::new(None))
}

pub fn install_global(handle: ProxyHandle) {
    if let Ok(mut slot) = global_slot().lock() {
        if let Some(mut old) = slot.take() {
            old.stop();
        }
        *slot = Some(handle);
    }
}

pub fn global_port() -> Option<u16> {
    global_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(ProxyHandle::port))
}

pub fn update_global_route(route: RouteConfig) {
    if let Ok(slot) = global_slot().lock() {
        if let Some(handle) = slot.as_ref() {
            handle.update_route(route);
        }
    }
}

pub fn stop_global() -> bool {
    let mut handle = global_slot().lock().ok().and_then(|mut slot| slot.take());
    if let Some(h) = handle.as_mut() {
        h.stop();
        true
    } else {
        false
    }
}

pub fn is_running() -> bool {
    global_port().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_only_proxy_rejects_foreign_hosts() {
        assert!(gh_domains::is_github_host("github.com"));
        assert!(!gh_domains::is_github_host("example.com"));
    }

    #[test]
    fn parses_http_and_socks_proxy_urls() {
        let http = parse_proxy_url("http://127.0.0.1:7890").unwrap();
        assert_eq!(http.proto, ProxyProto::Http);
        assert_eq!(http.host, "127.0.0.1");
        assert_eq!(http.port, 7890);

        let socks = parse_proxy_url("socks5://user:pass@[::1]:1080").unwrap();
        assert_eq!(socks.proto, ProxyProto::Socks5);
        assert_eq!(socks.host, "::1");
        assert_eq!(socks.port, 1080);
        assert_eq!(socks.auth, Some(("user".to_string(), "pass".to_string())));
    }

    #[test]
    fn parses_http_target_and_host_header() {
        let (host, port, path, url) = parse_http_target(
            "http://github.com/a/b?x=1",
            "GET http://github.com/a/b?x=1 HTTP/1.1",
        )
        .unwrap();
        assert_eq!(host, "github.com");
        assert_eq!(port, 80);
        assert_eq!(path, "/a/b?x=1");
        assert!(url.ends_with("/a/b?x=1"));

        let (host, port, path, _) =
            parse_http_target("/x", "GET /x HTTP/1.1\r\nHost: api.github.com:8080\r\n").unwrap();
        assert_eq!(host, "api.github.com");
        assert_eq!(port, 8080);
        assert_eq!(path, "/x");
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64_encode("user:pass"), "dXNlcjpwYXNz");
        assert_eq!(base64_encode("a"), "YQ==");
        assert_eq!(base64_encode("ab"), "YWI=");
    }
}
