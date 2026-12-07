//! 实时链路守护
//!
//! 以低优先级后台线程周期性探测当前 hosts 加速段中的 IP，发现 TCP 443
//! 超时/拒绝/重置后，从候选列表与内置官方兜底 IP 中并发挑选可用备选，
//! 通过 TLS 校验后原子重写 hosts 并刷新 DNS，实现无感切换。
//!
//! 设计约束：
//! - 单线程调度 + 固定小并发探测，间隔与超时均由设置页毫秒级控制；
//! - 网络操作期间不持有 AppState 锁；
//! - 仅管理员模式可写 hosts；普通权限只提示一次，不反复刷状态栏；
//! - 与一键加速/还原共用 hosts 写锁，避免并发覆盖。

use crate::core::service::ServiceEvent;
use crate::core::{hosts, logger, network};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

const ACTIVE_WORKERS: usize = 16;
const CANDIDATE_WORKERS: usize = 6;
const MAX_CANDIDATES: usize = 12;
const MAX_TLS_TRIES: usize = 3;
const NOTICE_COOLDOWN: Duration = Duration::from_secs(60);
const FAILOVER_RETRY_COOLDOWN: Duration = Duration::from_secs(30);
const SECONDARY_PER_CYCLE: usize = 8;

/// 核心域名每轮必测；其余域名分片轮转，避免几十个域名同时探测拖慢机器。
const CORE_WATCH_DOMAINS: &[&str] = &[
    "github.com",
    "api.github.com",
    "codeload.github.com",
    "raw.githubusercontent.com",
    "objects.githubusercontent.com",
    "github.githubassets.com",
    "gist.github.com",
];

/// 这两个域名额外做一次 TLS 握手，能识别“TCP 通但 SNI/TLS 被干扰”的假连通。
const TLS_HEALTH_DOMAINS: &[&str] = &["github.com", "api.github.com"];

static STOP: AtomicBool = AtomicBool::new(false);

/// 请求守护线程在下一轮循环退出（程序关闭时调用）
pub fn stop() {
    STOP.store(true, Ordering::Release);
}

/// 主线程每轮提供给守护线程的轻量快照（不包含网络操作）
pub struct WatchInput {
    pub enabled: bool,
    pub interval_ms: u64,
    pub timeout_ms: u64,
    pub strict_tls: bool,
    pub tls_fallback: bool,
    pub is_admin: bool,
    pub candidates: Vec<(String, String)>,
    pub test_timeout_secs: f64,
}

