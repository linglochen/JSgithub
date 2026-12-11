//! 全环境四级自适应加速服务编排引擎
//!
//! 任何后台任务均通过 `mpsc::Sender<ServiceEvent>` 向主线程上报进度、测速快照、
//! 连通性报告与终态结果，严格做到不阻塞 UI 线程、不持锁重入、失败 100% 零残留。

use crate::core::network::{ConnectivityReport, ProbeResult, SpeedResult};
use crate::core::{
    config, download, fileio, git_accel, hosts, local_proxy, logger, network, proxy, update,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;

#[derive(Clone, Debug)]
pub enum ServiceEvent {
    Progress {
        text: String,
        done: usize,
        total: usize,
    },
    ProbeBatch(HashMap<String, ProbeResult>),
    SpeedBatch(HashMap<(String, String), SpeedResult>),
    CandidatesChanged(Vec<(String, String)>),
    ConnectivityDone(ConnectivityReport),
    DownloadMirrorsDone(Vec<download::MirrorProbeResult>),
    EngineStatusRefresh {
        hosts_enabled: bool,
        hosts_count: usize,
        hosts_readonly: bool,
        degraded_git_only: bool,
        git_mirror: git_accel::GitMirrorStatus,
        git_tuning_enabled: bool,
        proxy_info: proxy::ProxyInfo,
        git_proxy_enabled: bool,
    },
    OpFinished {
        ok: bool,
        degraded: bool,
        message: String,
        toast: bool,
    },
    UpdateCheckDone {
        manual: bool,
        result: Result<Option<update::UpdateInfo>, String>,
    },
    UpdateProgress {
        done: u64,
        total: u64,
    },
    UpdateDownloadDone {
        result: Result<std::path::PathBuf, String>,
    },
    /// 实时链路守护成功切换了一条域名映射
    LinkFailover {
        domain: String,
        from: String,
        to: String,
        latency_ms: u32,
    },
    /// 实时链路守护提示（level: 1=警告 2=错误）
    LinkWatchNotice {
        level: i32,
        message: String,
    },
    /// 链路切换后的真实下行测速结果
    LinkSpeed {
        domain: String,
        ip: String,
        speed_kbps: Option<f64>,
        latency_ms: Option<u32>,
        reason: Option<String>,
    },
    /// 本地 GitHub 加速代理的连接日志（应用名/URL/延迟/网速/结果/详情）
    ProxyLog(local_proxy::ProxyLogEntry),
    /// 通知主线程启动/刷新本地抗 SNI 加速代理（双引擎一键加速或免提权模式）
    EnsureLocalProxy {
        reason: String,
    },
}

fn send_progress(tx: &Sender<ServiceEvent>, text: impl Into<String>, done: usize, total: usize) {
    let _ = tx.send(ServiceEvent::Progress {
        text: text.into(),
        done,
        total,
    });
}

pub fn emit_engine_snapshot(
    tx: &Sender<ServiceEvent>,
    cfg: &config::AppConfig,
    degraded_git_only: bool,
) {
    let count = hosts::count_accel_entries();
    let _ = tx.send(ServiceEvent::EngineStatusRefresh {
        hosts_enabled: count > 0,
        hosts_count: count,
        hosts_readonly: hosts::hosts_is_readonly(),
        degraded_git_only,
        git_mirror: git_accel::status(cfg),
        git_tuning_enabled: git_accel::git_tuning_is_enabled(),
        proxy_info: proxy::detect_and_verify(),
        git_proxy_enabled: proxy::git_proxy_is_enabled(),
    });
}

/// 多源并发聚合更新 + DoH 无污染实时解析发现边缘 IP
pub fn run_update_online(
    tx: &Sender<ServiceEvent>,
    cfg: &config::AppConfig,
    silent: bool,
) -> Result<String, String> {
    send_progress(tx, "正在并发聚合全网 Hosts 源与 DoH 节点…", 0, 0);
    let mut combined: Vec<(String, String)> = Vec::new();
    let mut ok_sources = 0usize;

    match network::fetch_multi_source_hosts(&cfg.remote_sources) {
        Ok((cnt, pairs)) => {
            ok_sources = cnt;
            combined.extend(pairs);
        }
        Err(e) => {
            logger::warn(format!("在线 Hosts 源拉取受阻：{e}"));
        }
    }

    let mut doh_count = 0usize;
    if cfg.doh_discovery_enabled {
        let doh_pairs = network::discover_ips_via_doh();
        doh_count = doh_pairs.len();
        combined.extend(doh_pairs);
    }

    if combined.is_empty() {
        return Err("多源 Hosts 与 DoH 解析均未获取到有效节点".to_string());
    }

    let (allowed, rejected) = hosts::filter_allowed_entries(&combined);
    if rejected > 0 {
        logger::debug(format!("已过滤 {rejected} 条非白名单/私网条目"));
    }
    let (added, total) = hosts::merge_remote_into_local(&allowed, true)?;
    if let Ok(pairs) = hosts::load_candidate_pairs() {
        let _ = tx.send(ServiceEvent::CandidatesChanged(pairs));
    }
    let msg = format!(
        "聚合更新完成：{ok_sources} 个源 + DoH({doh_count})，新增 {added} 条，共 {total} 条候选"
    );
    logger::info(&msg);
    if !silent {
        let _ = tx.send(ServiceEvent::OpFinished {
            ok: true,
            degraded: false,
            message: msg.clone(),
            toast: false,
        });
    }
    Ok(msg)
}

/// 全环境一键加速主流程（管理员完整版；若 hosts 被杀软锁死自动降级 Git 镜像）
pub fn run_enable_accel(
    tx: &Sender<ServiceEvent>,
    cfg: &config::AppConfig,
    cancel: &Arc<AtomicBool>,
    silent: bool,
) {
    logger::info("收到一键加速请求，开始执行全环境自适应流程");
    send_progress(tx, "正在准备环境与清理残留缓存…", 0, 0);

    // 0. 顺手清理系统目录历史遗留的 hosts.*.tmp 垃圾（含旧 Python 版残留的只读 .tmp）
    let (cleaned, clean_fail) = hosts::cleanup_all_stale_temps();
    if cleaned > 0 {
        logger::info(format!("预清理完成：已移除 {cleaned} 个历史残留临时文件"));
    } else if clean_fail > 0 {
        logger::warn(format!(
            "预清理时有 {clean_fail} 个残留文件无法删除（可能被占用）"
        ));
    }

    if cancel.load(Ordering::Acquire) {
        finish_cancelled(tx);
        return;
    }

    // 1. 按配置先在线多源更新（失败自动静默降级使用本地列表 + 内置兜底）
    if cfg.auto_update_on_enable {
        if let Err(e) = run_update_online(tx, cfg, true) {
            logger::warn(format!("在线更新失败，无缝使用本地与内置候选继续：{e}"));
        }
        if cancel.load(Ordering::Acquire) {
            finish_cancelled(tx);
            return;
        }
    }

    // 2. 首次原始备份
    send_progress(tx, "正在检查原始 hosts 备份…", 0, 0);
    if let Err(e) = hosts::ensure_backup() {
        logger::warn(format!("创建原始备份受阻（{e}），将尝试继续安全写入"));
    }

    // 3. 加载候选并补充内置官方兜底 IP
    let raw_pairs = match hosts::load_candidate_pairs() {
        Ok(p) => p,
        Err(e) => {
            logger::error(&e);
            finish_error(tx, e);
            return;
        }
    };
    let _ = tx.send(ServiceEvent::CandidatesChanged(raw_pairs.clone()));
    let (allowed, _) = hosts::filter_allowed_entries(&raw_pairs);
    let usable = hosts::with_builtin_fallbacks(&allowed);
    if usable.is_empty() {
        finish_error(
            tx,
            "候选列表中没有可用的 GitHub 域名，请先更新列表".to_string(),
        );
        return;
    }

    // 4. TCP 443 并发测速
    let unique_ips: Vec<String> = usable
        .iter()
        .map(|(ip, _)| ip.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    send_progress(
        tx,
        format!("正在并发测速 0/{} 个 IP…", unique_ips.len()),
        0,
        unique_ips.len(),
    );
    let tx_p = tx.clone();
    let probe_map = network::test_ips_concurrent(
        &unique_ips,
        cfg.test_timeout_secs,
        cancel,
        move |done, total| {
            send_progress(
                &tx_p,
                format!("正在并发测速 {done}/{total} 个 IP…"),
                done,
                total,
            );
        },
    );
    let _ = tx.send(ServiceEvent::ProbeBatch(probe_map.clone()));

    if cancel.load(Ordering::Acquire) {
        finish_cancelled(tx);
        return;
    }

    let mut best = network::pick_best_from_results(&usable, &probe_map);
    if best.is_empty() {
        let pinfo = proxy::detect_and_verify();
        let reason = if pinfo.enabled {
            format!(
                "全部候选 IP 直连不可达（检测到系统代理：{}）",
                pinfo.describe()
            )
        } else {
            "当前网络下全部候选 IP 直连不可达".to_string()
        };
        logger::warn(&reason);
        if cfg.auto_fallback_git_mirror {
            try_degraded_git_mirror(tx, cfg, &reason);
        } else {
            finish_error(tx, format!("{reason}，请改用 Git 镜像或下载加速链接"));
        }
        return;
    }

    // 按域名整理全部 TCP 可用候选（延迟升序）
    let mut cands_by_domain: HashMap<String, Vec<(u32, String)>> = HashMap::new();
    for (ip, dom) in &usable {
        if let Some(ms) = probe_map.get(ip).and_then(|r| r.latency_ms) {
            cands_by_domain
                .entry(dom.clone())
                .or_default()
                .push((ms, ip.clone()));
        }
    }
    for list in cands_by_domain.values_mut() {
        list.sort_by_key(|(ms, _)| *ms);
        list.dedup_by(|a, b| a.1 == b.1);
    }

    // 5. 核心域名严格 TLS 校验（开启 selection_probe_https 时一并测 HTTPS 首字节选优）
    let mut tls_fallback_domains = Vec::new();
    let mut https_selected_count = 0usize;
    if cfg.strict_tls_verify {
        let limit = cfg.tls_candidate_limit.max(1);
        let mut domain_cands: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut checks: Vec<(String, String)> = Vec::new();
        for (dom, best_ip) in &best {
            if !network::is_tls_verify_domain(dom) {
                continue;
            }
            let mut ips = vec![best_ip.clone()];
            if let Some(list) = cands_by_domain.get(dom) {
                for (_, ip) in list {
                    if !ips.contains(ip) {
                        ips.push(ip.clone());
                    }
                    if ips.len() >= limit {
                        break;
                    }
                }
            }
            for ip in &ips {
                checks.push((dom.clone(), ip.clone()));
            }
            domain_cands.insert(dom.clone(), ips);
        }

        if !checks.is_empty() {
            let mode_label = if cfg.selection_probe_https {
                "TLS + HTTPS 精确选优"
            } else {
                "TLS 严格校验"
            };
            logger::info(format!("开始 {mode_label}：{} 个候选", checks.len()));
            send_progress(
                tx,
                format!("正在执行 {mode_label}（0/{}）…", checks.len()),
                0,
                checks.len(),
            );
            let tx_t = tx.clone();
            let timeout = if cfg.selection_probe_https {
                cfg.selection_https_timeout
            } else {
                network::TLS_VERIFY_TIMEOUT_SECS
            };
            let verified = network::verify_tls_candidates(
                &checks,
                timeout,
                cfg.selection_probe_https,
                cancel,
                move |done, total| {
                    send_progress(
                        &tx_t,
                        format!("正在校验证书与链路（{done}/{total}）…"),
                        done,
                        total,
                    );
                },
            );
            if cancel.load(Ordering::Acquire) {
                finish_cancelled(tx);
                return;
            }

            let mut selected: BTreeMap<String, String> = best
                .iter()
                .filter(|(d, _)| !domain_cands.contains_key(*d))
                .map(|(d, ip)| (d.clone(), ip.clone()))
                .collect();

            for (dom, ips) in &domain_cands {
                let mut ok_list: Vec<(String, u32)> = Vec::new();
                let mut has_cert_err = false;
                let mut reasons = Vec::new();
                for ip in ips {
                    if let Some(res) = verified.get(&(dom.clone(), ip.clone())) {
                        if res.ok {
                            ok_list.push((ip.clone(), res.https_ms.unwrap_or(9999)));
                        } else {
                            if res.is_cert_error {
                                has_cert_err = true;
                            }
                            if let Some(r) = &res.reason {
                                reasons.push(r.clone());
                            }
                        }
                    }
                }
                if !ok_list.is_empty() {
                    if cfg.selection_probe_https {
                        ok_list.sort_by_key(|(_, ms)| *ms);
                        https_selected_count += 1;
                    }
                    let chosen = ok_list[0].0.clone();
                    if best.get(dom).map(String::as_str) != Some(chosen.as_str()) {
                        logger::info(format!(
                            "优选切换：{dom} -> {chosen}（原 {}）",
                            best.get(dom).map(String::as_str).unwrap_or("-")
                        ));
                    }
                    selected.insert(dom.clone(), chosen);
                } else if cfg.tls_failure_fallback && !has_cert_err {
                    // 网络层重置/超时，非证书劫持，按 TCP 可用回退
                    if let Some(orig) = best.get(dom) {
                        selected.insert(dom.clone(), orig.clone());
                        tls_fallback_domains.push(dom.clone());
                        logger::warn(format!(
                            "TLS 受网络干扰（{}），仍按 TCP 可用写入：{dom} -> {orig}",
                            reasons.join("、")
                        ));
                    }
                } else {
                    logger::warn(format!(
                        "TLS/HTTPS 校验未通过，不写入可能失效的 hosts 映射（将由本地抗 SNI 代理接管）：{dom}（{}）",
                        reasons.join("、")
                    ));
                }
            }
            best = selected;
        }
    }

    if best.is_empty() {
        let reason = "核心域名 TLS 校验全部未通过，已中止写入 hosts";
        logger::error(reason);
        if cfg.auto_fallback_git_mirror {
            try_degraded_git_mirror(tx, cfg, reason);
        } else {
            finish_error(tx, reason.to_string());
        }
        return;
    }

    // 6. 三级安全零残留写入系统 hosts
    send_progress(tx, "正在写入系统 hosts（零残留模式）…", 0, 0);
    match hosts::write_accel_section(&best) {
        Ok(report) => {
            let dns_ok = hosts::flush_dns();
            let mut msg = format!(
                "加速已启用：写入 {} 个优选域名（{}）",
                best.len(),
                report.method.label()
            );
            if report.cleared_readonly {
                msg.push_str("，已自动解除 hosts 只读属性");
            }
            if cleaned > 0 {
                msg.push_str(&format!("，已清理 {cleaned} 个旧残留 .tmp"));
            }
            if https_selected_count > 0 {
                msg.push_str(&format!("，HTTPS 精确选优 {https_selected_count} 项"));
            }
            if !tls_fallback_domains.is_empty() {
                msg.push_str(&format!(
                    "，{} 项 TLS 干扰已 TCP 回退",
                    tls_fallback_domains.len()
                ));
            }
            if !report.mismatched.is_empty() {
                msg.push_str("；注意：部分条目写入后被并发改写，请检查其他 hosts 工具");
            }
            if !dns_ok {
                msg.push_str("；DNS 刷新未成功，可手动执行 ipconfig /flushdns");
            }
            logger::info(&msg);
            emit_engine_snapshot(tx, cfg, false);
            if cfg.enable_dual_engine {
                let _ = tx.send(ServiceEvent::EnsureLocalProxy {
                    reason: "双引擎一键加速".to_string(),
                });
            }
            let _ = tx.send(ServiceEvent::OpFinished {
                ok: true,
                degraded: false,
                message: if cfg.enable_dual_engine {
                    format!("{msg}；已联动本地抗 SNI 代理")
                } else {
                    msg
                },
                toast: !silent,
            });
        }
        Err(fileio::SafeWriteError::PermissionLocked(err_msg)) => {
            logger::error(&err_msg);
            // 再次确保清理干净零残留
            let _ = hosts::cleanup_all_stale_temps();
            if cfg.auto_fallback_git_mirror {
                try_degraded_git_mirror(tx, cfg, &err_msg);
            } else {
                emit_engine_snapshot(tx, cfg, false);
                finish_error(tx, err_msg);
            }
        }
        Err(fileio::SafeWriteError::Io(err_msg)) => {
            logger::error(&err_msg);
            let _ = hosts::cleanup_all_stale_temps();
            emit_engine_snapshot(tx, cfg, false);
            finish_error(tx, err_msg);
        }
    }
}

/// 降级/免提权路径：当无管理员权限、直连全阻断或 hosts 被杀软锁死时，
/// 自动启动免提权「本地抗 SNI 代理（HTTP PAC）+ Git 镜像加速 + 下载节点测速」，确保网页与 Git 均可直达！
pub fn try_degraded_git_mirror(
    tx: &Sender<ServiceEvent>,
    cfg: &config::AppConfig,
    trigger_reason: &str,
) {
    logger::warn(format!(
        "进入免提权/降级加速路径（{trigger_reason}），启动本地抗 SNI 代理与 Git 镜像…"
    ));
    send_progress(tx, "正在启用本地抗 SNI 代理（免提权）与测速镜像…", 0, 0);

    // 1. 优先启动/刷新本地抗 SNI 代理 + HTTP PAC（免管理员权限即可直接加速浏览器访问 GitHub 网页！）
    let _ = tx.send(ServiceEvent::EnsureLocalProxy {
        reason: "免提权抗 SNI 网页加速".to_string(),
    });

    // 2. 尝试刷新一次在线多源 IP 池，供本地代理立即使用最新优选节点
    if cfg.auto_update_on_enable {
        let _ = run_update_online(tx, cfg, true);
    }

    // 3. 同步测速下载镜像节点
    let mirrors = cfg.all_mirrors();
    let dl_res = download::probe_mirrors(&mirrors);
    let fastest_dl = dl_res.iter().find(|m| m.ok).map(|m| m.prefix.clone());
    let _ = tx.send(ServiceEvent::DownloadMirrorsDone(dl_res));

    match git_accel::enable(cfg) {
        Ok(git_msg) => {
            let dl_hint = fastest_dl
                .map(|m| format!("；下载最快：{m}"))
                .unwrap_or_default();
            let msg = format!(
                "免提权双通道已开启：本地抗 SNI 代理（HTTP PAC）已就绪；{git_msg}{dl_hint}"
            );
            logger::info(&msg);
            emit_engine_snapshot(tx, cfg, true);
            let _ = tx.send(ServiceEvent::OpFinished {
                ok: true,
                degraded: true,
                message: msg,
                toast: true,
            });
        }
        Err(git_err) => {
            let msg =
                format!("已启用本地抗 SNI 代理（网页可直连 GitHub）；Git 镜像未就绪（{git_err}）");
            logger::warn(&msg);
            emit_engine_snapshot(tx, cfg, true);
            let _ = tx.send(ServiceEvent::OpFinished {
                ok: true,
                degraded: true,
                message: msg,
                toast: true,
            });
        }
    }
}

pub fn run_disable_or_restore(tx: &Sender<ServiceEvent>, cfg: &config::AppConfig) {
    let mut notes: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();

    send_progress(tx, "正在还原原始 hosts 并刷新 DNS…", 0, 5);
    let (cleaned, _) = hosts::cleanup_all_stale_temps();
    match hosts::restore_from_backup() {
        Ok(msg) => notes.push(msg),
        Err(e) => {
            logger::error(&e);
            failed.push(format!("hosts：{e}"));
        }
    }

    send_progress(tx, "正在还原 Git 镜像配置…", 1, 5);
    if git_accel::find_git().is_some() {
        match git_accel::disable(cfg) {
            Ok(msg) => notes.push(msg),
            Err(e) => failed.push(format!("Git 镜像：{e}")),
        }
    }

    send_progress(tx, "正在还原 Git 代理配置…", 2, 5);
    if proxy::git_proxy_is_enabled() {
        match proxy::toggle_git_proxy() {
            Ok((_, msg)) => notes.push(msg),
            Err(e) => failed.push(format!("Git 代理：{e}")),
        }
    }

    send_progress(tx, "正在还原系统代理与 PAC…", 3, 5);
    if local_proxy::stop_global() {
        notes.push("已停止 GitHub 加速代理".to_string());
    }
    if let Err(e) = crate::core::wininet::restore() {
        failed.push(format!("系统代理/PAC：{e}"));
    } else {
        notes.push("系统代理/PAC 已还原".to_string());
    }

    send_progress(tx, "正在还原 Git 传输调优…", 4, 5);
    if git_accel::git_tuning_is_enabled() {
        match git_accel::toggle_git_tuning() {
            Ok((_, msg)) => notes.push(msg),
            Err(e) => failed.push(format!("Git 调优：{e}")),
        }
    }

    let _ = hosts::cleanup_all_stale_temps();
    emit_engine_snapshot(tx, cfg, false);
    if failed.is_empty() {
        let mut msg = "已停用加速并还原全部配置".to_string();
        if cleaned > 0 {
            msg.push_str(&format!("（同时清理了 {cleaned} 个残留临时文件）"));
        }
        if !notes.is_empty() {
            msg.push('：');
            msg.push_str(&notes.join("；"));
        }
        logger::info(&msg);
        let _ = tx.send(ServiceEvent::OpFinished {
            ok: true,
            degraded: false,
            message: msg,
            toast: true,
        });
    } else {
        let msg = format!(
            "部分配置还原失败：{}（hosts 已按备份处理）",
            failed.join("；")
        );
        logger::error(&msg);
        let _ = tx.send(ServiceEvent::OpFinished {
            ok: false,
            degraded: !failed.iter().any(|f| f.starts_with("hosts")),
            message: msg,
            toast: true,
        });
    }
}

pub fn run_cleanup_temps(tx: &Sender<ServiceEvent>, cfg: &config::AppConfig) {
    send_progress(tx, "正在扫描并清理残留临时缓存…", 0, 0);
    let (del, fail) = hosts::cleanup_all_stale_temps();
    let msg = if del == 0 && fail == 0 {
        "系统 hosts 目录与程序目录均干净，无残留 .tmp 文件".to_string()
    } else if fail == 0 {
        format!("清理完成：已彻底移除 {del} 个残留临时文件")
    } else {
        format!("已移除 {del} 个残留临时文件，另有 {fail} 个因被锁定/无权限未能删除")
    };
    logger::info(&msg);
    emit_engine_snapshot(tx, cfg, false);
    let _ = tx.send(ServiceEvent::OpFinished {
        ok: fail == 0,
        degraded: false,
        message: msg,
        toast: false,
    });
}

pub fn run_test_ips(
    tx: &Sender<ServiceEvent>,
    ips: Vec<String>,
    timeout_secs: f64,
    cancel: &Arc<AtomicBool>,
) {
    let total = ips.len();
    send_progress(tx, format!("正在测速 0/{total} 个 IP…"), 0, total);
    let tx_p = tx.clone();
    let res = network::test_ips_concurrent(&ips, timeout_secs, cancel, move |done, tot| {
        send_progress(&tx_p, format!("正在测速 {done}/{tot} 个 IP…"), done, tot);
    });
    let ok_cnt = res.values().filter(|r| r.latency_ms.is_some()).count();
    let _ = tx.send(ServiceEvent::ProbeBatch(res));
    if cancel.load(Ordering::Acquire) {
        finish_cancelled(tx);
    } else {
        let _ = tx.send(ServiceEvent::OpFinished {
            ok: true,
            degraded: false,
            message: format!("延迟测速完成：{ok_cnt}/{total} 个 IP 可用"),
            toast: false,
        });
    }
}

/// 延迟测速 + 真实下载测速同步进行：
/// 两个并发池同时启动，先到的延迟结果立即刷新节点表，下载完成后同一行再补上网速与实测延迟。
pub fn run_test_all_parallel(
    tx: &Sender<ServiceEvent>,
    targets: Vec<(String, String)>,
    timeout_secs: f64,
    cancel: &Arc<AtomicBool>,
) {
    let mut ips: Vec<String> = targets.iter().map(|(ip, _)| ip.clone()).collect();
    ips.sort();
    ips.dedup();
    let total = ips.len() + targets.len();
    if total == 0 {
        return;
    }
    send_progress(
        tx,
        format!(
            "同步测速：{} 个延迟 + {} 个真实下载…",
            ips.len(),
            targets.len()
        ),
        0,
        total,
    );

    let done = std::sync::atomic::AtomicUsize::new(0);
    let speed_ok = std::sync::atomic::AtomicUsize::new(0);
    let done_ref = &done;
    let speed_ok_ref = &speed_ok;
    let progress = |label: &str, finished: usize| {
        send_progress(
            tx,
            format!("{label} · {finished}/{total} 完成"),
            finished,
            total,
        );
    };
    let progress_ref = &progress;

    thread::scope(|scope| {
        scope.spawn(|| {
            let res = network::test_ips_concurrent(&ips, timeout_secs, cancel, move |_, _| {
                let finished = done_ref.fetch_add(1, Ordering::AcqRel) + 1;
                progress_ref("同步测速（延迟）", finished);
            });
            let _ = tx.send(ServiceEvent::ProbeBatch(res));
        });

        scope.spawn(|| {
            let tx_cb = tx.clone();
            let results = network::test_real_speeds_concurrent(
                &targets,
                timeout_secs.max(3.5),
                cancel,
                move |_, _, pair, res| {
                    if res.speed_kbps.is_some() {
                        speed_ok_ref.fetch_add(1, Ordering::AcqRel);
                    }
                    let mut sp = HashMap::with_capacity(1);
                    sp.insert(pair.clone(), res.clone());
                    let _ = tx_cb.send(ServiceEvent::SpeedBatch(sp));
                    if let Some(ms) = res.latency_ms {
                        let mut pr = HashMap::with_capacity(1);
                        pr.insert(
                            pair.0.clone(),
                            ProbeResult {
                                latency_ms: Some(ms),
                                reason: None,
                            },
                        );
                        let _ = tx_cb.send(ServiceEvent::ProbeBatch(pr));
                    }
                    let finished = done_ref.fetch_add(1, Ordering::AcqRel) + 1;
                    progress_ref("同步测速（真实下载）", finished);
                },
            );
            let mut batch = HashMap::new();
            batch.extend(results);
            let _ = tx.send(ServiceEvent::SpeedBatch(batch));
        });
    });

    if cancel.load(Ordering::Acquire) {
        finish_cancelled(tx);
        return;
    }
    let ok = speed_ok.load(Ordering::Acquire);
    let msg = if ok > 0 {
        format!(
            "同步测速完成：{} 个节点测得上行/下行真实速度（延迟与下载结果已合并展示）",
            ok
        )
    } else {
        "同步测速完成：未测得有效下载速度，请查看节点状态".to_string()
    };
    logger::info(&msg);
    let _ = tx.send(ServiceEvent::OpFinished {
        ok: ok > 0,
        degraded: false,
        message: msg,
        toast: false,
    });
}

/// 真实下载带宽测速（边测边回传，界面实时刷新每个节点的 MB/s 或 KB/s）
pub fn run_test_real_speeds(
    tx: &Sender<ServiceEvent>,
    targets: Vec<(String, String)>,
    timeout_secs: f64,
    cancel: &Arc<AtomicBool>,
) {
    let total = targets.len();
    if total == 0 {
        return;
    }
    send_progress(tx, format!("真实测速 0/{total}…"), 0, total);
    let tx_cb = tx.clone();
    let results = network::test_real_speeds_concurrent(
        &targets,
        timeout_secs,
        cancel,
        move |done, tot, pair, res| {
            let mut single_sp = HashMap::with_capacity(1);
            single_sp.insert(pair.clone(), res.clone());
            let _ = tx_cb.send(ServiceEvent::SpeedBatch(single_sp));

            if let Some(ms) = res.latency_ms {
                let mut single_pr = HashMap::with_capacity(1);
                single_pr.insert(
                    pair.0.clone(),
                    ProbeResult {
                        latency_ms: Some(ms),
                        reason: None,
                    },
                );
                let _ = tx_cb.send(ServiceEvent::ProbeBatch(single_pr));
            }

            let speed_hint = res
                .speed_kbps
                .map(SpeedResult::format_speed)
                .unwrap_or_else(|| res.reason.clone().unwrap_or_else(|| "失败".to_string()));
            logger::debug(format!(
                "节点测速回报 {done}/{tot}: {} {} -> {} ({}B / {}ms)",
                pair.0, pair.1, speed_hint, res.bytes, res.elapsed_ms
            ));
            send_progress(
                &tx_cb,
                format!("真实测速 {done}/{tot} · {} ({speed_hint})", pair.0),
                done,
                tot,
            );
        },
    );

    if cancel.load(Ordering::Acquire) {
        finish_cancelled(tx);
        return;
    }

    let ok_cnt = results.values().filter(|r| r.speed_kbps.is_some()).count();
    let fastest = results
        .values()
        .filter_map(|r| r.speed_kbps)
        .fold(0.0_f64, f64::max);
    let msg = if ok_cnt > 0 {
        format!(
            "真实测速完成：{ok_cnt}/{total} 可用，最高 {}",
            SpeedResult::format_speed(fastest)
        )
    } else {
        format!("真实测速完成：0/{total} 可用")
    };
    let _ = tx.send(ServiceEvent::OpFinished {
        ok: ok_cnt > 0,
        degraded: false,
        message: msg,
        toast: false,
    });
}

pub fn run_connectivity(tx: &Sender<ServiceEvent>, cfg: &config::AppConfig) {
    send_progress(tx, "正在测试 GitHub 连通性与代理环境…", 0, 0);
    let report = network::run_connectivity_test();
    let detail = report
        .links
        .iter()
        .map(|l| format!("{}={}", l.domain, l.detail))
        .collect::<Vec<_>>()
        .join(" | ");
    logger::info(format!(
        "连通性诊断：{}（{}）| {}",
        report.summary, report.tested_at, detail
    ));
    let summary = report.summary.clone();
    let ok = report.level <= 2;
    let _ = tx.send(ServiceEvent::ConnectivityDone(report));
    emit_engine_snapshot(tx, cfg, false);
    let _ = tx.send(ServiceEvent::OpFinished {
        ok,
        degraded: false,
        message: format!("连通性诊断完成：{summary}"),
        toast: false,
    });
}

pub fn run_toggle_git_mirror(tx: &Sender<ServiceEvent>, cfg: &config::AppConfig) {
    let st = git_accel::status(cfg);
    send_progress(
        tx,
        if st.enabled {
            "正在停用 Git 镜像加速…"
        } else {
            "正在测速并启用 Git 镜像加速…"
        },
        0,
        0,
    );
    let res = if st.enabled {
        git_accel::disable(cfg)
    } else {
        git_accel::enable(cfg)
    };
    emit_engine_snapshot(tx, cfg, false);
    match res {
        Ok(msg) => {
            let _ = tx.send(ServiceEvent::OpFinished {
                ok: true,
                degraded: false,
                message: msg,
                toast: true,
            });
        }
        Err(e) => {
            logger::error(&e);
            finish_error(tx, e);
        }
    }
}

pub fn run_toggle_git_proxy(tx: &Sender<ServiceEvent>, cfg: &config::AppConfig) {
    send_progress(tx, "正在切换 Git 代理配置…", 0, 0);
    let res = proxy::toggle_git_proxy();
    emit_engine_snapshot(tx, cfg, false);
    match res {
        Ok((_, msg)) => {
            let _ = tx.send(ServiceEvent::OpFinished {
                ok: true,
                degraded: false,
                message: msg,
                toast: false,
            });
        }
        Err(e) => {
            logger::error(&e);
            finish_error(tx, e);
        }
    }
}

pub fn run_toggle_git_tuning(tx: &Sender<ServiceEvent>, cfg: &config::AppConfig) {
    send_progress(tx, "正在切换 Git 传输调优参数…", 0, 0);
    let res = git_accel::toggle_git_tuning();
    emit_engine_snapshot(tx, cfg, false);
    match res {
        Ok((_, msg)) => {
            let _ = tx.send(ServiceEvent::OpFinished {
                ok: true,
                degraded: false,
                message: msg,
                toast: false,
            });
        }
        Err(e) => {
            logger::error(&e);
            finish_error(tx, e);
        }
    }
}

pub fn run_test_download_mirrors(tx: &Sender<ServiceEvent>, cfg: &config::AppConfig) {
    send_progress(tx, "正在并发测速下载镜像节点…", 0, 0);
    let mirrors = cfg.all_mirrors();
    let res = download::probe_mirrors(&mirrors);
    for item in &res {
        if item.ok {
            logger::info(format!(
                "下载镜像可用：{}（{}ms）",
                item.prefix, item.latency_ms
            ));
        } else {
            logger::warn(format!(
                "下载镜像不可用：{}（{}）",
                item.prefix,
                item.error.as_deref().unwrap_or("超时")
            ));
        }
    }
    let summary = if let Some(best) = res.iter().find(|m| m.ok) {
        format!(
            "下载节点测速完成：最快 {}（{}ms）",
            best.prefix, best.latency_ms
        )
    } else {
        "所有下载镜像节点当前不可用".to_string()
    };
    logger::info(&summary);
    let ok = res.iter().any(|m| m.ok);
    let _ = tx.send(ServiceEvent::DownloadMirrorsDone(res));
    let _ = tx.send(ServiceEvent::OpFinished {
        ok,
        degraded: false,
        message: summary,
        toast: false,
    });
}

fn finish_cancelled(tx: &Sender<ServiceEvent>) {
    logger::info("用户取消了当前任务");
    let _ = tx.send(ServiceEvent::OpFinished {
        ok: false,
        degraded: false,
        message: "已取消当前操作（未改动系统 hosts）".to_string(),
        toast: false,
    });
}

fn finish_error(tx: &Sender<ServiceEvent>, message: String) {
    let _ = tx.send(ServiceEvent::OpFinished {
        ok: false,
        degraded: false,
        message,
        toast: true,
    });
}
