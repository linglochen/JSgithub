//! Rust 单一事实源状态层（5 列候选过滤/排序、Slint 1.19 绝对定位列预算、日志颗粒度与主题三态）

use crate::core::config::AppConfig;
use crate::core::download::MirrorProbeResult;
use crate::core::git_accel::GitMirrorStatus;
use crate::core::local_proxy::ProxyLogEntry;
use crate::core::network::{ConnectivityReport, ProbeResult, SpeedResult};
use crate::core::proxy::ProxyInfo;
use crate::core::update::{UpdateInfo, UpdateKind};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct CandidateRow {
    pub ip: String,
    pub domain: String,
    pub latency_ms: Option<u32>,
    pub latency_text: String,
    pub speed_kbps: Option<f64>,
    pub speed_text: String,
    /// 0=未测 1=高速(>=500KB/s) 2=中低速 3=失败
    pub speed_kind: i32,
    pub status_text: String,
    /// 0=未测 1=可用 2=不可用
    pub status_kind: i32,
    /// 是否为当前系统 hosts 正在生效的优选映射
    pub is_active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    Auto,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn from_str(s: &str) -> Self {
        match s {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::Auto,
        }
    }

    pub fn mode_index(self) -> i32 {
        match self {
            Self::Auto => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "主题: 自动",
            Self::Light => "主题: 浅色",
            Self::Dark => "主题: 深色",
        }
    }
}

pub struct AppState {
    pub config: AppConfig,
    pub is_admin: bool,
    pub theme_mode: ThemeMode,
    pub hosts_enabled: bool,
    pub hosts_count: usize,
    pub hosts_readonly: bool,
    pub degraded_git_only: bool,
    pub git_mirror: GitMirrorStatus,
    pub git_tuning_enabled: bool,
    pub proxy_info: ProxyInfo,
    pub git_proxy_enabled: bool,
    pub connectivity: ConnectivityReport,
    pub download_mirrors: Vec<MirrorProbeResult>,

    /// 原始候选列表
    pub raw_pairs: Vec<(String, String)>,
    /// 当前系统 hosts 加速段生效的 (ip, domain)
    pub active_hosts_pairs: HashSet<(String, String)>,
    /// IP -> 延迟测速缓存
    pub probe_cache: HashMap<String, ProbeResult>,
    /// (IP, Domain) -> 真实下载带宽缓存
    pub speed_cache: HashMap<(String, String), SpeedResult>,
    /// 过滤和排序后的可见行
    pub visible_rows: Vec<CandidateRow>,
    pub search_query: String,
    pub sort_col: i32, // -1=默认 0=IP 1=域名 2=延迟 3=下载速度 4=状态
    pub sort_asc: bool,
    pub selected_row: i32,

    /// Slint 1.19 绝对定位 5 列（IP / 域名 / 延迟 / 下载速度 / 状态）
    pub col_base_w: [f32; 5],
    pub col_vis: [bool; 5],
    pub table_viewport_w: f32,

    /// 日志显示颗粒度：0=DEBUG 1=INFO 2=ERROR
    pub log_filter: i32,
    pub last_log_seq: u64,

    /// 操作状态与定时刷新追踪
    pub op_running: bool,
    pub last_refresh_at: Option<Instant>,
    pub pending_elevate_action: String,

    /// GitHub 本地加速代理
    pub proxy_running: bool,
    pub proxy_status_text: String,
    pub proxy_logs: Vec<ProxyLogEntry>,
    pub proxy_log_view: i32,
    pub proxy_auto_scroll: bool,
    pub proxy_detail: Option<ProxyLogEntry>,
    pub api_timeout_count: u32,
    pub api_rate_limit_count: u32,

    /// GitHub 更新检查/下载状态
    pub update_checking: bool,
    pub update_downloading: bool,
    pub last_update_check_at: Option<Instant>,
    pub pending_update: Option<UpdateInfo>,
    /// 已下载、等待用户确认“是否删除旧版本”的单文件更新包
    pub pending_update_file: Option<PathBuf>,
    /// 与已下载更新包绑定的形态，避免检查结果变化后误用替换方式
    pub pending_update_kind: Option<UpdateKind>,

    /// 启动/重新打开界面时自动刷新节点与实测数据的节流时间
    pub last_auto_probe_at: Option<Instant>,
    pub auto_probe_running: bool,
}