/// 启动常驻守护线程；`snapshot` 每次只短暂持锁读取配置与候选。
pub fn spawn<F>(tx: Sender<ServiceEvent>, mut snapshot: F) -> thread::JoinHandle<()>
where
    F: FnMut() -> WatchInput + Send + 'static,
{
    thread::spawn(move || {
        set_low_priority();
        let mut warned_no_admin = false;
        let mut last_logged: Option<(u64, u64)> = None;
        let mut last_notice: HashMap<String, Instant> = HashMap::new();
        let mut retry_after: HashMap<String, Instant> = HashMap::new();
        let mut rotate = 0usize;

        loop {
            if STOP.load(Ordering::Acquire) {
                break;
            }

            let input = snapshot();
            if !input.enabled {
                warned_no_admin = false;
                last_logged = None;
                sleep_ms(500);
                continue;
            }

            let active = hosts::active_accel_map();
            if active.is_empty() {
                warned_no_admin = false;
                sleep_ms(500);
                continue;
            }

            if !input.is_admin {
                if !warned_no_admin {
                    send_notice(
                        &tx,
                        1,
                        "实时链路守护需管理员权限才能自动切换，请以管理员身份运行",
                    );
                    warned_no_admin = true;
                }
                sleep_ms(input.interval_ms.max(500));
                continue;
            }
            warned_no_admin = false;

            let key = (input.interval_ms, input.timeout_ms);
            if last_logged != Some(key) {
                logger::info(format!(
                    "实时链路守护已启用：间隔 {} ms，超时 {} ms，当前 {} 个域名",
                    input.interval_ms,
                    input.timeout_ms,
                    active.len()
                ));
                last_logged = Some(key);
            }

            let cycle_start = Instant::now();
            let failures = probe_active(&active, input.timeout_ms, input.strict_tls, &mut rotate);

            if !failures.is_empty() {
                // 以最新 hosts 为准，避免用户刚还原/改写后被旧快照覆盖
                let mut current = hosts::active_accel_map();
                if current.is_empty() {
                    current = active.clone();
                }

                for (domain, old_ip) in failures {
                    if current.get(&domain).map(String::as_str) != Some(old_ip.as_str()) {
                        continue;
                    }
                    if retry_after
                        .get(&domain)
                        .is_some_and(|at| at.elapsed() < FAILOVER_RETRY_COOLDOWN)
                    {
                        continue;
                    }
                    match pick_alternative(&domain, &old_ip, &input) {
                        Some((new_ip, latency_ms)) => {
                            current.insert(domain.clone(), new_ip.clone());
                            match hosts::write_accel_section(&current) {
                                Ok(report) => {
                                    retry_after.remove(&domain);
                                    let _ = hosts::flush_dns();
                                    if !report.mismatched.is_empty() {
                                        logger::warn(format!(
                                            "实时切换后 hosts 自检不一致：{}",
                                            report.mismatched.join("；")
                                        ));
                                    }
                                    logger::info(format!(
                                        "实时链路自动切换：{domain} {old_ip} -> {new_ip}（{latency_ms} ms）"
                                    ));
                                    let _ = tx.send(ServiceEvent::LinkFailover {
                                        domain: domain.clone(),
                                        from: old_ip.clone(),
                                        to: new_ip.clone(),
                                        latency_ms,
                                    });
                                    // 切换完成后异步测一次真实下行速度，不阻塞守护循环
                                    let speed_tx = tx.clone();
                                    let speed_domain = domain.clone();
                                    let speed_ip = new_ip.clone();
                                    let timeout = input.test_timeout_secs;
                                    thread::spawn(move || {
                                        let sp = network::measure_real_speed(
                                            &speed_domain,
                                            &speed_ip,
                                            timeout,
                                        );
                                        let _ = speed_tx.send(ServiceEvent::LinkSpeed {
                                            domain: speed_domain,
                                            ip: speed_ip,
                                            speed_kbps: sp.speed_kbps,
                                            latency_ms: sp.latency_ms,
                                            reason: sp.reason,
                                        });
                                    });
                                }
                                Err(e) => {
                                    retry_after.insert(domain.clone(), Instant::now());
                                    let msg = format!("自动切换写入 hosts 失败：{e}");
                                    logger::warn(&msg);
                                    send_notice_throttled(
                                        &tx,
                                        &mut last_notice,
                                        &domain,
                                        2,
                                        &msg,
                                    );
                                }
                            }
                        }
                        None => {
                            retry_after.insert(domain.clone(), Instant::now());
                            let msg =
                                format!("{domain} 当前链路不可用，暂未找到通过的备选 IP");
                            logger::warn(&msg);
                            send_notice_throttled(&tx, &mut last_notice, &domain, 1, &msg);
                        }
                    }
                }
            }

            let interval = Duration::from_millis(input.interval_ms.max(100));
            let elapsed = cycle_start.elapsed();
            if elapsed < interval {
                thread::sleep(interval - elapsed);
            } else {
                // 本轮探测已超过间隔，短暂让出 CPU 后立即进入下一轮
                thread::sleep(Duration::from_millis(30));
            }
        }
        logger::info("实时链路守护已停止");
    })
}

