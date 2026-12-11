// GUI 程序：release 打包无黑窗；debug 构建保留控制台便于排查
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod core;
mod state;
mod win32;

use crate::core::config::{self, AppConfig};
use crate::core::service::{self, ServiceEvent};
use crate::core::{
    download, fileio, gh_domains, git_accel, hosts, link_watch, local_proxy, logger, network,
    proxy, update, visit_history, wininet,
};
use crate::state::{AppState, ThemeMode};
use crate::win32::admin::{self, SingleInstanceGuard};
use crate::win32::tray::{self, TrayCommand};
use crate::win32::winpos;
use slint::{
    CloseRequestResponse, ComponentHandle, ModelRc, PhysicalPosition, PhysicalSize, SharedString,
    VecModel,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

slint::include_modules!();

const DEFAULT_LOGICAL_W: f32 = 1180.0;
const DEFAULT_LOGICAL_H: f32 = 740.0;

struct CliArgs {
    elevated: bool,
    action: Option<String>,
    service: bool,
    no_gui: bool,
    config: Option<PathBuf>,
    candidates: Option<PathBuf>,
}

fn parse_cli_args() -> CliArgs {
    let args: Vec<String> = std::env::args().collect();
    let mut elevated = false;
    let mut action = None;
    let mut service = false;
    let mut no_gui = false;
    let mut config = None;
    let mut candidates = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--elevated" => elevated = true,
            "--service" => service = true,
            "--no-gui" => no_gui = true,
            "--action" if i + 1 < args.len() => {
                action = Some(args[i + 1].clone());
                i += 1;
            }
            "--config" if i + 1 < args.len() => {
                config = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--candidates" if i + 1 < args.len() => {
                candidates = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    CliArgs {
        elevated,
        action,
        service,
        no_gui,
        config,
        candidates,
    }
}

fn format_four_ver(v: &str) -> String {
    match v.split('.').collect::<Vec<_>>()[..] {
        [a] => format!("{a}.0.0.0"),
        [a, b] => format!("{a}.{b}.0.0"),
        [a, b, c] => format!("{a}.{b}.{c}.0"),
        [a, b, c, d, ..] => format!("{a}.{b}.{c}.{d}"),
        _ => config::APP_VERSION.to_string(),
    }
}

fn apply_theme(ui: &MainWindow, mode: ThemeMode) {
    let dark = match mode {
        ThemeMode::Auto => winpos::system_dark(),
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
    };
    ui.global::<Theme>().set_dark(dark);
    ui.set_theme_mode(mode.mode_index());
    ui.set_theme_label(SharedString::from(mode.label()));
}

fn sync_columns_to_ui(ui: &MainWindow, state: &Arc<Mutex<AppState>>) {
    let (headers, cx, cw, grid_w, vis) = {
        let s = state.lock().unwrap();
        let headers = s.col_headers();
        let (cx, cw, gw) = s.compute_column_layout();
        (headers, cx, cw, gw, s.col_vis)
    };
    ui.set_h0(SharedString::from(&headers[0]));
    ui.set_h1(SharedString::from(&headers[1]));
    ui.set_h2(SharedString::from(&headers[2]));
    ui.set_h3(SharedString::from(&headers[3]));
    ui.set_h4(SharedString::from(&headers[4]));
    ui.set_col_vis0(vis[0]);
    ui.set_col_vis1(vis[1]);
    ui.set_col_vis2(vis[2]);
    ui.set_col_vis3(vis[3]);
    ui.set_col_vis4(vis[4]);
    ui.set_col_x0(cx[0]);
    ui.set_col_x1(cx[1]);
    ui.set_col_x2(cx[2]);
    ui.set_col_x3(cx[3]);
    ui.set_col_x4(cx[4]);
    ui.set_col_w0(cw[0]);
    ui.set_col_w1(cw[1]);
    ui.set_col_w2(cw[2]);
    ui.set_col_w3(cw[3]);
    ui.set_col_w4(cw[4]);
    ui.set_grid_w(grid_w);
}

fn sync_table_to_ui(ui: &MainWindow, state: &Arc<Mutex<AppState>>) {
    let (rows, summary, sel) = {
        let s = state.lock().unwrap();
        let rows: Vec<CandRow> = s
            .visible_rows
            .iter()
            .map(|r| CandRow {
                ip: SharedString::from(&r.ip),
                domain: SharedString::from(&r.domain),
                latency: SharedString::from(&r.latency_text),
                speed: SharedString::from(&r.speed_text),
                speed_kind: r.speed_kind,
                status: SharedString::from(&r.status_text),
                status_kind: r.status_kind,
                is_active: r.is_active,
            })
            .collect();
        (rows, s.candidate_summary(), s.selected_row)
    };
    ui.set_rows_model(ModelRc::from(Rc::new(VecModel::from(rows))));
    ui.set_cand_summary(SharedString::from(summary));
    ui.set_selected_row(sel);
}

fn sync_engines_to_ui(ui: &MainWindow, state: &Arc<Mutex<AppState>>) {
    let (
        badge_txt,
        badge_tone,
        hosts_on,
        hosts_cnt,
        hosts_ro,
        git_on,
        git_txt,
        git_tuning_on,
        proxy_txt,
        git_proxy_on,
        countdown,
        dl_mirrors,
    ) = {
        let s = state.lock().unwrap();
        let (bt, tone) = if s.hosts_enabled {
            ("Hosts 加速中".to_string(), 1)
        } else if s.degraded_git_only || s.git_mirror.enabled {
            ("镜像加速中".to_string(), 2)
        } else {
            ("未启用".to_string(), 0)
        };
        let git_txt = if !s.git_mirror.git_installed {
            "未安装 Git".to_string()
        } else if s.git_mirror.enabled {
            s.git_mirror
                .mirror
                .trim_start_matches("https://")
                .trim_end_matches('/')
                .to_string()
        } else {
            "未启用".to_string()
        };
        let mut dl_rows = Vec::new();
        for pref in s.config.all_mirrors() {
            if let Some(p) = s.download_mirrors.iter().find(|m| m.prefix == pref) {
                dl_rows.push(MirrorRow {
                    prefix: SharedString::from(&p.prefix),
                    status: SharedString::from(if p.ok {
                        format!("{}ms", p.latency_ms)
                    } else {
                        "超时".to_string()
                    }),
                    ok: p.ok,
                });
            } else {
                dl_rows.push(MirrorRow {
                    prefix: SharedString::from(&pref),
                    status: SharedString::from(""),
                    ok: true,
                });
            }
        }
        (
            bt,
            tone,
            s.hosts_enabled,
            s.hosts_count as i32,
            s.hosts_readonly,
            s.git_mirror.enabled,
            git_txt,
            s.git_tuning_enabled,
            s.proxy_info.describe(),
            s.git_proxy_enabled,
            s.countdown_text(),
            dl_rows,
        )
    };

    ui.set_hosts_badge_text(SharedString::from(&badge_txt));
    ui.set_hosts_badge_tone(badge_tone);
    ui.set_hosts_enabled(hosts_on);
    ui.set_hosts_count(hosts_cnt);
    ui.set_hosts_readonly(hosts_ro);
    ui.set_git_mirror_on(git_on);
    ui.set_git_mirror_text(SharedString::from(git_txt));
    ui.set_git_tuning_on(git_tuning_on);
    ui.set_proxy_text(SharedString::from(&proxy_txt));
    ui.set_conn_proxy(SharedString::from(&proxy_txt));
    ui.set_git_proxy_on(git_proxy_on);
    ui.set_countdown_text(SharedString::from(countdown));
    ui.set_dl_mirrors_model(ModelRc::from(Rc::new(VecModel::from(dl_mirrors))));
    tray::update_tooltip(&format!("{} - {}", config::APP_TITLE, badge_txt));
}

fn sync_logs_if_changed(ui: &MainWindow, state: &Arc<Mutex<AppState>>, force: bool) {
    let cur_seq = logger::log_seq();
    let filter = {
        let mut s = state.lock().unwrap();
        if force || cur_seq != s.last_log_seq {
            s.last_log_seq = cur_seq;
            Some(s.log_filter)
        } else {
            None
        }
    };
    if let Some(f) = filter {
        ui.set_log_text(SharedString::from(logger::filtered_text(f)));
        if ui.get_log_auto_scroll() {
            ui.set_log_scroll_req(ui.get_log_scroll_req().wrapping_add(1));
        }
    }
}

/// 将连通性报告同步到概览卡片、诊断页与访问记录之外的状态数据。
fn sync_connectivity_to_ui(ui: &MainWindow, rep: &network::ConnectivityReport) {
    ui.set_conn_summary(SharedString::from(&rep.summary));
    ui.set_conn_level(rep.level);
    ui.set_conn_github(SharedString::from(&rep.github_detail));
    ui.set_conn_raw(SharedString::from(&rep.raw_detail));
    ui.set_conn_overall(SharedString::from(&rep.overall));
    ui.set_conn_proxy(SharedString::from(&rep.proxy_detail));
    ui.set_conn_time(SharedString::from(&rep.tested_at));
    let rows: Vec<ConnLink> = rep
        .links
        .iter()
        .map(|l| ConnLink {
            domain: SharedString::from(&l.domain),
            detail: SharedString::from(&l.detail),
            ok: l.ok,
        })
        .collect();
    ui.set_conn_links(ModelRc::new(VecModel::from(rows)));
}

fn set_visit_rows(ui: &MainWindow, entries: &[visit_history::VisitEntry]) {
    let rows: Vec<VisitRow> = entries
        .iter()
        .map(|e| VisitRow {
            time: SharedString::from(&e.time),
            browser: SharedString::from(&e.browser),
            title: SharedString::from(&e.title),
            url: SharedString::from(&e.url),
            visits: SharedString::from(e.visits.to_string()),
        })
        .collect();
    ui.set_visit_rows(ModelRc::new(VecModel::from(rows)));
}

fn sync_settings_to_ui(ui: &MainWindow, cfg: &AppConfig) {
    ui.set_cfg_auto_update(cfg.auto_update_on_enable);
    ui.set_cfg_auto_check_update(cfg.auto_check_update_on_start);
    ui.set_cfg_update_interval_str(SharedString::from(
        cfg.update_check_interval_hours.to_string(),
    ));
    ui.set_cfg_doh_enabled(cfg.doh_discovery_enabled);
    ui.set_cfg_strict_tls(cfg.strict_tls_verify);
    ui.set_cfg_tls_fallback(cfg.tls_failure_fallback);
    ui.set_cfg_probe_https(cfg.selection_probe_https);
    ui.set_cfg_keep_on_exit(cfg.keep_accel_on_exit);
    ui.set_cfg_min_to_tray(cfg.minimize_to_tray);
    ui.set_cfg_auto_fallback_git(cfg.auto_fallback_git_mirror);
    ui.set_cfg_startup(cfg.startup_enabled);
    ui.set_cfg_service(cfg.service_enabled);
    ui.set_cfg_link_watch(cfg.link_watch_enabled);
    ui.set_cfg_link_interval_str(SharedString::from(cfg.link_watch_interval_ms.to_string()));
    ui.set_cfg_link_timeout_str(SharedString::from(cfg.link_watch_timeout_ms.to_string()));
    ui.set_cfg_timeout_str(SharedString::from(format!("{:.1}", cfg.test_timeout_secs)));
    ui.set_cfg_interval_str(SharedString::from(cfg.refresh_interval_hours.to_string()));
    ui.set_cfg_custom_mirrors(SharedString::from(cfg.custom_mirrors.join(" ")));
    ui.set_cfg_proxy_enabled(cfg.proxy_enabled);
    ui.set_cfg_proxy_port_str(SharedString::from(cfg.proxy_port.to_string()));
    ui.set_cfg_proxy_upstream(match cfg.proxy_upstream.as_str() {
        "system" => 1,
        "custom" => 2,
        _ => 0,
    });
    ui.set_cfg_proxy_custom_url(SharedString::from(&cfg.proxy_custom_url));
    ui.set_cfg_proxy_apply_pac(cfg.proxy_apply_pac);
    ui.set_cfg_proxy_sni_fragment(cfg.proxy_sni_fragment);
    ui.set_cfg_enable_dual_engine(cfg.enable_dual_engine);
    ui.set_cfg_proxy_timeout_str(SharedString::from(cfg.proxy_connect_timeout_ms.to_string()));
    ui.set_cfg_proxy_retries_str(SharedString::from(cfg.proxy_retry_count.to_string()));
    ui.set_cfg_proxy_log_limit_str(SharedString::from(cfg.proxy_log_limit.to_string()));
    ui.set_cfg_api_connect_timeout_str(SharedString::from(
        cfg.api_connect_timeout_secs.to_string(),
    ));
    ui.set_cfg_api_read_timeout_str(SharedString::from(cfg.api_read_timeout_secs.to_string()));
    ui.set_cfg_api_retries_str(SharedString::from(cfg.api_max_retries.to_string()));
    ui.set_cfg_error(SharedString::from(""));
}

/// 把当前节点表的优选 IP（合并内置官方高可用兜底，并剔除已明确失败节点）按域名分组成内置代理线路。
fn build_proxy_route(state: &Arc<Mutex<AppState>>) -> local_proxy::RouteConfig {
    let (cfg, pairs, active, probes, speeds) = {
        let s = state.lock().unwrap();
        (
            s.config.clone(),
            s.raw_pairs.clone(),
            s.active_hosts_pairs.clone(),
            s.probe_cache.clone(),
            s.speed_cache.clone(),
        )
    };

    let all_pairs = hosts::with_builtin_fallbacks(&pairs);
    let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
    for (ip, domain) in all_pairs {
        if !gh_domains::is_github_host(&domain) {
            continue;
        }
        // 剔除在最近一次测速中明确失败的 IP（未测过或测速通过的保留）
        if let Some(p) = probes.get(&ip) {
            if p.latency_ms.is_none() {
                continue;
            }
        }
        grouped
            .entry(domain.to_ascii_lowercase())
            .or_default()
            .push(ip);
    }

    let mut ip_map = HashMap::with_capacity(grouped.len());
    for (domain, mut ips) in grouped {
        ips.sort_by(|a, b| {
            let active_a = active.contains(&(a.clone(), domain.clone()));
            let active_b = active.contains(&(b.clone(), domain.clone()));
            let speed_a = speeds
                .get(&(a.clone(), domain.clone()))
                .and_then(|r| r.speed_kbps)
                .unwrap_or(-1.0);
            let speed_b = speeds
                .get(&(b.clone(), domain.clone()))
                .and_then(|r| r.speed_kbps)
                .unwrap_or(-1.0);
            let lat_a = probes.get(a).and_then(|p| p.latency_ms).unwrap_or(u32::MAX);
            let lat_b = probes.get(b).and_then(|p| p.latency_ms).unwrap_or(u32::MAX);
            active_b
                .cmp(&active_a)
                .then(speed_b.total_cmp(&speed_a))
                .then(lat_a.cmp(&lat_b))
        });
        ips.dedup();
        ips.truncate(10);
        if !ips.is_empty() {
            ip_map.insert(domain, ips);
        }
    }

    local_proxy::RouteConfig {
        mode: local_proxy::UpstreamMode::from_str(&cfg.proxy_upstream),
        custom_url: cfg.proxy_custom_url.clone(),
        connect_timeout: Duration::from_millis(cfg.proxy_connect_timeout_ms as u64),
        retries: cfg.proxy_retry_count,
        ip_map,
        system_proxy: None,
        listen_port: 0,
        sni_fragment: cfg.proxy_sni_fragment,
        pac_fallback: wininet::read_pac_fallback_from_backup_or_system(),
    }
}

fn format_byte_count(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / 1024.0 / 1024.0)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn state_proxy_status_refresh(state: &Arc<Mutex<AppState>>) {
    let mut s = state.lock().unwrap();
    if !s.proxy_running {
        s.proxy_status_text = format!("未启用（系统代理：{}）", wininet::describe_system_proxy());
    }
}

fn sync_proxy_to_ui(ui: &MainWindow, state: &Arc<Mutex<AppState>>) {
    let (rows, running, status, timeout_count, rate_limit_count, auto_scroll, log_view, scroll_req) = {
        let s = state.lock().unwrap();
        let rows: Vec<ProxyLogRow> = s
            .proxy_logs
            .iter()
            .enumerate()
            .map(|(idx, e)| ProxyLogRow {
                idx: idx as i32,
                time: SharedString::from(&e.time),
                app: SharedString::from(&e.app),
                method: SharedString::from(&e.method),
                host: SharedString::from(&e.host),
                url: SharedString::from(&e.url),
                route: SharedString::from(&e.route),
                status: SharedString::from(&e.status),
                status_kind: e.status_kind,
                latency: SharedString::from(format!("{} ms", e.latency_ms)),
                speed: SharedString::from(&e.speed_text),
                result: SharedString::from(&e.result),
                api_kind: e.api_kind,
            })
            .collect();
        (
            rows,
            s.proxy_running,
            s.proxy_status_text.clone(),
            s.api_timeout_count,
            s.api_rate_limit_count,
            s.proxy_auto_scroll,
            s.proxy_log_view,
            s.proxy_logs.len() as i32,
        )
    };
    ui.set_proxy_log_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    ui.set_proxy_running(running);
    ui.set_proxy_status(SharedString::from(status));
    ui.set_proxy_api_timeout(timeout_count as i32);
    ui.set_proxy_api_limited(rate_limit_count as i32);
    ui.set_proxy_auto_scroll(auto_scroll);
    ui.set_proxy_log_view(log_view);
    if auto_scroll && log_view == 1 {
        ui.set_proxy_scroll_req(scroll_req);
    }
}

fn apply_proxy_runtime(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    tx: &Sender<ServiceEvent>,
    enable: bool,
) -> Result<(), String> {
    let cfg = { state.lock().unwrap().config.clone() };
    if enable {
        let route = build_proxy_route(state);
        let desired_port = cfg.proxy_port;
        if local_proxy::global_port() != Some(desired_port) {
            local_proxy::stop_global();
        }
        if !local_proxy::is_running() {
            let handle = local_proxy::ProxyHandle::start(desired_port, tx.clone(), route)
                .map_err(|e| format!("启动本地加速代理失败：{e}"))?;
            logger::info(format!("本地加速代理监听 127.0.0.1:{}", handle.port()));
            local_proxy::install_global(handle);
        } else {
            local_proxy::update_global_route(route);
        }
        let port = local_proxy::global_port().ok_or_else(|| "本地加速代理未运行".to_string())?;
        if cfg.proxy_apply_pac {
            match wininet::apply_pac(port) {
                Ok((_url, fallback)) => {
                    let mut updated_route = build_proxy_route(state);
                    updated_route.pac_fallback = fallback;
                    local_proxy::update_global_route(updated_route);
                }
                Err(e) => {
                    local_proxy::stop_global();
                    return Err(e);
                }
            }
        } else if wininet::is_our_pac_active() || wininet::backup_exists() {
            // 用户关闭“自动应用 PAC”时，必须把之前写入的系统设置还原干净。
            wininet::restore().map_err(|e| format!("还原系统代理失败：{e}"))?;
        }
        {
            let mut s = state.lock().unwrap();
            s.proxy_running = true;
            s.proxy_status_text = format!(
                "运行中 · 127.0.0.1:{port} · {} · {}",
                if cfg.proxy_apply_pac {
                    "HTTP PAC 已应用"
                } else {
                    "PAC 未启用"
                },
                if cfg.proxy_sni_fragment {
                    "抗 SNI 分片"
                } else {
                    "直连透传"
                }
            );
        }
    } else {
        local_proxy::stop_global();
        wininet::restore().map_err(|e| format!("还原系统代理失败：{e}"))?;
        {
            let mut s = state.lock().unwrap();
            s.proxy_running = false;
            s.proxy_status_text =
                format!("未启用（系统代理：{}）", wininet::describe_system_proxy());
        }
    }

    let new_cfg = {
        let mut s = state.lock().unwrap();
        s.config.proxy_enabled = enable;
        s.config.clone()
    };
    if let Err(e) = config::save_config(&new_cfg) {
        logger::warn(format!("保存代理开关失败：{e}"));
    }
    sync_proxy_to_ui(ui, state);
    Ok(())
}

fn try_begin_op(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    cancel: &Arc<AtomicBool>,
    initial_text: &str,
) -> Option<AppConfig> {
    let cfg = {
        let mut s = state.lock().unwrap();
        if s.op_running {
            return None;
        }
        s.op_running = true;
        s.config.clone()
    };
    cancel.store(false, Ordering::Release);
    ui.set_busy(true);
    ui.set_progress_text(SharedString::from(initial_text));
    ui.set_progress_ratio(0.0);
    ui.set_status_is_error(false);
    ui.set_status_bar_text(SharedString::from(initial_text));
    Some(cfg)
}

fn update_progress_text(done: u64, total: u64) -> String {
    let mb = done as f64 / 1024.0 / 1024.0;
    if total > 0 {
        let pct = (done as f64 / total as f64 * 100.0).clamp(0.0, 100.0);
        format!(
            "正在下载更新… {pct:.0}%（{mb:.1}/{:.1} MB）",
            total as f64 / 1024.0 / 1024.0
        )
    } else {
        format!("正在下载更新… {mb:.1} MB")
    }
}

fn spawn_update_check(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    tx: &Sender<ServiceEvent>,
    manual: bool,
) {
    let cfg = {
        let mut s = state.lock().unwrap();
        if s.update_checking || s.update_downloading {
            if manual {
                ui.set_status_is_error(false);
                ui.set_status_bar_text(SharedString::from("正在检查或下载更新，请稍候…"));
            }
            return;
        }
        s.update_checking = true;
        s.config.clone()
    };
    if manual {
        ui.set_status_is_error(false);
        ui.set_status_bar_text(SharedString::from("正在检查 GitHub 最新版本…"));
    }
    let tx = tx.clone();
    std::thread::spawn(move || {
        let installed = config::is_installed_runtime();
        let result = update::check_latest(&cfg, installed);
        let _ = tx.send(ServiceEvent::UpdateCheckDone { manual, result });
    });
}

fn spawn_update_download(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    tx: &Sender<ServiceEvent>,
    info: update::UpdateInfo,
) {
    let cfg = {
        let mut s = state.lock().unwrap();
        if s.update_downloading {
            return;
        }
        s.update_downloading = true;
        // 形态与下载任务绑定：后续检查结果变化也不会改变替换方式。
        s.pending_update_kind = Some(info.kind);
        s.config.clone()
    };
    ui.set_update_busy(true);
    ui.set_update_error(false);
    ui.set_update_status(SharedString::from(format!(
        "正在下载{}…",
        info.kind.label()
    )));
    let tx_progress = tx.clone();
    let tx_done = tx.clone();
    std::thread::spawn(move || {
        let result = update::download_asset(&info, &cfg, |done, total| {
            let _ = tx_progress.send(ServiceEvent::UpdateProgress { done, total });
        });
        let _ = tx_done.send(ServiceEvent::UpdateDownloadDone { result });
    });
}

fn spawn_auto_probe(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    tx: &Sender<ServiceEvent>,
    cancel: &Arc<AtomicBool>,
) {
    let cfg = {
        let mut s = state.lock().unwrap();
        if s.op_running || s.auto_probe_running {
            return;
        }
        // 同一分钟内重复打开界面不重复发起全量测速，避免窗口切换造成网络风暴。
        if s.last_auto_probe_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
        {
            return;
        }
        s.auto_probe_running = true;
        s.last_auto_probe_at = Some(Instant::now());
        s.config.clone()
    };
    // 自动任务使用独立一轮取消令牌，避免上一次手动取消残留导致刚启动就中止。
    cancel.store(false, Ordering::Release);
    ui.set_status_is_error(false);
    ui.set_status_bar_text(SharedString::from("正在实测五条链路并刷新 IP 列表…"));
    let tx = tx.clone();
    let cancel = cancel.clone();
    let state = state.clone();
    std::thread::spawn(move || {
        // 1) 先跑五条核心链路，概览页优先出现实时结果。
        service::run_connectivity(&tx, &cfg);
        if cancel.load(Ordering::Acquire) {
            state.lock().unwrap().auto_probe_running = false;
            return;
        }

        // 2) 多源更新候选列表（失败时继续使用本地缓存）。
        if let Err(e) = service::run_update_online(&tx, &cfg, true) {
            logger::warn(format!("启动自动更新节点列表失败，使用本地缓存：{e}"));
        }
        if cancel.load(Ordering::Acquire) {
            state.lock().unwrap().auto_probe_running = false;
            return;
        }

        // 3) 对候选做延迟 + 真实下载测速，填充节点表与概览的实时数据。
        let targets = hosts::load_candidate_pairs().unwrap_or_default();
        if !targets.is_empty() && !state.lock().unwrap().op_running {
            service::run_test_all_parallel(&tx, targets, cfg.test_timeout_secs, &cancel);
        }
        state.lock().unwrap().auto_probe_running = false;
    });
}

fn request_uac_or_run(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    action_name: &str,
    allow_degrade: bool,
    desc: &str,
) -> bool {
    if state.lock().unwrap().is_admin {
        return true;
    }
    state.lock().unwrap().pending_elevate_action = action_name.to_string();
    ui.set_elevate_title(SharedString::from("需要管理员权限"));
    ui.set_elevate_desc(SharedString::from(desc));
    ui.set_elevate_allow_degrade(allow_degrade);
    ui.set_elevate_visible(true);
    false
}

fn dispatch_enable(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    tx: &Sender<ServiceEvent>,
    cancel: &Arc<AtomicBool>,
    silent: bool,
) {
    if !silent
        && !request_uac_or_run(
            ui,
            state,
            "enable",
            true,
            "修改系统 hosts 需要管理员权限；也可免提权直接启用「本地抗 SNI 代理 + Git 镜像」加速网页与 Git。",
        )
    {
        return;
    }
    let Some(cfg) = try_begin_op(ui, state, cancel, "正在启动一键加速…") else {
        return;
    };
    ui.set_accel_running(true);
    ui.set_bolt_flash(true);
    let tx = tx.clone();
    let cancel = cancel.clone();
    std::thread::spawn(move || {
        service::run_enable_accel(&tx, &cfg, &cancel, silent);
        // 手动重新优选/一键加速完成后，自动对新的 hosts 链路做一次端到端测速并刷新实测状态。
        if !cancel.load(Ordering::Acquire) {
            let report = network::run_connectivity_test();
            let _ = tx.send(ServiceEvent::ConnectivityDone(report));
        }
    });
}

fn dispatch_disable_or_restore(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    tx: &Sender<ServiceEvent>,
    cancel: &Arc<AtomicBool>,
    action: &str,
) {
    // 若仅停用免提权的本地代理/Git 镜像且未写入 hosts，无需弹出 UAC 即可干净还原！
    let need_hosts_admin = action != "disable" || hosts::count_accel_entries() > 0;
    if need_hosts_admin
        && !request_uac_or_run(ui, state, action, false, "还原系统 hosts 需要管理员权限。")
    {
        return;
    }
    let Some(mut cfg) = try_begin_op(
        ui,
        state,
        cancel,
        if need_hosts_admin {
            "正在还原原始 hosts 与代理设置…"
        } else {
            "正在停用本地抗 SNI 代理并还原系统代理…"
        },
    ) else {
        return;
    };
    // 停用后不得在下次启动自动恢复本地代理或后台守护服务。
    cfg.proxy_enabled = false;
    cfg.service_enabled = false;
    {
        let mut s = state.lock().unwrap();
        s.config.proxy_enabled = false;
        s.config.service_enabled = false;
        s.proxy_running = false;
    }
    let _ = config::save_config(&cfg);
    ui.set_cfg_proxy_enabled(false);
    let tx = tx.clone();
    std::thread::spawn(move || {
        // “停用加速”还原本程序做过的所有系统改动：
        // hosts、Git 镜像/代理/传输调优、GitHub-only PAC、系统代理与本地代理，
        // 由 run_disable_or_restore 统一执行；先停后台服务与实时链路守护。
        link_watch::stop();
        if need_hosts_admin {
            let _ = win32::service::uninstall();
            service::run_disable_or_restore(&tx, &cfg);
        } else {
            let mut notes = Vec::new();
            if local_proxy::stop_global() {
                notes.push("本地抗 SNI 代理已停止".to_string());
            }
            if let Ok(m) = wininet::restore() {
                if !m.contains("无需还原") {
                    notes.push(m);
                }
            }
            if let Ok(m) = git_accel::disable(&cfg) {
                if !m.contains("未启用") {
                    notes.push(m);
                }
            }
            let summary = if notes.is_empty() {
                "加速已停用，系统代理与 Git 配置已恢复".to_string()
            } else {
                format!("加速已停用（{}）", notes.join("；"))
            };
            logger::info(&summary);
            let _ = tx.send(ServiceEvent::EngineStatusRefresh {
                hosts_enabled: false,
                hosts_count: 0,
                hosts_readonly: hosts::hosts_is_readonly(),
                degraded_git_only: false,
                git_mirror: git_accel::status(&cfg),
                git_tuning_enabled: git_accel::git_tuning_is_enabled(),
                proxy_info: proxy::detect_and_verify(),
                git_proxy_enabled: proxy::git_proxy_is_enabled(),
            });
            let _ = tx.send(ServiceEvent::OpFinished {
                ok: true,
                degraded: false,
                message: summary,
                toast: true,
            });
        }
    });
}

fn dispatch_cleanup_temps(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    tx: &Sender<ServiceEvent>,
    cancel: &Arc<AtomicBool>,
) {
    if !request_uac_or_run(
        ui,
        state,
        "clean",
        false,
        "清理系统目录 hosts.*.tmp 残留需要管理员权限。",
    ) {
        return;
    }
    let Some(cfg) = try_begin_op(ui, state, cancel, "正在清理残留临时文件…") else {
        return;
    };
    let tx = tx.clone();
    std::thread::spawn(move || service::run_cleanup_temps(&tx, &cfg));
}

fn handle_file_drop(ui: &MainWindow, state: &Arc<Mutex<AppState>>, path: PathBuf) {
    if !path.is_file() {
        return;
    }
    match std::fs::read_to_string(&path) {
        Ok(content) => {
            let parsed = hosts::parse_pairs(&content);
            let (allowed, rejected) = hosts::filter_allowed_entries(&parsed);
            if allowed.is_empty() {
                let msg = format!("拖入文件无合法 GitHub 公网节点（已过滤 {rejected} 条）");
                logger::warn(&msg);
                ui.set_status_is_error(true);
                ui.set_status_bar_text(SharedString::from(msg));
                return;
            }
            match hosts::merge_remote_into_local(&allowed, false) {
                Ok((added, total)) => {
                    if let Ok(pairs) = hosts::load_candidate_pairs() {
                        let mut s = state.lock().unwrap();
                        s.raw_pairs = pairs;
                        s.rebuild_visible_rows();
                    }
                    sync_table_to_ui(ui, state);
                    let msg = format!("已导入：新增 {added} 条（共 {total} 条）");
                    logger::info(&msg);
                    ui.set_status_is_error(false);
                    ui.set_status_bar_text(SharedString::from(msg));
                }
                Err(e) => {
                    logger::error(format!("合并拖入文件失败：{e}"));
                    ui.set_status_is_error(true);
                    ui.set_status_bar_text(SharedString::from(format!("导入失败：{e}")));
                }
            }
        }
        Err(e) => {
            logger::error(format!("读取拖入文件失败：{e}"));
            ui.set_status_is_error(true);
            ui.set_status_bar_text(SharedString::from(format!("读取失败：{e}")));
        }
    }
}

/// 根据“永久不再提示”配置决定是直接退出还是先展示点星弹窗。
/// 返回 true 表示已开始退出流程；false 表示弹窗已展示、窗口应保持。
fn request_clean_exit(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    single_guard: &Arc<Mutex<Option<SingleInstanceGuard>>>,
) -> bool {
    let disabled = state.lock().unwrap().config.star_prompt_disabled;
    if disabled {
        perform_clean_exit(state, single_guard);
        true
    } else {
        winpos::show_main_window();
        ui.set_star_visible(true);
        false
    }
}

/// 启动更新安装器并退出当前进程。
fn launch_update_and_exit(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    single_guard: &Arc<Mutex<Option<SingleInstanceGuard>>>,
    downloaded: &std::path::Path,
    kind: update::UpdateKind,
    keep_old: bool,
) {
    let service_running = win32::service::is_running();

    // 便携版替换的是服务正在运行的同一个 exe：必须先停服并等待文件释放。
    // 安装版由 MSI 的 ServiceControl 停服，无需在这里处理。
    if kind.is_portable() && service_running {
        ui.set_update_status(SharedString::from(
            "正在停止 GithubJS 守护服务并释放程序文件…",
        ));
        if let Err(e) = win32::service::stop_and_wait() {
            ui.set_update_busy(false);
            ui.set_update_error(true);
            ui.set_update_status(SharedString::from(format!("停止守护服务失败：{e}")));
            logger::error(format!("更新前停止守护服务失败：{e}"));
            return;
        }
        logger::info("更新前已停止 GithubJS 守护服务");
    }

    match update::launch_installer(downloaded, kind, keep_old, service_running) {
        Ok(()) => {
            logger::info(format!(
                "更新包已就绪（{}，保留旧版本={keep_old}），程序即将退出并完成替换",
                kind.label()
            ));
            ui.set_update_busy(false);
            ui.set_update_error(false);
            ui.set_update_status(SharedString::from(if kind.is_portable() {
                "正在退出并替换单文件版本…"
            } else {
                "正在退出并启动安装程序…"
            }));
            let state_exit = state.clone();
            let guard_exit = single_guard.clone();
            let restart = slint::Timer::default();
            restart.start(
                slint::TimerMode::SingleShot,
                Duration::from_millis(500),
                move || {
                    perform_clean_exit(&state_exit, &guard_exit);
                },
            );
            std::mem::forget(restart);
        }
        Err(e) => {
            if kind.is_portable() && service_running {
                if let Err(restart_err) = win32::service::start() {
                    logger::warn(format!("更新启动失败后恢复守护服务失败：{restart_err}"));
                }
            }
            ui.set_update_busy(false);
            ui.set_update_error(true);
            ui.set_update_status(SharedString::from(format!("启动安装失败：{e}")));
            logger::error(format!("启动更新脚本失败：{e}"));
        }
    }
}

fn perform_clean_exit(
    state: &Arc<Mutex<AppState>>,
    single_guard: &Arc<Mutex<Option<SingleInstanceGuard>>>,
) {
    let (keep_on_exit, hosts_on, is_adm, cfg) = {
        let s = state.lock().unwrap();
        (
            s.config.keep_accel_on_exit,
            s.hosts_enabled,
            s.is_admin,
            s.config.clone(),
        )
    };
    let _ = config::save_config(&cfg);
    link_watch::stop();
    let _ = local_proxy::stop_global();
    if let Err(e) = wininet::restore() {
        logger::warn(format!("退出时还原系统代理/PAC 失败：{e}"));
    }
    if !keep_on_exit && hosts_on && is_adm {
        logger::info("按设置退出前自动还原系统 hosts");
        let _ = hosts::restore_from_backup();
    } else if hosts_on {
        logger::info("退出时保留已写入的 hosts 加速生效");
    }
    tray::stop();
    if let Ok(mut g) = single_guard.lock() {
        *g = None;
    }
    logger::info("===== JSgithub 退出 =====");
    let _ = slint::quit_event_loop();
}

fn refresh_service_status(ui: &MainWindow) -> win32::service::ServiceState {
    let st = win32::service::status();
    ui.set_service_status(SharedString::from(st.label()));
    st
}

fn set_service_flag(state: &Arc<Mutex<AppState>>, enabled: bool) -> Result<(), String> {
    let cfg = {
        let mut s = state.lock().unwrap();
        s.config.service_enabled = enabled;
        s.config.clone()
    };
    config::save_config(&cfg)
}

fn apply_startup_setting(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    enabled: bool,
) -> Result<(), String> {
    match win32::startup::set_enabled(enabled) {
        Ok(()) => {
            let cfg = {
                let mut s = state.lock().unwrap();
                s.config.startup_enabled = enabled;
                s.config.clone()
            };
            config::save_config(&cfg)?;
            ui.set_cfg_startup(enabled);
            ui.set_status_is_error(false);
            ui.set_status_bar_text(SharedString::from(if enabled {
                "已开启开机启动（当前用户）"
            } else {
                "已关闭开机启动并删除启动项"
            }));
            Ok(())
        }
        Err(e) => {
            ui.set_cfg_startup(!enabled);
            ui.set_status_is_error(true);
            ui.set_status_bar_text(SharedString::from(format!("开机启动设置失败：{e}")));
            Err(e)
        }
    }
}

fn apply_service_setting(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    enabled: bool,
) -> Result<(), String> {
    ui.set_service_busy(true);
    ui.set_status_is_error(false);
    ui.set_status_bar_text(SharedString::from(if enabled {
        "正在安装并启动 GithubJS 守护服务…"
    } else {
        "正在停止并删除 GithubJS 守护服务…"
    }));

    let result = if enabled {
        let prep = set_service_flag(state, true);
        if let Err(e) = prep {
            ui.set_service_busy(false);
            return Err(e);
        }
        let installed = win32::service::install(&config::config_path(), &hosts::candidate_path());
        if installed.is_err() {
            let _ = set_service_flag(state, false);
        }
        installed
    } else {
        let removed = win32::service::uninstall();
        if removed.is_ok() {
            let _ = set_service_flag(state, false);
            for path in [
                config::service_log_path(),
                config::service_status_path(),
                config::log_dir().join("service_boot_error.log"),
            ] {
                let _ = fileio::force_remove_file(&path);
            }
        }
        removed
    };

    ui.set_service_busy(false);
    let st = refresh_service_status(ui);
    ui.set_cfg_service(st.is_running());
    match result {
        Ok(msg) => {
            logger::info(&msg);
            ui.set_status_is_error(false);
            ui.set_status_bar_text(SharedString::from(msg));
            Ok(())
        }
        Err(e) => {
            logger::error(&e);
            ui.set_status_is_error(true);
            ui.set_status_bar_text(SharedString::from(format!("服务操作失败：{e}")));
            Err(e)
        }
    }
}

fn run_uninstall_cleanup() -> Vec<String> {
    let mut notes = Vec::new();
    if let Err(e) = win32::startup::set_enabled(false) {
        notes.push(format!("启动项：{e}"));
    }
    match win32::service::uninstall() {
        Ok(msg) => notes.push(msg),
        Err(e) => notes.push(format!("服务：{e}")),
    }
    let cfg = config::load_config();
    if admin::is_admin() && hosts::restore_from_backup().is_ok() {
        notes.push("hosts 已还原".to_string());
        let _ = fileio::force_remove_file(std::path::Path::new(hosts::BACKUP_PATH));
    }
    match wininet::restore() {
        Ok(msg) => notes.push(msg),
        Err(e) => notes.push(format!("系统代理/PAC：{e}")),
    }
    if git_accel::find_git().is_some() {
        let _ = git_accel::disable(&cfg);
        if proxy::git_proxy_is_enabled() {
            let _ = proxy::toggle_git_proxy();
        }
        if git_accel::git_tuning_is_enabled() {
            let _ = git_accel::toggle_git_tuning();
        }
        notes.push("Git 配置已还原".to_string());
    }

    let _ = local_proxy::stop_global();
    link_watch::stop();
    let mut roots: Vec<PathBuf> = vec![config::data_dir(), config::program_data_dir()];
    if let Some(dir) = config::legacy_local_data_dir() {
        roots.push(dir);
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("JSgithub"));
    }
    if let Ok(roaming) = std::env::var("APPDATA") {
        roots.push(PathBuf::from(roaming).join("JSgithub"));
    }
    roots.sort();
    roots.dedup();
    for dir in &roots {
        if dir.is_dir() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
    // 旧便携版把数据放在 exe 同目录，只删除本程序已知文件，避免动到用户其他文件。
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in [
                "config.json",
                "config.json.broken",
                "github_hosts.txt",
                "app.log",
                "service.log",
                "service_status.json",
                "service_boot_error.log",
                "git_mirror_backup.json",
                "git_tuning_backup.json",
                "git_proxy_backup.json",
                "visit_history.json",
                "wininet_backup.json",
                "jsgithub_proxy.pac",
            ] {
                let _ = fileio::force_remove_file(&dir.join(name));
            }
        }
    }
    notes.push("程序数据、日志、备份与系统改动已全部清理".to_string());
    notes
}