impl AppState {
    pub fn new(config: AppConfig, is_admin: bool) -> Self {
        let theme_mode = ThemeMode::from_str(&config.theme_mode);
        let init_filter = if config.debug_logging { 0 } else { 1 };
        Self {
            config,
            is_admin,
            theme_mode,
            hosts_enabled: false,
            hosts_count: 0,
            hosts_readonly: false,
            degraded_git_only: false,
            git_mirror: GitMirrorStatus::default(),
            git_tuning_enabled: false,
            proxy_info: ProxyInfo::default(),
            git_proxy_enabled: false,
            connectivity: ConnectivityReport {
                summary: "未检测".to_string(),
                level: 0,
                github_detail: "—".to_string(),
                raw_detail: "—".to_string(),
                overall: "—".to_string(),
                proxy_detail: "—".to_string(),
                tested_at: "—".to_string(),
                proxy_enabled: false,
                links: Vec::new(),
            },
            download_mirrors: Vec::new(),
            raw_pairs: Vec::new(),
            active_hosts_pairs: HashSet::new(),
            probe_cache: HashMap::new(),
            speed_cache: HashMap::new(),
            visible_rows: Vec::new(),
            search_query: String::new(),
            sort_col: -1,
            sort_asc: true,
            selected_row: -1,
            col_base_w: [168.0, 310.0, 108.0, 146.0, 118.0],
            col_vis: [true, true, true, true, true],
            table_viewport_w: 980.0,
            log_filter: init_filter,
            last_log_seq: 0,
            op_running: false,
            last_refresh_at: None,
            pending_elevate_action: String::new(),
            proxy_running: false,
            proxy_status_text: "未启用".to_string(),
            proxy_logs: Vec::new(),
            proxy_log_view: 0,
            proxy_auto_scroll: true,
            proxy_detail: None,
            api_timeout_count: 0,
            api_rate_limit_count: 0,
            update_checking: false,
            update_downloading: false,
            last_update_check_at: None,
            pending_update: None,
            pending_update_file: None,
            pending_update_kind: None,
            last_auto_probe_at: None,
            auto_probe_running: false,
        }
    }

    pub fn push_proxy_log(&mut self, entry: ProxyLogEntry) {
        if entry.api_kind == 1 {
            self.api_timeout_count = self.api_timeout_count.saturating_add(1);
        } else if entry.api_kind == 2 {
            self.api_rate_limit_count = self.api_rate_limit_count.saturating_add(1);
        }
        self.proxy_logs.push(entry);
        let limit = self.config.proxy_log_limit.clamp(50, 5_000);
        if self.proxy_logs.len() > limit {
            let overflow = self.proxy_logs.len() - limit;
            self.proxy_logs.drain(..overflow);
        }
    }

    pub fn rebuild_visible_rows(&mut self) {
        let q = self.search_query.trim().to_ascii_lowercase();
        let mut rows: Vec<CandidateRow> = self
            .raw_pairs
            .iter()
            .map(|(ip, domain)| {
                let (latency_ms, latency_text, status_text, status_kind) =
                    match self.probe_cache.get(ip) {
                        Some(ProbeResult {
                            latency_ms: Some(ms),
                            ..
                        }) => (Some(*ms), format!("{ms} ms"), "可用".to_string(), 1),
                        Some(ProbeResult {
                            latency_ms: None,
                            reason,
                        }) => (
                            None,
                            "—".to_string(),
                            reason.clone().unwrap_or_else(|| "失败".to_string()),
                            2,
                        ),
                        None => (None, "—".to_string(), "未测".to_string(), 0),
                    };

                let (speed_kbps, speed_text, speed_kind) =
                    match self.speed_cache.get(&(ip.clone(), domain.clone())) {
                        Some(SpeedResult {
                            speed_kbps: Some(kbps),
                            ..
                        }) => {
                            let kind = if *kbps >= 500.0 { 1 } else { 2 };
                            (Some(*kbps), SpeedResult::format_speed(*kbps), kind)
                        }
                        Some(SpeedResult {
                            speed_kbps: None,
                            reason,
                            ..
                        }) => (
                            None,
                            reason.clone().unwrap_or_else(|| "失败".to_string()),
                            3,
                        ),
                        None => (None, "—".to_string(), 0),
                    };

                let is_active = self
                    .active_hosts_pairs
                    .contains(&(ip.clone(), domain.to_ascii_lowercase()));

                CandidateRow {
                    ip: ip.clone(),
                    domain: domain.clone(),
                    latency_ms,
                    latency_text,
                    speed_kbps,
                    speed_text,
                    speed_kind,
                    status_text,
                    status_kind,
                    is_active,
                }
            })
            .filter(|r| {
                if q.is_empty() {
                    true
                } else {
                    r.ip.to_ascii_lowercase().contains(&q)
                        || r.domain.to_ascii_lowercase().contains(&q)
                        || r.status_text.to_ascii_lowercase().contains(&q)
                        || r.speed_text.to_ascii_lowercase().contains(&q)
                }
            })
            .collect();

        if self.sort_col >= 0 {
            let asc = self.sort_asc;
            rows.sort_by(|a, b| {
                let ord = match self.sort_col {
                    0 => cmp_ip(&a.ip, &b.ip),
                    1 => a.domain.cmp(&b.domain),
                    2 => {
                        let la = a.latency_ms.unwrap_or(u32::MAX);
                        let lb = b.latency_ms.unwrap_or(u32::MAX);
                        la.cmp(&lb)
                    }
                    3 => {
                        // 下载速度：默认降序排最快在前（asc=true 升序，asc=false 降序）
                        let sa = a.speed_kbps.unwrap_or(-1.0);
                        let sb = b.speed_kbps.unwrap_or(-1.0);
                        sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal)
                    }
                    4 => a
                        .status_kind
                        .cmp(&b.status_kind)
                        .then(a.status_text.cmp(&b.status_text)),
                    _ => std::cmp::Ordering::Equal,
                };
                if asc {
                    ord
                } else {
                    ord.reverse()
                }
            });
        }