fn probe_active(
    active: &BTreeMap<String, String>,
    timeout_ms: u64,
    strict_tls: bool,
    rotate: &mut usize,
) -> Vec<(String, String)> {
    let items = select_probe_items(active, rotate);
    if items.is_empty() {
        return Vec::new();
    }

    let timeout = Duration::from_millis(timeout_ms.clamp(100, 5_000));
    let next = AtomicUsize::new(0);
    let failures = Mutex::new(Vec::new());
    let workers = ACTIVE_WORKERS.min(items.len());

    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let idx = next.fetch_add(1, Ordering::Relaxed);
                if idx >= items.len() {
                    break;
                }
                let (domain, ip) = &items[idx];
                let healthy = if strict_tls
                    && TLS_HEALTH_DOMAINS
                        .iter()
                        .any(|d| d.eq_ignore_ascii_case(domain))
                {
                    network::verify_tls_single(domain, ip, timeout, false).ok
                } else {
                    network::tcp_connect_ip(ip, network::TEST_PORT, timeout)
                        .latency_ms
                        .is_some()
                };
                if !healthy {
                    if let Ok(mut out) = failures.lock() {
                        out.push((domain.clone(), ip.clone()));
                    }
                }
            });
        }
    });

    failures.into_inner().unwrap_or_default()
}

fn select_probe_items(
    active: &BTreeMap<String, String>,
    rotate: &mut usize,
) -> Vec<(String, String)> {
    let mut core = Vec::new();
    let mut secondary = Vec::new();
    for (domain, ip) in active {
        let item = (domain.clone(), ip.clone());
        if CORE_WATCH_DOMAINS
            .iter()
            .any(|d| d.eq_ignore_ascii_case(domain))
        {
            core.push(item);
        } else {
            secondary.push(item);
        }
    }

    if secondary.is_empty() {
        *rotate = 0;
        return core;
    }

    let len = secondary.len();
    let start = *rotate % len;
    let take = SECONDARY_PER_CYCLE.min(len);
    core.extend(
        (0..take).map(|i| secondary[(start + i) % len].clone()),
    );
    *rotate = (start + take) % len;
    core
}

fn probe_candidates(candidates: &[String], timeout: Duration) -> Vec<(String, u32)> {
    if candidates.is_empty() {
        return Vec::new();
    }

    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    let workers = CANDIDATE_WORKERS.min(candidates.len());

    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let idx = next.fetch_add(1, Ordering::Relaxed);
                if idx >= candidates.len() {
                    break;
                }
                let ip = &candidates[idx];
                if let Some(ms) =
                    network::tcp_connect_ip(ip, network::TEST_PORT, timeout).latency_ms
                {
                    if let Ok(mut out) = results.lock() {
                        out.push((ip.clone(), ms));
                    }
                }
            });
        }
    });

    let mut out = results.into_inner().unwrap_or_default();
    out.sort_by_key(|(_, ms)| *ms);
    out
}

fn pick_alternative(domain: &str, current_ip: &str, input: &WatchInput) -> Option<(String, u32)> {
    let candidates = collect_candidates(domain, current_ip, &input.candidates);
    if candidates.is_empty() {
        return None;
    }

    let timeout = Duration::from_millis(input.timeout_ms.clamp(100, 5_000));
    let probed = probe_candidates(&candidates, timeout);
    if probed.is_empty() {
        return None;
    }

    if !input.strict_tls || !network::is_tls_verify_domain(domain) {
        return probed.into_iter().next();
    }

    let mut tcp_fallback: Option<(String, u32)> = None;
    let mut cert_blocked = false;
    for (tls_tries, (ip, ms)) in probed.into_iter().enumerate() {
        if tcp_fallback.is_none() {
            tcp_fallback = Some((ip.clone(), ms));
        }
        if tls_tries >= MAX_TLS_TRIES {
            break;
        }

        let tls = network::verify_tls_single(domain, &ip, timeout, false);
        if tls.ok {
            return Some((ip, tls.https_ms.unwrap_or(ms)));
        }
        if tls.is_cert_error {
            cert_blocked = true;
        }
    }

    if input.tls_fallback && !cert_blocked {
        tcp_fallback
    } else {
        None
    }
}