/// 由 SYSTEM 执行的跨用户清理：只删数据目录，不动任何用户注册表。
fn run_uninstall_sweep() -> Vec<String> {
    let mut roots: Vec<PathBuf> = vec![config::program_data_dir()];
    let users_root = std::env::var("SystemDrive")
        .map(|d| PathBuf::from(format!("{d}\\Users")))
        .unwrap_or_else(|_| PathBuf::from(r"C:\Users"));
    if let Ok(entries) = std::fs::read_dir(&users_root) {
        for entry in entries.flatten() {
            let profile = entry.path();
            if !profile.is_dir() {
                continue;
            }
            for rel in [
                r"AppData\Local\JSgithub",
                r"AppData\Roaming\JSgithub",
                r"AppData\Local\LanQiao\JSgithub",
            ] {
                roots.push(profile.join(rel));
            }
        }
    }
    roots.sort();
    roots.dedup();
    let mut removed = 0usize;
    for dir in &roots {
        if dir.is_dir() && std::fs::remove_dir_all(dir).is_ok() {
            removed += 1;
        }
    }
    vec![format!(
        "跨用户数据清理完成：移除 {removed} 个数据目录（原 ProgramData/AppData）"
    )]
}

fn main() {
    let cli = parse_cli_args();
    let _ = cli.no_gui;

    if cli.service {
        let cfg_path = cli.config.unwrap_or_else(config::config_path);
        let cand_path = cli.candidates.unwrap_or_else(hosts::candidate_path);
        if let Err(e) = core::service_runtime::run(cfg_path, cand_path) {
            let data = config::data_dir();
            let _ = std::fs::create_dir_all(&data);
            let _ = std::fs::write(data.join("service_boot_error.log"), e);
        }
        return;
    }

    if cli.action.as_deref() == Some("uninstall-cleanup") {
        let notes = run_uninstall_cleanup();
        let _ = std::fs::write(
            std::env::temp_dir().join("JSgithub-uninstall.log"),
            notes.join("\r\n"),
        );
        return;
    }

    if cli.action.as_deref() == Some("uninstall-sweep") {
        let notes = run_uninstall_sweep();
        let _ = std::fs::write(
            std::env::temp_dir().join("JSgithub-uninstall-sweep.log"),
            notes.join("\r\n"),
        );
        return;
    }

    let Some(guard) = SingleInstanceGuard::acquire(cli.elevated) else {
        admin::activate_existing_window(config::APP_TITLE);
        return;
    };
    let single_guard = Arc::new(Mutex::new(Some(guard)));

    let cfg = config::load_config();
    logger::init(config::log_file_path(), cfg.debug_logging);
    let is_adm = admin::is_admin();
    logger::info(format!(
        "===== {} v{} 启动（{}，Debug={}）=====",
        config::APP_TITLE,
        config::APP_VERSION,
        if is_adm { "管理员" } else { "普通权限" },
        logger::is_debug_enabled()
    ));

    let app_state = Arc::new(Mutex::new(AppState::new(cfg.clone(), is_adm)));
    let cancel_token = Arc::new(AtomicBool::new(false));
    let (svc_tx, svc_rx): (Sender<ServiceEvent>, Receiver<ServiceEvent>) = mpsc::channel();
    let (tray_tx, tray_rx): (Sender<TrayCommand>, Receiver<TrayCommand>) = mpsc::channel();

    if let Ok(pairs) = hosts::load_candidate_pairs() {
        let active = hosts::active_accel_pairs();
        let mut s = app_state.lock().unwrap();
        s.raw_pairs = pairs;
        s.active_hosts_pairs = active;
        s.rebuild_visible_rows();
    }

    let ui = MainWindow::new().expect("创建 MainWindow 失败");
    ui.set_win_title(SharedString::from(config::APP_TITLE));
    ui.set_app_version(SharedString::from(format_four_ver(config::APP_VERSION)));
    ui.set_is_admin(is_adm);
    ui.set_dl_mirror(SharedString::from(&cfg.preferred_mirror));
    ui.set_log_debug_on(cfg.debug_logging);
    ui.set_log_filter(app_state.lock().unwrap().log_filter);

    let init_mode = app_state.lock().unwrap().theme_mode;
    apply_theme(&ui, init_mode);
    sync_settings_to_ui(&ui, &cfg);
    sync_columns_to_ui(&ui, &app_state);
    sync_table_to_ui(&ui, &app_state);
    sync_logs_if_changed(&ui, &app_state, true);
    sync_proxy_to_ui(&ui, &app_state);

    // --- v1.3 本地加速代理：按配置恢复；未启用时清理上次异常退出遗留的 PAC ---
    if cfg.proxy_enabled {
        if let Err(e) = apply_proxy_runtime(&ui, &app_state, &svc_tx, true) {
            logger::warn(format!("启动 GitHub 加速代理失败：{e}"));
            ui.set_status_is_error(true);
            ui.set_status_bar_text(SharedString::from(format!("代理启动失败：{e}")));
        }
    } else if let Err(e) = wininet::restore() {
        logger::debug(format!("启动时清理系统代理/PAC：{e}"));
    } else {
        state_proxy_status_refresh(&app_state);
        sync_proxy_to_ui(&ui, &app_state);
    }

    // --- 系统集成状态校正：启动项指向当前 exe；管理员下确保服务与配置一致 ---
    let _ = win32::startup::reconcile(cfg.startup_enabled);
    if is_adm {
        if cfg.service_enabled {
            match win32::service::install(&config::config_path(), &hosts::candidate_path()) {
                Ok(msg) => logger::info(msg),
                Err(e) => logger::warn(format!("启动时校正 GithubJS 服务失败：{e}")),
            }
        } else if win32::service::is_installed() {
            match win32::service::uninstall() {
                Ok(msg) => logger::info(format!("配置为关闭，已清理残留服务：{msg}")),
                Err(e) => logger::warn(format!("清理残留 GithubJS 服务失败：{e}")),
            }
        }
    }
    let st = refresh_service_status(&ui);
    ui.set_cfg_service(st.is_running());
    ui.set_cfg_startup(win32::startup::is_enabled());

    if let Some((pw, ph, x, y)) =
        winpos::compute_startup_geometry(DEFAULT_LOGICAL_W, DEFAULT_LOGICAL_H)
    {
        ui.window().set_size(PhysicalSize::new(pw, ph));
        ui.window().set_position(PhysicalPosition::new(x, y));
    }

    tray::start(tray_tx, config::APP_TITLE.to_string());
    {
        let tx = svc_tx.clone();
        let cfg_init = cfg.clone();
        std::thread::spawn(move || {
            service::emit_engine_snapshot(&tx, &cfg_init, false);
        });
    }

    {
        let state = app_state.clone();
        let guard_ref = single_guard.clone();
        let ui_w = ui.as_weak();
        ui.window().on_close_requested(move || {
            let Some(ui) = ui_w.upgrade() else {
                return CloseRequestResponse::KeepWindowShown;
            };
            let min_to_tray = state.lock().unwrap().config.minimize_to_tray;
            if min_to_tray {
                winpos::hide_main_window();
                logger::info("主窗口已最小化至系统托盘");
                CloseRequestResponse::KeepWindowShown
            } else if request_clean_exit(&ui, &state, &guard_ref) {
                CloseRequestResponse::HideWindow
            } else {
                CloseRequestResponse::KeepWindowShown
            }
        });
    }

    // --- 主操作回调 ---
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_enable_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                dispatch_enable(&ui, &state, &tx, &cancel, false);
            }
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_disable_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                dispatch_disable_or_restore(&ui, &state, &tx, &cancel, "disable");
            }
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_force_restore_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                dispatch_disable_or_restore(&ui, &state, &tx, &cancel, "restore");
            }
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_update_list_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(cfg) = try_begin_op(&ui, &state, &cancel, "正在更新 IP 列表…") else {
                return;
            };
            let tx = tx.clone();
            std::thread::spawn(move || {
                if let Err(e) = service::run_update_online(&tx, &cfg, false) {
                    logger::error(&e);
                    let _ = tx.send(ServiceEvent::OpFinished {
                        ok: false,
                        degraded: false,
                        message: e,
                        toast: false,
                    });
                }
            });
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_connectivity_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(cfg) = try_begin_op(&ui, &state, &cancel, "正在实测连通性与真实网速…")
            else {
                return;
            };
            let tx = tx.clone();
            std::thread::spawn(move || service::run_connectivity(&tx, &cfg));
        });
    }
    // --- 管理员入口按钮 ---
    {
        let state = app_state.clone();
        let guard_ref = single_guard.clone();
        let ui_w = ui.as_weak();
        ui.on_admin_button_clicked(move || {
            if state.lock().unwrap().is_admin {
                return;
            }
            if let Ok(mut g) = guard_ref.lock() {
                *g = None;
            }
            match admin::relaunch_as_admin("admin") {
                Ok(()) => {
                    logger::info("已发起 UAC 提权重启（管理员入口）");
                    tray::stop();
                    let _ = slint::quit_event_loop();
                }
                Err(e) => {
                    if let Ok(mut g) = guard_ref.lock() {
                        *g = SingleInstanceGuard::acquire(false);
                    }
                    logger::warn(&e);
                    if let Some(ui) = ui_w.upgrade() {
                        ui.set_status_is_error(true);
                        ui.set_status_bar_text(SharedString::from(e));
                    }
                }
            }
        });
    }

    // --- 浏览器 GitHub 访问记录 ---
    {
        let ui_w = ui.as_weak();
        ui.on_visit_refresh_clicked(move || {
            let ui_w = ui_w.clone();
            std::thread::spawn(move || {
                let result = visit_history::refresh();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        set_visit_rows(&ui, &result.entries);
                        ui.set_visit_summary(SharedString::from(&result.summary));
                    }
                });
            });
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_visit_clear_clicked(move || {
            let _ = visit_history::clear();
            if let Some(ui) = ui_w.upgrade() {
                ui.set_visit_rows(ModelRc::new(VecModel::from(Vec::<VisitRow>::new())));
                ui.set_visit_summary(SharedString::from(
                    "已清空本机访问记录缓存（浏览器历史不受影响）",
                ));
            }
        });
    }
    {
        ui.on_visit_open_clicked(move |url| {
            let _ = admin::open_shell(&url);
        });
    }

    // --- 开机启动开关 ---
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_startup_toggle_clicked(move |enabled| {
            if let Some(ui) = ui_w.upgrade() {
                let _ = apply_startup_setting(&ui, &state, enabled);
            }
        });
    }

    // --- GithubJS 守护服务开关 ---
    {
        let state = app_state.clone();
        let guard_ref = single_guard.clone();
        let ui_w = ui.as_weak();
        ui.on_service_toggle_clicked(move |enabled| {
            let Some(ui) = ui_w.upgrade() else { return };
            if state.lock().unwrap().is_admin {
                let _ = apply_service_setting(&ui, &state, enabled);
                return;
            }
            let action = if enabled { "service-on" } else { "service-off" };
            state.lock().unwrap().pending_elevate_action = action.to_string();
            ui.set_cfg_service(!enabled);
            if let Ok(mut g) = guard_ref.lock() {
                *g = None;
            }
            match admin::relaunch_as_admin(action) {
                Ok(()) => {
                    logger::info(format!("已发起 UAC 提权重启（服务动作：{action}）"));
                    tray::stop();
                    let _ = slint::quit_event_loop();
                }
                Err(e) => {
                    if let Ok(mut g) = guard_ref.lock() {
                        *g = SingleInstanceGuard::acquire(false);
                    }
                    logger::warn(&e);
                    ui.set_cfg_service(!enabled);
                    ui.set_status_is_error(true);
                    ui.set_status_bar_text(SharedString::from(e));
                }
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_service_refresh_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                let st = refresh_service_status(&ui);
                ui.set_cfg_service(st.is_running());
                ui.set_status_is_error(false);
                ui.set_status_bar_text(SharedString::from(format!(
                    "GithubJS 服务状态：{}",
                    st.label()
                )));
            }
        });
    }

    {
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_cancel_clicked(move || {
            cancel.store(true, Ordering::Release);
            if let Some(ui) = ui_w.upgrade() {
                ui.set_progress_text(SharedString::from("正在取消…"));
            }
        });
    }

    // --- 提权分流 ---
    {
        let state = app_state.clone();
        let guard_ref = single_guard.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_elevate_confirm_uac(move || {
            let action = {
                let s = state.lock().unwrap();
                if s.pending_elevate_action.is_empty() {
                    "enable".to_string()
                } else {
                    s.pending_elevate_action.clone()
                }
            };
            if let Ok(mut g) = guard_ref.lock() {
                *g = None;
            }
            match admin::relaunch_as_admin(&action) {
                Ok(()) => {
                    logger::info(format!("已发起 UAC 提权重启（动作：{action}）"));
                    tray::stop();
                    let _ = slint::quit_event_loop();
                }
                Err(e) => {
                    if let Ok(mut g) = guard_ref.lock() {
                        *g = SingleInstanceGuard::acquire(false);
                    }
                    logger::warn(&e);
                    if let Some(ui) = ui_w.upgrade() {
                        let auto_fb = state.lock().unwrap().config.auto_fallback_git_mirror;
                        if action == "enable" && auto_fb {
                            if let Some(cfg) = try_begin_op(
                                &ui,
                                &state,
                                &cancel,
                                "UAC 已取消，自动降级启用 Git 镜像…",
                            ) {
                                ui.set_accel_running(true);
                                ui.set_bolt_flash(true);
                                let tx = tx.clone();
                                std::thread::spawn(move || {
                                    service::try_degraded_git_mirror(&tx, &cfg, &e);
                                });
                            }
                        } else {
                            ui.set_status_is_error(true);
                            ui.set_status_bar_text(SharedString::from(e));
                        }
                    }
                }
            }
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_elevate_confirm_degrade(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(cfg) = try_begin_op(
                &ui,
                &state,
                &cancel,
                "正在启用免提权本地抗 SNI 代理与 Git 镜像…",
            ) else {
                return;
            };
            ui.set_accel_running(true);
            ui.set_bolt_flash(true);
            let tx = tx.clone();
            std::thread::spawn(move || {
                service::try_degraded_git_mirror(&tx, &cfg, "用户选择免提权抗 SNI 模式");
            });
        });
    }

    // --- 能力卡片按钮 ---
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_git_mirror_toggle_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(cfg) = try_begin_op(&ui, &state, &cancel, "正在切换 Git 镜像…") else {
                return;
            };
            let tx = tx.clone();
            std::thread::spawn(move || service::run_toggle_git_mirror(&tx, &cfg));
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_git_tuning_toggle_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(cfg) = try_begin_op(&ui, &state, &cancel, "正在切换 Git 传输调优…")
            else {
                return;
            };
            let tx = tx.clone();
            std::thread::spawn(move || service::run_toggle_git_tuning(&tx, &cfg));
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_download_mirrors_test_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(cfg) = try_begin_op(&ui, &state, &cancel, "正在测速下载镜像…")
            else {
                return;
            };
            let tx = tx.clone();
            std::thread::spawn(move || service::run_test_download_mirrors(&tx, &cfg));
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_git_proxy_toggle_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(cfg) = try_begin_op(&ui, &state, &cancel, "正在切换 Git 代理…") else {
                return;
            };
            let tx = tx.clone();
            std::thread::spawn(move || service::run_toggle_git_proxy(&tx, &cfg));
        });
    }

    // --- 主题 ---
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_theme_cycle_clicked(move || {
            let (next_mode, cfg) = {
                let mut s = state.lock().unwrap();
                s.theme_mode = s.theme_mode.next();
                s.config.theme_mode = s.theme_mode.as_str().to_string();
                (s.theme_mode, s.config.clone())
            };
            let _ = config::save_config(&cfg);
            if let Some(ui) = ui_w.upgrade() {
                apply_theme(&ui, next_mode);
            }
        });
    }

    // --- 节点管理：搜索 / 延迟测速 / 真实测速 / 测选中 / 删除 / 列宽 / 排序 ---
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_search_edited(move |q| {
            {
                let mut s = state.lock().unwrap();
                s.search_query = q.to_string();
                s.rebuild_visible_rows();
            }
            if let Some(ui) = ui_w.upgrade() {
                sync_table_to_ui(&ui, &state);
            }
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_refresh_list_clicked(move || {
            if let Ok(pairs) = hosts::load_candidate_pairs() {
                let mut s = state.lock().unwrap();
                s.raw_pairs = pairs;
                s.rebuild_visible_rows();
            }
            if local_proxy::is_running() {
                local_proxy::update_global_route(build_proxy_route(&state));
            }
            if let Some(ui) = ui_w.upgrade() {
                sync_table_to_ui(&ui, &state);
            }
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_test_all_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let ips: Vec<String> = {
                let s = state.lock().unwrap();
                s.visible_rows.iter().map(|r| r.ip.clone()).collect()
            };
            if ips.is_empty() {
                return;
            }
            let Some(cfg) = try_begin_op(&ui, &state, &cancel, "正在并发延迟测速…")
            else {
                return;
            };
            let tx = tx.clone();
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                service::run_test_ips(&tx, ips, cfg.test_timeout_secs, &cancel);
            });
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_test_speed_all_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let targets: Vec<(String, String)> = {
                let s = state.lock().unwrap();
                s.visible_rows
                    .iter()
                    .map(|r| (r.ip.clone(), r.domain.clone()))
                    .collect()
            };
            if targets.is_empty() {
                return;
            }
            let Some(cfg) = try_begin_op(&ui, &state, &cancel, "正在进行真实下行带宽测速…")
            else {
                return;
            };
            let tx = tx.clone();
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                service::run_test_real_speeds(
                    &tx,
                    targets,
                    cfg.test_timeout_secs.max(3.5),
                    &cancel,
                );
            });
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_test_parallel_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let targets: Vec<(String, String)> = {
                let s = state.lock().unwrap();
                s.visible_rows
                    .iter()
                    .map(|r| (r.ip.clone(), r.domain.clone()))
                    .collect()
            };
            if targets.is_empty() {
                return;
            }
            let Some(cfg) = try_begin_op(&ui, &state, &cancel, "正在同步进行延迟与真实下载测速…")
            else {
                return;
            };
            let tx = tx.clone();
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                service::run_test_all_parallel(&tx, targets, cfg.test_timeout_secs, &cancel);
            });
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_test_selected_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let sel = ui.get_selected_row();
            let pair = {
                let s = state.lock().unwrap();
                s.visible_rows
                    .get(sel as usize)
                    .map(|r| (r.ip.clone(), r.domain.clone()))
            };
            let Some(pair) = pair else { return };
            let Some(cfg) =
                try_begin_op(&ui, &state, &cancel, &format!("正在真实测速 {}…", pair.0))
            else {
                return;
            };
            let tx = tx.clone();
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                service::run_test_real_speeds(
                    &tx,
                    vec![pair],
                    cfg.test_timeout_secs.max(3.5),
                    &cancel,
                );
            });
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_delete_selected_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let sel = ui.get_selected_row();
            let pair = {
                let s = state.lock().unwrap();
                s.visible_rows
                    .get(sel as usize)
                    .map(|r| (r.ip.clone(), r.domain.clone()))
            };
            let Some(pair) = pair else { return };
            let mut set = HashSet::new();
            set.insert(pair.clone());
            match hosts::remove_candidate_pairs(&set) {
                Ok(_) => {
                    if let Ok(pairs) = hosts::load_candidate_pairs() {
                        let mut s = state.lock().unwrap();
                        s.raw_pairs = pairs;
                        s.selected_row = -1;
                        s.rebuild_visible_rows();
                    }
                    sync_table_to_ui(&ui, &state);
                    ui.set_status_bar_text(SharedString::from(format!(
                        "已删除：{} {}",
                        pair.0, pair.1
                    )));
                }
                Err(e) => {
                    ui.set_status_is_error(true);
                    ui.set_status_bar_text(SharedString::from(format!("删除失败：{e}")));
                }
            }
        });
    }

    // 表格 5 列排序、拖宽、自适应、显隐、视口宽同步
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_header_sort_clicked(move |col| {
            {
                let mut s = state.lock().unwrap();
                if s.sort_col == col {
                    s.sort_asc = !s.sort_asc;
                } else {
                    s.sort_col = col;
                    // 下载速度列首次点击默认降序（最快排最上）
                    s.sort_asc = col != 3;
                }
                s.rebuild_visible_rows();
            }
            if let Some(ui) = ui_w.upgrade() {
                sync_columns_to_ui(&ui, &state);
                sync_table_to_ui(&ui, &state);
            }
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_header_auto_fit(move |col| {
            if (0..5).contains(&col) {
                state.lock().unwrap().auto_fit_column(col as usize);
                if let Some(ui) = ui_w.upgrade() {
                    sync_columns_to_ui(&ui, &state);
                }
            }
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_header_width_dragged(move |col, dx| {
            if (0..5).contains(&col) {
                let mut s = state.lock().unwrap();
                let cur = s.col_base_w[col as usize];
                s.col_base_w[col as usize] = (cur + dx).clamp(68.0, 680.0);
            }
            if let Some(ui) = ui_w.upgrade() {
                sync_columns_to_ui(&ui, &state);
            }
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_col_visibility_changed(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            {
                let mut s = state.lock().unwrap();
                let mut vis = [
                    ui.get_col_vis0(),
                    ui.get_col_vis1(),
                    ui.get_col_vis2(),
                    ui.get_col_vis3(),
                    ui.get_col_vis4(),
                ];
                if !vis.iter().any(|&v| v) {
                    vis[0] = true;
                }
                s.col_vis = vis;
            }
            sync_columns_to_ui(&ui, &state);
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_viewport_width_changed(move |w| {
            if w > 120.0 {
                state.lock().unwrap().table_viewport_w = w;
                if let Some(ui) = ui_w.upgrade() {
                    sync_columns_to_ui(&ui, &state);
                }
            }
        });
    }

    // 右键行菜单与编辑弹窗
    let edit_origin: Arc<Mutex<Option<(String, String)>>> = Arc::new(Mutex::new(None));
    {
        let orig = edit_origin.clone();
        let ui_w = ui.as_weak();
        ui.on_add_candidate_clicked(move || {
            *orig.lock().unwrap() = None;
            if let Some(ui) = ui_w.upgrade() {
                ui.set_edit_is_new(true);
                ui.set_edit_ip(SharedString::from(""));
                ui.set_edit_domain(SharedString::from("github.com"));
                ui.set_edit_error(SharedString::from(""));
                ui.set_edit_visible(true);
            }
        });
    }
    {
        let state = app_state.clone();
        let orig = edit_origin.clone();
        let ui_w = ui.as_weak();
        let open_edit = move |idx: i32| {
            let pair = {
                let s = state.lock().unwrap();
                s.visible_rows
                    .get(idx as usize)
                    .map(|r| (r.ip.clone(), r.domain.clone()))
            };
            let Some((ip, dom)) = pair else { return };
            *orig.lock().unwrap() = Some((ip.clone(), dom.clone()));
            if let Some(ui) = ui_w.upgrade() {
                ui.set_edit_is_new(false);
                ui.set_edit_ip(SharedString::from(ip));
                ui.set_edit_domain(SharedString::from(dom));
                ui.set_edit_error(SharedString::from(""));
                ui.set_edit_visible(true);
            }
        };
        let open_edit2 = open_edit.clone();
        ui.on_row_double_clicked(open_edit);
        ui.on_row_ctx_edit(open_edit2);
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_row_ctx_test(move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let ip = {
                let s = state.lock().unwrap();
                s.visible_rows.get(idx as usize).map(|r| r.ip.clone())
            };
            let Some(ip) = ip else { return };
            let Some(cfg) = try_begin_op(&ui, &state, &cancel, &format!("正在延迟测速 {ip}…"))
            else {
                return;
            };
            let tx = tx.clone();
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                service::run_test_ips(&tx, vec![ip], cfg.test_timeout_secs, &cancel);
            });
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_row_ctx_speed(move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let pair = {
                let s = state.lock().unwrap();
                s.visible_rows
                    .get(idx as usize)
                    .map(|r| (r.ip.clone(), r.domain.clone()))
            };
            let Some(pair) = pair else { return };
            let Some(cfg) =
                try_begin_op(&ui, &state, &cancel, &format!("正在真实测速 {}…", pair.0))
            else {
                return;
            };
            let tx = tx.clone();
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                service::run_test_real_speeds(
                    &tx,
                    vec![pair],
                    cfg.test_timeout_secs.max(3.5),
                    &cancel,
                );
            });
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_row_ctx_copy(move |idx| {
            let ip = {
                let s = state.lock().unwrap();
                s.visible_rows.get(idx as usize).map(|r| r.ip.clone())
            };
            if let Some(ip) = ip {
                winpos::copy_text(&ip);
                if let Some(ui) = ui_w.upgrade() {
                    ui.set_status_bar_text(SharedString::from(format!("已复制：{ip}")));
                }
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_row_ctx_delete(move |_idx| {
            if let Some(ui) = ui_w.upgrade() {
                ui.invoke_delete_selected_clicked();
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_edit_resolve_dns_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let dom = ui.get_edit_domain().to_string();
            if dom.trim().is_empty() {
                ui.set_edit_error(SharedString::from("请先填写域名"));
                return;
            }
            match network::resolve_system_ip(&dom) {
                Ok(ip) => {
                    ui.set_edit_ip(SharedString::from(ip));
                    ui.set_edit_error(SharedString::from(""));
                }
                Err(e) => ui.set_edit_error(SharedString::from(e)),
            }
        });
    }
    {
        let state = app_state.clone();
        let orig = edit_origin.clone();
        let ui_w = ui.as_weak();
        ui.on_edit_confirm_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let ip = ui.get_edit_ip().trim().to_string();
            let dom = ui.get_edit_domain().trim().to_ascii_lowercase();
            if !hosts::is_public_ip(&ip) {
                ui.set_edit_error(SharedString::from("请输入合法公网 IPv4 或 IPv6"));
                return;
            }
            if !hosts::is_allowed_domain(&dom) {
                ui.set_edit_error(SharedString::from("请输入合法 GitHub 相关域名"));
                return;
            }
            let old = orig.lock().unwrap().clone();
            let res = if let Some((old_ip, old_dom)) = old {
                hosts::replace_candidate_pair(&old_ip, &old_dom, &ip, &dom).map(|_| ())
            } else {
                hosts::add_candidate_pair(&ip, &dom)
            };
            match res {
                Ok(()) => {
                    if let Ok(pairs) = hosts::load_candidate_pairs() {
                        let mut s = state.lock().unwrap();
                        s.raw_pairs = pairs;
                        s.rebuild_visible_rows();
                    }
                    sync_table_to_ui(&ui, &state);
                    ui.set_edit_visible(false);
                    ui.set_status_bar_text(SharedString::from(format!("已保存：{ip} {dom}")));
                }
                Err(e) => ui.set_edit_error(SharedString::from(e)),
            }
        });
    }

    // --- 下载加速页 ---
    {
        let ui_w = ui.as_weak();
        ui.on_dl_pick_mirror(move |m| {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_dl_mirror(m);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_dl_toggle_branch(move || {
            if let Some(ui) = ui_w.upgrade() {
                let cur = ui.get_dl_branch().to_string();
                ui.set_dl_branch(SharedString::from(if cur == "main" {
                    "master"
                } else {
                    "main"
                }));
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_dl_generate_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let prefix = ui.get_dl_mirror().to_string();
            let raw = ui.get_dl_input_url().to_string();
            let br = ui.get_dl_branch().to_string();
            match download::resolve_and_build(&prefix, &raw, &br) {
                Ok((kind, url)) => {
                    ui.set_dl_output_url(SharedString::from(url));
                    ui.set_dl_is_error(false);
                    ui.set_dl_hint(SharedString::from(format!("已生成（{kind}）")));
                }
                Err(e) => {
                    ui.set_dl_is_error(true);
                    ui.set_dl_hint(SharedString::from(e));
                }
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_dl_copy_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                let u = ui.get_dl_output_url().to_string();
                if !u.is_empty() && winpos::copy_text(&u) {
                    ui.set_dl_is_error(false);
                    ui.set_dl_hint(SharedString::from("已复制到剪贴板"));
                }
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_dl_open_browser_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                let u = ui.get_dl_output_url().to_string();
                if !u.is_empty() {
                    admin::open_shell(&u);
                }
            }
        });
    }

    // --- 偏好设置页 ---
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_open_settings_clicked(move || {
            let cfg = state.lock().unwrap().config.clone();
            if let Some(ui) = ui_w.upgrade() {
                sync_settings_to_ui(&ui, &cfg);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_settings_reset_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                sync_settings_to_ui(&ui, &AppConfig::default());
            }
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let ui_w = ui.as_weak();
        ui.on_settings_save_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let timeout = match ui.get_cfg_timeout_str().trim().parse::<f64>() {
                Ok(v) if (0.5..=10.0).contains(&v) => v,
                _ => {
                    ui.set_cfg_error(SharedString::from("测速超时须在 0.5 ~ 10.0 之间"));
                    return;
                }
            };
            let interval = match ui.get_cfg_interval_str().trim().parse::<u32>() {
                Ok(v) if v <= 168 => v,
                _ => {
                    ui.set_cfg_error(SharedString::from("刷新间隔须在 0 ~ 168 之间"));
                    return;
                }
            };
            let update_interval = match ui.get_cfg_update_interval_str().trim().parse::<u32>() {
                Ok(v) if v <= 168 => v,
                _ => {
                    ui.set_cfg_error(SharedString::from("自动检查更新间隔须在 0 ~ 168 之间"));
                    return;
                }
            };
            let link_interval = match ui.get_cfg_link_interval_str().trim().parse::<u32>() {
                Ok(v) if (100..=10_000).contains(&v) => v,
                _ => {
                    ui.set_cfg_error(SharedString::from("实时探测间隔须在 100 ~ 10000 毫秒之间"));
                    return;
                }
            };
            let link_timeout = match ui.get_cfg_link_timeout_str().trim().parse::<u32>() {
                Ok(v) if (100..=5_000).contains(&v) => v,
                _ => {
                    ui.set_cfg_error(SharedString::from("实时探测超时须在 100 ~ 5000 毫秒之间"));
                    return;
                }
            };
            let raw_mirrors = ui.get_cfg_custom_mirrors().to_string();
            let mut custom_mirrors = Vec::new();
            for token in raw_mirrors.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
                let t = token.trim();
                if t.is_empty() {
                    continue;
                }
                if !t.starts_with("https://") {
                    ui.set_cfg_error(SharedString::from(format!("镜像须以 https:// 开头：{t}")));
                    return;
                }
                custom_mirrors.push(download::normalize_prefix(t));
            }
            let proxy_port = match ui.get_cfg_proxy_port_str().trim().parse::<u16>() {
                Ok(v) if v >= 1024 => v,
                _ => {
                    ui.set_cfg_error(SharedString::from("代理端口须在 1024 ~ 65535 之间"));
                    return;
                }
            };
            let proxy_upstream = match ui.get_cfg_proxy_upstream() {
                1 => "system",
                2 => "custom",
                _ => "builtin",
            };
            let proxy_custom_url = ui.get_cfg_proxy_custom_url().trim().to_string();
            if proxy_upstream == "custom"
                && !(proxy_custom_url.starts_with("http://")
                    || proxy_custom_url.starts_with("https://")
                    || proxy_custom_url.starts_with("socks5://")
                    || proxy_custom_url.starts_with("socks5h://"))
            {
                ui.set_cfg_error(SharedString::from(
                    "自定义上游须以 http://、https:// 或 socks5:// 开头",
                ));
                return;
            }
            let proxy_timeout = match ui.get_cfg_proxy_timeout_str().trim().parse::<u32>() {
                Ok(v) if (1_000..=30_000).contains(&v) => v,
                _ => {
                    ui.set_cfg_error(SharedString::from("代理连接超时须在 1000 ~ 30000 毫秒之间"));
                    return;
                }
            };
            let proxy_retries = match ui.get_cfg_proxy_retries_str().trim().parse::<u32>() {
                Ok(v) if v <= 5 => v,
                _ => {
                    ui.set_cfg_error(SharedString::from("代理换 IP 重试次数须在 0 ~ 5 之间"));
                    return;
                }
            };
            let proxy_log_limit = match ui.get_cfg_proxy_log_limit_str().trim().parse::<usize>() {
                Ok(v) if (50..=5_000).contains(&v) => v,
                _ => {
                    ui.set_cfg_error(SharedString::from("连接日志上限须在 50 ~ 5000 之间"));
                    return;
                }
            };
            let api_connect = match ui.get_cfg_api_connect_timeout_str().trim().parse::<u32>() {
                Ok(v) if (2..=30).contains(&v) => v,
                _ => {
                    ui.set_cfg_error(SharedString::from("API 连接超时须在 2 ~ 30 秒之间"));
                    return;
                }
            };
            let api_read = match ui.get_cfg_api_read_timeout_str().trim().parse::<u32>() {
                Ok(v) if (3..=60).contains(&v) => v,
                _ => {
                    ui.set_cfg_error(SharedString::from("API 读取超时须在 3 ~ 60 秒之间"));
                    return;
                }
            };
            let api_retries = match ui.get_cfg_api_retries_str().trim().parse::<u32>() {
                Ok(v) if v <= 3 => v,
                _ => {
                    ui.set_cfg_error(SharedString::from("API 限流重试次数须在 0 ~ 3 之间"));
                    return;
                }
            };
            let new_cfg = {
                let mut s = state.lock().unwrap();
                s.config.auto_update_on_enable = ui.get_cfg_auto_update();
                s.config.auto_check_update_on_start = ui.get_cfg_auto_check_update();
                s.config.update_check_interval_hours = update_interval;
                s.config.doh_discovery_enabled = ui.get_cfg_doh_enabled();
                s.config.strict_tls_verify = ui.get_cfg_strict_tls();
                s.config.tls_failure_fallback = ui.get_cfg_tls_fallback();
                s.config.selection_probe_https = ui.get_cfg_probe_https();
                s.config.keep_accel_on_exit = ui.get_cfg_keep_on_exit();
                s.config.minimize_to_tray = ui.get_cfg_min_to_tray();
                s.config.auto_fallback_git_mirror = ui.get_cfg_auto_fallback_git();
                s.config.link_watch_enabled = ui.get_cfg_link_watch();
                s.config.link_watch_interval_ms = link_interval;
                s.config.link_watch_timeout_ms = link_timeout;
                s.config.test_timeout_secs = timeout;
                s.config.refresh_interval_hours = interval;
                s.config.custom_mirrors = custom_mirrors;
                s.config.proxy_enabled = ui.get_cfg_proxy_enabled();
                s.config.proxy_port = proxy_port;
                s.config.proxy_upstream = proxy_upstream.to_string();
                s.config.proxy_custom_url = proxy_custom_url;
                s.config.proxy_apply_pac = ui.get_cfg_proxy_apply_pac();
                s.config.proxy_sni_fragment = ui.get_cfg_proxy_sni_fragment();
                s.config.enable_dual_engine = ui.get_cfg_enable_dual_engine();
                s.config.proxy_connect_timeout_ms = proxy_timeout;
                s.config.proxy_retry_count = proxy_retries;
                s.config.proxy_log_limit = proxy_log_limit;
                s.config.api_connect_timeout_secs = api_connect;
                s.config.api_read_timeout_secs = api_read;
                s.config.api_max_retries = api_retries;
                s.config.clone()
            };
            match config::save_config(&new_cfg) {
                Ok(()) => {
                    ui.set_cfg_error(SharedString::from(""));
                    sync_engines_to_ui(&ui, &state);
                    logger::info("设置已保存");
                    ui.set_status_is_error(false);
                    ui.set_status_bar_text(SharedString::from("设置已保存"));
                    if let Err(e) = apply_proxy_runtime(&ui, &state, &tx, new_cfg.proxy_enabled) {
                        ui.set_cfg_error(SharedString::from(format!("代理应用失败：{e}")));
                        ui.set_status_is_error(true);
                        ui.set_status_bar_text(SharedString::from(format!("代理应用失败：{e}")));
                    }
                }
                Err(e) => ui.set_cfg_error(SharedString::from(format!("保存失败：{e}"))),
            }
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        ui.on_settings_clean_temps_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                dispatch_cleanup_temps(&ui, &state, &tx, &cancel);
            }
        });
    }

    // --- GitHub 本地加速代理开关与连接日志 ---
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let ui_w = ui.as_weak();
        ui.on_proxy_toggle_clicked(move |enabled| {
            let Some(ui) = ui_w.upgrade() else { return };
            ui.set_cfg_proxy_enabled(enabled);
            if let Err(e) = apply_proxy_runtime(&ui, &state, &tx, enabled) {
                ui.set_cfg_proxy_enabled(!enabled);
                ui.set_cfg_error(SharedString::from(format!("代理应用失败：{e}")));
                ui.set_status_is_error(true);
                ui.set_status_bar_text(SharedString::from(format!("代理应用失败：{e}")));
                logger::error(format!("代理应用失败：{e}"));
            } else {
                ui.set_cfg_error(SharedString::from(""));
                ui.set_status_is_error(false);
                ui.set_status_bar_text(SharedString::from(if enabled {
                    "GitHub 本地加速代理已启动，仅接管 GitHub 域名"
                } else {
                    "GitHub 本地加速代理已停止，系统代理已还原"
                }));
            }
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_proxy_log_view_changed(move |view| {
            state.lock().unwrap().proxy_log_view = view;
            if let Some(ui) = ui_w.upgrade() {
                ui.set_proxy_log_view(view);
                sync_proxy_to_ui(&ui, &state);
            }
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_proxy_auto_scroll_toggled(move |on| {
            state.lock().unwrap().proxy_auto_scroll = on;
            if let Some(ui) = ui_w.upgrade() {
                ui.set_proxy_auto_scroll(on);
            }
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_proxy_log_clear(move || {
            {
                let mut s = state.lock().unwrap();
                s.proxy_logs.clear();
                s.api_timeout_count = 0;
                s.api_rate_limit_count = 0;
            }
            if let Some(ui) = ui_w.upgrade() {
                sync_proxy_to_ui(&ui, &state);
            }
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_proxy_log_detail(move |idx| {
            let entry = {
                let s = state.lock().unwrap();
                s.proxy_logs.get(idx.max(0) as usize).cloned()
            };
            let Some(e) = entry else { return };
            state.lock().unwrap().proxy_detail = Some(e.clone());
            if let Some(ui) = ui_w.upgrade() {
                ui.set_proxy_detail_title(SharedString::from(format!(
                    "{} {} · {}",
                    e.method, e.status, e.host
                )));
                ui.set_proxy_detail_url(SharedString::from(&e.url));
                ui.set_proxy_detail_meta(SharedString::from(format!(
                    "{} · {}（PID {}）· {} · 建连 {}ms · 总耗时 {}ms · ↑{} ↓{} · {}",
                    e.time,
                    e.app,
                    e.pid,
                    e.route,
                    e.latency_ms,
                    e.duration_ms,
                    format_byte_count(e.up_bytes),
                    format_byte_count(e.down_bytes),
                    e.speed_text
                )));
                ui.set_proxy_detail_text(SharedString::from(format!(
                    "{}\n\n结果：{}",
                    e.detail, e.result
                )));
                ui.set_proxy_detail_visible(true);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_proxy_log_copy_url(move |url| {
            if let Some(ui) = ui_w.upgrade() {
                if winpos::copy_text(&url) {
                    ui.set_status_is_error(false);
                    ui.set_status_bar_text(SharedString::from("已复制连接 URL"));
                }
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_proxy_log_bottom(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_proxy_scroll_req(ui.get_proxy_scroll_req().saturating_add(1));
            }
        });
    }

    // --- GitHub 更新检查与自更新 ---
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let ui_w = ui.as_weak();
        ui.on_check_update_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                spawn_update_check(&ui, &state, &tx, true);
            }
        });
    }
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let ui_w = ui.as_weak();
        ui.on_update_install_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let info = state.lock().unwrap().pending_update.clone();
            if let Some(info) = info {
                spawn_update_download(&ui, &state, &tx, info);
            } else {
                ui.set_update_error(true);
                ui.set_update_status(SharedString::from("没有可用的更新包，请前往发布页手动下载"));
            }
        });
    }
    {
        let state = app_state.clone();
        ui.on_update_open_page_clicked(move || {
            let url = state
                .lock()
                .unwrap()
                .pending_update
                .as_ref()
                .map(|u| u.page_url.clone())
                .unwrap_or_else(|| update::RELEASES_PAGE.to_string());
            admin::open_shell(&url);
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_update_dismiss_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_update_visible(false);
            }
        });
    }
    {
        let state = app_state.clone();
        let guard = single_guard.clone();
        let ui_w = ui.as_weak();
        ui.on_update_confirm_yes_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let path = state.lock().unwrap().pending_update_file.take();
            if let Some(path) = path {
                ui.set_update_confirm_visible(false);
                launch_update_and_exit(
                    &ui,
                    &state,
                    &guard,
                    &path,
                    update::UpdateKind::Portable,
                    false,
                );
            }
        });
    }
    {
        let state = app_state.clone();
        let guard = single_guard.clone();
        let ui_w = ui.as_weak();
        ui.on_update_confirm_no_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let path = state.lock().unwrap().pending_update_file.take();
            if let Some(path) = path {
                ui.set_update_confirm_visible(false);
                launch_update_and_exit(
                    &ui,
                    &state,
                    &guard,
                    &path,
                    update::UpdateKind::Portable,
                    true,
                );
            }
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_update_confirm_cancel_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let path = state.lock().unwrap().pending_update_file.take();
            if let Some(path) = path {
                let _ = std::fs::remove_file(path);
            }
            ui.set_update_confirm_visible(false);
            ui.set_update_busy(false);
            ui.set_update_status(SharedString::from("已取消本次更新，当前版本保持不变。"));
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_open_project_clicked(move || {
            if ui_w.upgrade().is_some() {
                admin::open_shell("https://github.com/linglochen/JSgithub");
            }
        });
    }
    {
        let state = app_state.clone();
        let guard = single_guard.clone();
        let ui_w = ui.as_weak();
        ui.on_star_open_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                admin::open_shell("https://github.com/linglochen/JSgithub");
                ui.set_star_visible(false);
                perform_clean_exit(&state, &guard);
            }
        });
    }
    {
        let state = app_state.clone();
        let guard = single_guard.clone();
        let ui_w = ui.as_weak();
        ui.on_star_disable_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                let cfg = {
                    let mut s = state.lock().unwrap();
                    s.config.star_prompt_disabled = true;
                    s.config.clone()
                };
                let _ = config::save_config(&cfg);
                ui.set_star_visible(false);
                perform_clean_exit(&state, &guard);
            }
        });
    }
    {
        let state = app_state.clone();
        let guard = single_guard.clone();
        let ui_w = ui.as_weak();
        ui.on_star_exit_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_star_visible(false);
                perform_clean_exit(&state, &guard);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_star_cancel_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_star_visible(false);
            }
        });
    }

    // --- 诊断日志：分级过滤 + Debug 采集开关 + 复制/打开 ---
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_log_filter_changed(move |level| {
            state.lock().unwrap().log_filter = level;
            if let Some(ui) = ui_w.upgrade() {
                sync_logs_if_changed(&ui, &state, true);
            }
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_log_debug_toggled(move |enabled| {
            logger::set_debug_enabled(enabled);
            let cfg = {
                let mut s = state.lock().unwrap();
                s.config.debug_logging = enabled;
                if enabled {
                    s.log_filter = 0; // 开启 Debug 自动切到 DEBUG 颗粒度视图
                }
                s.config.clone()
            };
            let _ = config::save_config(&cfg);
            if let Some(ui) = ui_w.upgrade() {
                if enabled {
                    ui.set_log_filter(0);
                }
                sync_logs_if_changed(&ui, &state, true);
            }
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_log_refresh_clicked(move || {
            if let Some(ui) = ui_w.upgrade() {
                sync_logs_if_changed(&ui, &state, true);
            }
        });
    }
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        ui.on_log_copy_clicked(move || {
            let filter = state.lock().unwrap().log_filter;
            let txt = logger::filtered_text(filter);
            if winpos::copy_text(&txt) {
                if let Some(ui) = ui_w.upgrade() {
                    ui.set_status_bar_text(SharedString::from("已复制当前日志"));
                }
            }
        });
    }
    {
        ui.on_log_open_file_clicked(move || {
            if let Some(p) = logger::log_path() {
                admin::open_path(&p);
            }
        });
    }

    // --- 主线程 150ms Timer：装图标与文件拖放子类 ---
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        let icon_done = Arc::new(AtomicBool::new(false));
        let drop_done = Arc::new(AtomicBool::new(false));
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(150),
            move || {
                if !icon_done.load(Ordering::Acquire) && winpos::apply_icon_from_exe_resource() {
                    icon_done.store(true, Ordering::Release);
                }
                if !drop_done.load(Ordering::Acquire) {
                    let st_c = state.clone();
                    let ui_c = ui_w.clone();
                    if winpos::fdrop::install(move |path| {
                        if let Some(ui) = ui_c.upgrade() {
                            handle_file_drop(&ui, &st_c, path);
                        }
                    }) {
                        drop_done.store(true, Ordering::Release);
                    }
                }
            },
        );
        std::mem::forget(timer);
    }

    // --- 主线程 60ms 事件泵 ---
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let guard_ref = single_guard.clone();
        let ui_w = ui.as_weak();
        let pump = slint::Timer::default();
        pump.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(60),
            move || {
                let Some(ui) = ui_w.upgrade() else { return };

                while let Ok(ev) = svc_rx.try_recv() {
                    match ev {
                        ServiceEvent::Progress { text, done, total } => {
                            ui.set_progress_text(SharedString::from(&text));
                            ui.set_progress_ratio(if total > 0 {
                                done as f32 / total as f32
                            } else {
                                0.0
                            });
                        }
                        ServiceEvent::ProbeBatch(map) => {
                            {
                                let mut s = state.lock().unwrap();
                                for (k, v) in map {
                                    s.probe_cache.insert(k, v);
                                }
                                s.rebuild_visible_rows();
                            }
                            sync_table_to_ui(&ui, &state);
                        }
                        ServiceEvent::SpeedBatch(map) => {
                            {
                                let mut s = state.lock().unwrap();
                                for (k, v) in map {
                                    s.speed_cache.insert(k, v);
                                }
                                s.rebuild_visible_rows();
                            }
                            sync_table_to_ui(&ui, &state);
                        }
                        ServiceEvent::CandidatesChanged(pairs) => {
                            {
                                let mut s = state.lock().unwrap();
                                s.raw_pairs = pairs;
                                s.rebuild_visible_rows();
                            }
                            if local_proxy::is_running() {
                                local_proxy::update_global_route(build_proxy_route(&state));
                            }
                            sync_table_to_ui(&ui, &state);
                        }
                        ServiceEvent::ConnectivityDone(rep) => {
                            sync_connectivity_to_ui(&ui, &rep);
                            state.lock().unwrap().connectivity = rep;
                        }
                        ServiceEvent::DownloadMirrorsDone(res) => {
                            if let Some(best) = res.iter().find(|m| m.ok) {
                                ui.set_dl_mirror(SharedString::from(&best.prefix));
                                let mut s = state.lock().unwrap();
                                s.config.preferred_mirror = best.prefix.clone();
                                s.download_mirrors = res;
                            } else {
                                state.lock().unwrap().download_mirrors = res;
                            }
                            sync_engines_to_ui(&ui, &state);
                        }
                        ServiceEvent::EngineStatusRefresh {
                            hosts_enabled,
                            hosts_count,
                            hosts_readonly,
                            degraded_git_only,
                            git_mirror,
                            git_tuning_enabled,
                            proxy_info,
                            git_proxy_enabled,
                        } => {
                            {
                                let active = hosts::active_accel_pairs();
                                let mut s = state.lock().unwrap();
                                s.hosts_enabled = hosts_enabled;
                                s.hosts_count = hosts_count;
                                s.hosts_readonly = hosts_readonly;
                                s.degraded_git_only = degraded_git_only;
                                s.git_mirror = git_mirror;
                                s.git_tuning_enabled = git_tuning_enabled;
                                s.proxy_info = proxy_info;
                                s.git_proxy_enabled = git_proxy_enabled;
                                s.active_hosts_pairs = active;
                                s.rebuild_visible_rows();
                                if hosts_enabled && s.last_refresh_at.is_none() {
                                    s.last_refresh_at = Some(Instant::now());
                                }
                            }
                            sync_table_to_ui(&ui, &state);
                            sync_engines_to_ui(&ui, &state);
                            if local_proxy::is_running() {
                                local_proxy::update_global_route(build_proxy_route(&state));
                            } else {
                                state.lock().unwrap().proxy_running = false;
                            }
                            state_proxy_status_refresh(&state);
                            sync_proxy_to_ui(&ui, &state);
                        }
                        ServiceEvent::OpFinished {
                            ok,
                            degraded,
                            message,
                            toast,
                        } => {
                            {
                                let mut s = state.lock().unwrap();
                                s.op_running = false;
                                if degraded {
                                    s.degraded_git_only = true;
                                }
                                if ok && s.hosts_enabled {
                                    s.last_refresh_at = Some(Instant::now());
                                }
                            }
                            ui.set_busy(false);
                            ui.set_accel_running(false);
                            ui.set_bolt_flash(false);
                            ui.set_progress_text(SharedString::from(""));
                            ui.set_status_is_error(!ok);
                            ui.set_status_bar_text(SharedString::from(&message));
                            let st = refresh_service_status(&ui);
                            ui.set_cfg_service(st.is_running());
                            sync_engines_to_ui(&ui, &state);
                            if toast {
                                tray::notify(config::APP_TITLE, &message);
                            }
                        }
                        ServiceEvent::UpdateCheckDone { manual, result } => {
                            {
                                let mut s = state.lock().unwrap();
                                s.update_checking = false;
                                s.last_update_check_at = Some(Instant::now());
                                match &result {
                                    Ok(Some(info))
                                        if update::is_newer(config::APP_VERSION, &info.latest) =>
                                    {
                                        s.pending_update = Some(info.clone());
                                    }
                                    _ => {
                                        s.pending_update = None;
                                    }
                                }
                            }
                            match result {
                                Ok(Some(info))
                                    if update::is_newer(config::APP_VERSION, &info.latest) =>
                                {
                                    ui.set_update_latest(SharedString::from(&info.latest));
                                    ui.set_update_notes(SharedString::from(&info.notes));
                                    ui.set_update_has_asset(info.asset_url.is_some());
                                    ui.set_update_busy(false);
                                    ui.set_update_error(false);
                                    ui.set_update_status(SharedString::from(
                                        if info.asset_url.is_some() {
                                            format!(
                                                "已匹配当前运行形态：{}。可直接下载更新，或前往发布页查看完整说明。",
                                                info.kind.label()
                                            )
                                        } else if info.kind.is_portable() {
                                            "该版本未提供 JSgithub.exe 单文件资产，请前往发布页下载。".to_string()
                                        } else {
                                            "该版本未提供 setup.exe / MSI 安装包，请前往发布页下载。".to_string()
                                        },
                                    ));
                                    ui.set_update_visible(true);
                                    ui.set_status_is_error(false);
                                    ui.set_status_bar_text(SharedString::from(format!(
                                        "发现新版本 v{}",
                                        info.latest
                                    )));
                                    logger::info(format!(
                                        "发现 GitHub 新版本：{}（发布于 {}）",
                                        info.tag, info.published_at
                                    ));
                                    tray::notify(
                                        config::APP_TITLE,
                                        &format!("发现新版本 {}，点击主窗口查看", info.tag),
                                    );
                                }
                                Ok(Some(_)) => {
                                    if manual {
                                        ui.set_status_is_error(false);
                                        ui.set_status_bar_text(SharedString::from(format!(
                                            "已是最新版本 v{}",
                                            config::APP_VERSION
                                        )));
                                    } else {
                                        logger::info(format!(
                                            "更新检查完成：当前已是最新版本 v{}",
                                            config::APP_VERSION
                                        ));
                                    }
                                }
                                Ok(None) => {
                                    if manual {
                                        ui.set_status_is_error(false);
                                        ui.set_status_bar_text(SharedString::from(
                                            "仓库暂无 Release 版本，请稍后再试",
                                        ));
                                    } else {
                                        logger::info("更新检查完成：仓库暂无 Release 版本");
                                    }
                                }
                                Err(e) => {
                                    if manual {
                                        ui.set_status_is_error(true);
                                        ui.set_status_bar_text(SharedString::from(&e));
                                    }
                                    logger::warn(format!("检查更新失败：{e}"));
                                }
                            }
                        }
                        ServiceEvent::LinkFailover {
                            domain,
                            from,
                            to,
                            latency_ms,
                        } => {
                            {
                                let mut s = state.lock().unwrap();
                                s.active_hosts_pairs = hosts::active_accel_pairs();
                                s.rebuild_visible_rows();
                            }
                            sync_table_to_ui(&ui, &state);
                            sync_engines_to_ui(&ui, &state);
                            if local_proxy::is_running() {
                                local_proxy::update_global_route(build_proxy_route(&state));
                            }
                            ui.set_status_is_error(false);
                            ui.set_status_bar_text(SharedString::from(format!(
                                "链路已自动切换：{domain} {from} → {to}（{latency_ms} ms）"
                            )));
                            logger::info(format!(
                                "实时链路切换完成：{domain} {from} -> {to}（{latency_ms} ms）"
                            ));
                        }
                        ServiceEvent::LinkSpeed {
                            domain,
                            ip,
                            speed_kbps,
                            latency_ms,
                            reason,
                        } => {
                            let report = {
                                let mut s = state.lock().unwrap();
                                s.speed_cache.insert(
                                    (ip.clone(), domain.clone()),
                                    network::SpeedResult {
                                        speed_kbps,
                                        latency_ms,
                                        bytes: 0,
                                        elapsed_ms: 0,
                                        reason: reason.clone(),
                                    },
                                );
                                s.rebuild_visible_rows();
                                let detail = match speed_kbps {
                                    Some(kbps) => format!(
                                        "{ip} (hosts) · {}ms · {}",
                                        latency_ms.unwrap_or(0),
                                        network::SpeedResult::format_speed(kbps)
                                    ),
                                    None => format!(
                                        "{ip} (hosts) 不可达（{}）",
                                        reason.clone().unwrap_or_else(|| "超时".to_string())
                                    ),
                                };
                                let now =
                                    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
                                if let Some(link) =
                                    s.connectivity.links.iter_mut().find(|l| l.domain == domain)
                                {
                                    link.ok = speed_kbps.is_some();
                                    link.detail = detail;
                                }
                                s.connectivity.tested_at = now;
                                s.connectivity.recompute_summary();
                                s.connectivity.clone()
                            };
                            sync_table_to_ui(&ui, &state);
                            sync_connectivity_to_ui(&ui, &report);
                            if let Some(kbps) = speed_kbps {
                                ui.set_status_is_error(false);
                                ui.set_status_bar_text(SharedString::from(format!(
                                    "切换后测速：{domain}（{ip}）{} / {} ms · {}",
                                    network::SpeedResult::format_speed(kbps),
                                    latency_ms.unwrap_or(0),
                                    report.tested_at
                                )));
                            } else {
                                ui.set_status_is_error(true);
                                ui.set_status_bar_text(SharedString::from(format!(
                                    "切换后测速失败：{domain}（{ip}）{} · {}",
                                    reason.unwrap_or_else(|| "超时".to_string()),
                                    report.tested_at
                                )));
                            }
                        }
                        ServiceEvent::LinkWatchNotice { level, message } => {
                            ui.set_status_is_error(level >= 2);
                            ui.set_status_bar_text(SharedString::from(&message));
                            if level >= 2 {
                                logger::warn(format!("实时链路守护：{message}"));
                            } else {
                                logger::info(format!("实时链路守护：{message}"));
                            }
                        }
                        ServiceEvent::UpdateProgress { done, total } => {
                            ui.set_update_status(SharedString::from(update_progress_text(
                                done, total,
                            )));
                        }
                        ServiceEvent::ProxyLog(entry) => {
                            {
                                let mut s = state.lock().unwrap();
                                s.push_proxy_log(entry);
                            }
                            sync_proxy_to_ui(&ui, &state);
                        }
                        ServiceEvent::EnsureLocalProxy { reason } => {
                            ui.set_cfg_proxy_enabled(true);
                            match apply_proxy_runtime(&ui, &state, &tx, true) {
                                Ok(()) => {
                                    logger::info(format!(
                                        "已自动联动本地抗 SNI 代理（{reason}）"
                                    ));
                                }
                                Err(e) => {
                                    ui.set_cfg_proxy_enabled(false);
                                    logger::warn(format!("自动联动本地代理失败（{reason}）：{e}"));
                                }
                            }
                            sync_engines_to_ui(&ui, &state);
                        }
                        ServiceEvent::UpdateDownloadDone { result } => {
                            state.lock().unwrap().update_downloading = false;
                            match result {
                                Ok(path) => {
                                    let kind = state
                                        .lock()
                                        .unwrap()
                                        .pending_update_kind
                                        .unwrap_or(update::UpdateKind::Portable);
                                    if kind.is_portable() {
                                        // 单文件版：下载完成后先询问是否删除旧版本，
                                        // 确认后再停服、替换并重启。
                                        state.lock().unwrap().pending_update_file = Some(path);
                                        ui.set_update_busy(false);
                                        ui.set_update_error(false);
                                        ui.set_update_status(SharedString::from(
                                            "单文件更新包已下载完成，请确认是否删除旧版本。",
                                        ));
                                        ui.set_update_confirm_visible(true);
                                    } else {
                                        ui.set_update_busy(false);
                                        ui.set_update_error(false);
                                        ui.set_update_status(SharedString::from(
                                            "安装包已下载，正在启动安装程序…",
                                        ));
                                        launch_update_and_exit(
                                            &ui, &state, &guard_ref, &path, kind, false,
                                        );
                                    }
                                }
                                Err(e) => {
                                    ui.set_update_busy(false);
                                    ui.set_update_error(true);
                                    ui.set_update_status(SharedString::from(&e));
                                    logger::error(format!("下载更新失败：{e}"));
                                }
                            }
                        }
                    }
                }

                while let Ok(cmd) = tray_rx.try_recv() {
                    match cmd {
                        TrayCommand::ShowWindow => {
                            winpos::show_main_window();
                            spawn_auto_probe(&ui, &state, &tx, &cancel);
                        }
                        TrayCommand::EnableAccel => {
                            winpos::show_main_window();
                            dispatch_enable(&ui, &state, &tx, &cancel, false);
                        }
                        TrayCommand::DisableAccel => {
                            dispatch_disable_or_restore(&ui, &state, &tx, &cancel, "disable");
                        }
                        TrayCommand::ToggleGitMirror => ui.invoke_git_mirror_toggle_clicked(),
                        TrayCommand::TestConnectivity => ui.invoke_connectivity_clicked(),
                        TrayCommand::CleanupTemps => {
                            dispatch_cleanup_temps(&ui, &state, &tx, &cancel);
                        }
                        TrayCommand::OpenLog => {
                            if let Some(p) = logger::log_path() {
                                admin::open_path(&p);
                            }
                        }
                        TrayCommand::Exit => {
                            let _ = request_clean_exit(&ui, &state, &guard_ref);
                        }
                    }
                }

                sync_logs_if_changed(&ui, &state, false);
            },
        );
        std::mem::forget(pump);
    }

    // --- 240ms 闪电闪动定时器 ---
    {
        let ui_w = ui.as_weak();
        let bolt_timer = slint::Timer::default();
        bolt_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(240),
            move || {
                if let Some(ui) = ui_w.upgrade() {
                    if ui.get_accel_running() || ui.get_hosts_enabled() || ui.get_proxy_running() {
                        ui.set_bolt_flash(!ui.get_bolt_flash());
                    } else if ui.get_bolt_flash() {
                        ui.set_bolt_flash(false);
                    }
                }
            },
        );
        std::mem::forget(bolt_timer);
    }

    // --- 1 秒倒计时与自动刷新 ---
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        let tick = slint::Timer::default();
        tick.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(1),
            move || {
                let Some(ui) = ui_w.upgrade() else { return };
                let (cd, should_auto_refresh) = {
                    let s = state.lock().unwrap();
                    let cd = s.countdown_text();
                    let due = s.hosts_enabled
                        && s.is_admin
                        && !s.op_running
                        && s.config.refresh_interval_hours > 0
                        && s.last_refresh_at.is_some_and(|t| {
                            t.elapsed().as_secs() >= s.config.refresh_interval_hours as u64 * 3600
                        });
                    (cd, due)
                };
                ui.set_countdown_text(SharedString::from(cd));
                if should_auto_refresh {
                    logger::info("定时自动刷新触发");
                    dispatch_enable(&ui, &state, &tx, &cancel, true);
                }
            },
        );
        std::mem::forget(tick);
    }

    // --- 60 秒 GitHub 更新检查调度 ---
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let ui_w = ui.as_weak();
        let update_timer = slint::Timer::default();
        update_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(60),
            move || {
                let due = {
                    let s = state.lock().unwrap();
                    s.config.update_check_interval_hours > 0
                        && !s.update_checking
                        && !s.update_downloading
                        && s.last_update_check_at.is_none_or(|t| {
                            t.elapsed().as_secs()
                                >= s.config.update_check_interval_hours as u64 * 3600
                        })
                };
                if due {
                    if let Some(ui) = ui_w.upgrade() {
                        spawn_update_check(&ui, &state, &tx, false);
                    }
                }
            },
        );
        std::mem::forget(update_timer);
    }

    // --- 10 秒 Auto 主题跟随系统 ---
    {
        let state = app_state.clone();
        let ui_w = ui.as_weak();
        let theme_timer = slint::Timer::default();
        theme_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(10),
            move || {
                if state.lock().unwrap().theme_mode == ThemeMode::Auto {
                    if let Some(ui) = ui_w.upgrade() {
                        apply_theme(&ui, ThemeMode::Auto);
                    }
                }
            },
        );
        std::mem::forget(theme_timer);
    }

    // --- 提权重启自动续接 ---
    if let Some(act) = cli.action {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        let once = slint::Timer::default();
        once.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(350),
            move || {
                let Some(ui) = ui_w.upgrade() else { return };
                logger::info(format!("提权后自动续接：{act}"));
                match act.as_str() {
                    "enable" => dispatch_enable(&ui, &state, &tx, &cancel, false),
                    "disable" | "restore" => {
                        dispatch_disable_or_restore(&ui, &state, &tx, &cancel, &act)
                    }
                    "clean" => dispatch_cleanup_temps(&ui, &state, &tx, &cancel),
                    "service-on" => {
                        let _ = apply_service_setting(&ui, &state, true);
                    }
                    "service-off" => {
                        let _ = apply_service_setting(&ui, &state, false);
                    }
                    _ => {}
                }
            },
        );
        std::mem::forget(once);
    }

    // --- 实时链路守护线程 ---
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        link_watch::spawn(tx, move || {
            let s = state.lock().unwrap();
            link_watch::WatchInput {
                enabled: s.config.link_watch_enabled && !win32::service::is_running(),
                interval_ms: s.config.link_watch_interval_ms as u64,
                timeout_ms: s.config.link_watch_timeout_ms as u64,
                strict_tls: s.config.strict_tls_verify,
                tls_fallback: s.config.tls_failure_fallback,
                is_admin: s.is_admin,
                candidates: s.raw_pairs.clone(),
                test_timeout_secs: s.config.test_timeout_secs,
            }
        });
    }

    // --- 每次启动自动检查一次 GitHub 更新 ---
    let auto_check_start = app_state.lock().unwrap().config.auto_check_update_on_start;
    if auto_check_start {
        logger::info("启动自动检查 GitHub 更新");
        spawn_update_check(&ui, &app_state, &svc_tx, false);
    } else {
        app_state.lock().unwrap().last_update_check_at = Some(Instant::now());
    }

    // --- 每次启动自动刷新节点列表、测速并实测五条链路 ---
    {
        let state = app_state.clone();
        let tx = svc_tx.clone();
        let cancel = cancel_token.clone();
        let ui_w = ui.as_weak();
        let probe = slint::Timer::default();
        probe.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(1_500),
            move || {
                if let Some(ui) = ui_w.upgrade() {
                    spawn_auto_probe(&ui, &state, &tx, &cancel);
                }
            },
        );
        std::mem::forget(probe);
    }

    let _ = ui.run();
}