        self.visible_rows = rows;
        if self.selected_row >= self.visible_rows.len() as i32 {
            self.selected_row = -1;
        }
    }

    pub fn col_headers(&self) -> [String; 5] {
        let base = ["IP 地址", "域名", "延迟", "下载速度", "状态"];
        let mut out = [
            base[0].to_string(),
            base[1].to_string(),
            base[2].to_string(),
            base[3].to_string(),
            base[4].to_string(),
        ];
        if (0..5).contains(&self.sort_col) {
            let arrow = if self.sort_asc { " ▲" } else { " ▼" };
            out[self.sort_col as usize].push_str(arrow);
        }
        out
    }

    /// 预算 Slint 1.19 绝对定位 5 列：多余视口宽度按黄金比例均衡分摊给各可见列，避免域名列大片空白
    pub fn compute_column_layout(&self) -> ([f32; 5], [f32; 5], f32) {
        let weights = [0.20f32, 0.36, 0.13, 0.17, 0.14];
        let mut real_w = [0.0f32; 5];
        for i in 0..5 {
            real_w[i] = if self.col_vis[i] {
                self.col_base_w[i].max(64.0)
            } else {
                0.0
            };
        }
        let sum: f32 = real_w.iter().sum();
        let vp = self.table_viewport_w.max(300.0);
        if sum < vp {
            let extra = vp - sum;
            let vis_w_sum: f32 = (0..5)
                .filter(|&i| self.col_vis[i])
                .map(|i| weights[i])
                .sum();
            if vis_w_sum > 0.0 {
                let mut added = 0.0f32;
                let last_vis = (0..5).rev().find(|&i| self.col_vis[i]);
                for i in 0..5 {
                    if !self.col_vis[i] {
                        continue;
                    }
                    if Some(i) == last_vis {
                        real_w[i] += (extra - added).max(0.0);
                    } else {
                        let share = (extra * (weights[i] / vis_w_sum)).round();
                        real_w[i] += share;
                        added += share;
                    }
                }
            }
        }
        let mut col_x = [0.0f32; 5];
        let mut acc = 0.0f32;
        for i in 0..5 {
            col_x[i] = acc;
            acc += real_w[i];
        }
        (col_x, real_w, acc.max(vp))
    }

    pub fn auto_fit_column(&mut self, col: usize) {
        if col >= 5 {
            return;
        }
        let header = ["IP 地址 ▲", "域名 ▲", "延迟 ▲", "下载速度 ▲", "状态 ▲"][col];
        let mut max_w = estimate_text_px(header) + 28.0;
        for row in self.visible_rows.iter().take(500) {
            let txt = match col {
                0 => &row.ip,
                1 => &row.domain,
                2 => &row.latency_text,
                3 => &row.speed_text,
                _ => &row.status_text,
            };
            max_w = max_w.max(estimate_text_px(txt) + 26.0);
        }
        self.col_base_w[col] = max_w.clamp(76.0, 560.0);
    }

    pub fn candidate_summary(&self) -> String {
        let total = self.raw_pairs.len();
        let shown = self.visible_rows.len();
        let ok = self
            .visible_rows
            .iter()
            .filter(|r| r.status_kind == 1)
            .count();
        let speed_cnt = self
            .visible_rows
            .iter()
            .filter(|r| r.speed_kbps.is_some())
            .count();
        let base = if self.search_query.trim().is_empty() {
            format!("{total} 节点 · {ok} 可用")
        } else {
            format!("筛选 {shown}/{total} · {ok} 可用")
        };
        if speed_cnt > 0 {
            format!("{base} · {speed_cnt} 已测网速")
        } else {
            base
        }
    }

    pub fn countdown_text(&self) -> String {
        let hours = self.config.refresh_interval_hours;
        if hours == 0 {
            return "自动刷新：关".to_string();
        }
        if !self.hosts_enabled {
            return format!("自动刷新：{hours}h");
        }
        let interval = hours as u64 * 3600;
        let elapsed = self
            .last_refresh_at
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(0);
        let remain = interval.saturating_sub(elapsed);
        let h = remain / 3600;
        let m = (remain % 3600) / 60;
        let s = remain % 60;
        format!("下次刷新 {h:02}:{m:02}:{s:02}")
    }
}

fn estimate_text_px(s: &str) -> f32 {
    let mut w = 0.0f32;
    for ch in s.chars() {
        w += if (ch as u32) >= 0x2E80 { 13.0 } else { 7.4 };
    }
    w
}

fn cmp_ip(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.parse::<IpAddr>(), b.parse::<IpAddr>()) {
        (Ok(ia), Ok(ib)) => ia.cmp(&ib),
        _ => a.cmp(b),
    }
}