/// 收集某域名的备选 IP：内置官方兜底优先，其后是本地候选，去重并限制数量。
fn collect_candidates(
    domain: &str,
    current_ip: &str,
    candidates: &[(String, String)],
) -> Vec<String> {
    let dom = domain.to_ascii_lowercase();
    if !hosts::is_allowed_domain(&dom) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for (builtin_domain, ips) in hosts::BUILTIN_FALLBACKS {
        if builtin_domain.eq_ignore_ascii_case(&dom) {
            for ip in *ips {
                push_candidate(&mut out, &mut seen, ip, current_ip);
            }
        }
    }
    for (ip, candidate_domain) in candidates {
        if candidate_domain.eq_ignore_ascii_case(&dom) {
            push_candidate(&mut out, &mut seen, ip, current_ip);
        }
    }

    out.truncate(MAX_CANDIDATES);
    out
}

fn push_candidate(out: &mut Vec<String>, seen: &mut HashSet<String>, ip: &str, current_ip: &str) {
    let ip = ip.trim();
    if ip.is_empty()
        || ip == current_ip
        || !hosts::is_public_ip(ip)
        || !seen.insert(ip.to_string())
    {
        return;
    }
    out.push(ip.to_string());
}

fn send_notice(tx: &Sender<ServiceEvent>, level: i32, message: &str) {
    let _ = tx.send(ServiceEvent::LinkWatchNotice {
        level,
        message: message.to_string(),
    });
}

fn send_notice_throttled(
    tx: &Sender<ServiceEvent>,
    last_notice: &mut HashMap<String, Instant>,
    key: &str,
    level: i32,
    message: &str,
) {
    let now = Instant::now();
    if last_notice
        .get(key)
        .is_some_and(|last| now.duration_since(*last) < NOTICE_COOLDOWN)
    {
        return;
    }
    last_notice.insert(key.to_string(), now);
    send_notice(tx, level, message);
}

fn sleep_ms(ms: u64) {
    thread::sleep(Duration::from_millis(ms.clamp(50, 60_000)));
}

#[cfg(windows)]
fn set_low_priority() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> isize;
        fn SetThreadPriority(thread: isize, priority: i32) -> i32;
    }
    const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[cfg(not(windows))]
fn set_low_priority() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_candidates_prefers_builtin_and_dedupes() {
        let candidates = vec![
            ("140.82.112.3".to_string(), "github.com".to_string()),
            ("20.205.243.168".to_string(), "api.github.com".to_string()),
            ("140.82.112.3".to_string(), "github.com".to_string()),
        ];
        let out = collect_candidates("github.com", "20.27.177.113", &candidates);

        assert!(out.contains(&"140.82.112.3".to_string()));
        assert!(!out.contains(&"20.27.177.113".to_string()));
        assert_eq!(
            out.iter()
                .filter(|ip| ip.as_str() == "140.82.112.3")
                .count(),
            1
        );
        assert!(out.len() <= MAX_CANDIDATES);
    }

    #[test]
    fn collect_candidates_ignores_other_domains() {
        let candidates = vec![("1.1.1.1".to_string(), "example.com".to_string())];
        let out = collect_candidates("example.com", "8.8.8.8", &candidates);
        // 1.1.1.1 是公网 IP，但不在 GitHub 白名单里，应被过滤
        assert!(out.is_empty());
    }

    #[test]
    fn select_probe_items_covers_core_every_cycle_and_rotates_secondary() {
        let mut active = BTreeMap::new();
        active.insert("github.com".to_string(), "140.82.112.3".to_string());
        active.insert("api.github.com".to_string(), "140.82.112.6".to_string());
        for i in 0..20 {
            active.insert(format!("node{i}.github.com"), "1.1.1.1".to_string());
        }

        let mut rotate = 0;
        let mut seen = HashSet::new();
        for _ in 0..3 {
            let items = select_probe_items(&active, &mut rotate);
            assert!(items.iter().any(|(d, _)| d == "github.com"));
            assert!(items.iter().any(|(d, _)| d == "api.github.com"));
            assert!(items.len() <= CORE_WATCH_DOMAINS.len() + SECONDARY_PER_CYCLE);
            for (domain, _) in items {
                if !CORE_WATCH_DOMAINS.contains(&domain.as_str()) {
                    seen.insert(domain);
                }
            }
        }
        assert_eq!(seen.len(), 20);
    }
}
