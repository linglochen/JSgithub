# JSgithub

**JSgithub** 是一款面向 Windows 10/11 的 GitHub 加速器：用 Rust + Slint 编写，单 exe、无控制台黑窗、原生 Win32 托盘。它通过 **hosts 直连优选**、**Git 镜像透明加速**、**下载直链生成** 三条通道，尽量让 GitHub 网页、`git clone/pull` 和 Release 下载都更顺畅。

[![Release](https://img.shields.io/github/v/release/linglochen/JSgithub?display_name=tag)](https://github.com/linglochen/JSgithub/releases)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11-2f6feb)](https://github.com/linglochen/JSgithub/releases)
[![Rust](https://img.shields.io/badge/Rust-2021-000000?logo=rust)](https://www.rust-lang.org/)
[![Slint](https://img.shields.io/badge/Slint-1.19-2379F4)](https://slint.dev/)
[![License](https://img.shields.io/badge/license-MIT-2ea44f)](LICENSE)

![JSgithub 主界面](docs/screenshot.png)

---

## 功能

- **一键 hosts 加速**：多源聚合 + DoH 实时解析，TCP 443 延迟测速、TLS 证书校验、真实下行测速，按域名选出可用 IP 写入系统 hosts。
- **实时链路守护（默认开启）**：后台以低优先级线程按毫秒级间隔探测当前 hosts 链路；发现超时、拒绝或 TLS 干扰后，自动从内置官方 IP 与本地候选中并发选优、校验并原子切换 hosts，刷新 DNS 后继续访问，无需手动操作。
- **全环境容错**：自动清理只读属性；原子替换失败时回退原地覆写；hosts 完全锁死时自动降级为 Git 镜像加速。失败不留 `.tmp` 残留。
- **Git 镜像加速**：自动测速并写入 `url.<mirror>.insteadOf`，保留 `pushInsteadOf` 让 push 仍走官方；修改前备份，失败自动回滚。
- **下载加速**：把 GitHub 仓库 / Release / Raw / Blob 链接转换为镜像直链；镜像测速会校验 ZIP 魔数，过滤“假 200”广告页。
- **GitHub 更新**：启动时自动检查一次 Release；设置中可配置运行期间自动检查间隔；状态栏提供「检查更新」；直连失败时自动切换到可用加速链路，下载 exe 后自动替换并重启。
- **岚乔 UI**：浅色/深色/跟随系统三态主题，5 页导航、5 列节点表、搜索/排序/列宽拖拽、整窗拖放导入、系统托盘常驻。
- **便携**：默认把配置、日志、候选清单放在 exe 同目录；目录不可写时自动落到 `%LOCALAPPDATA%\LanQiao\JSgithub`。

---

## 快速开始

1. 从 [Releases](https://github.com/linglochen/JSgithub/releases) 下载 `JSgithub.exe`。
2. 双击运行。首次启用 hosts 加速时，程序会按需弹出 UAC 提权确认。
3. 点击「一键加速」。如果 hosts 写入受安全软件拦截，程序会自动尝试 Git 镜像降级。
4. 加速生效后，实时链路守护默认开启；可在「偏好设置 → 实时链路守护」调整探测间隔/超时或关闭。
5. 不想改 hosts 时，可在「节点管理 / 下载加速 / 偏好设置」中使用免提权的 Git 镜像与下载直链功能。

> 程序退出默认保留已写入的 hosts 加速，可在「偏好设置 → 运行与托盘」中关闭。
> 首次写入前会备份原 hosts 到 `C:\Windows\System32\drivers\etc\hosts.github_backup`。
> 自动切换 hosts 需要管理员权限；普通权限运行时守护只提示一次，不探测、不改写 hosts。

---

## 更新机制

- **启动检查**：每次启动自动请求 GitHub Releases API，检查是否有新版本。
- **定时检查**：默认每 24 小时检查一次；可在「偏好设置 → GitHub 更新」中修改间隔（0 = 仅启动时检查）。
- **手动检查**：底部状态栏左侧「检查更新」按钮，或设置页「立即检查」。
- **链路回退**：检查更新优先直连 `api.github.com`；直连超时或返回异常时，自动改用 gh-proxy 等加速链路。exe 下载同样支持直连 + 多镜像轮询，并校验文件大小与 PE 魔数。
- **一键更新**：发现新版本后可下载 Release 中的 `JSgithub.exe`，程序会生成替换脚本，退出后自动覆盖旧 exe 并重启。
- **兜底**：如果 Release 没有 exe 资产或下载失败，可直接打开 GitHub 发布页手动下载。

![检查更新](docs/update-check.png)

更新检查只访问 GitHub Releases API 及其公开加速镜像，不会上传任何本地数据。

---

## 从源码构建

环境要求：Windows 10/11、Rust stable（MSVC toolchain）、Git。

```powershell
git clone https://github.com/linglochen/JSgithub.git
cd JSgithub
cargo build --release --offline
# 产物：target\release\JSgithub.exe
```

首次构建如果本地没有依赖缓存，去掉 `--offline`：

```powershell
cargo build --release
```

运行测试：

```powershell
cargo test
```

发布新版本：

```powershell
git tag v1.1.0.1
git push origin v1.1.0.1
```

推送到 `v*` tag 后，GitHub Actions 会自动在 Windows runner 上构建并把 `JSgithub.exe` 上传到对应 Release。

---

## 项目结构

```text
src/
├── main.rs              UI 粘合、Slint 回调、事件泵、定时器
├── state.rs             全局状态（表格、排序、列宽、更新状态）
├── core/
│   ├── config.rs        配置、默认源/镜像、数据目录
│   ├── logger.rs        文件轮转日志 + 内存环形缓冲
│   ├── fileio.rs        零残留安全写入（RAII + 原子替换 + 原地覆写）
│   ├── hosts.rs         系统 hosts 读写/备份/还原 + 候选清单
│   ├── link_watch.rs    实时链路守护：轮转探测、自动选优、原子切换
│   ├── network.rs       TCP/TLS/HTTPS 测速、多源拉取、DoH
│   ├── git_accel.rs     Git 镜像 insteadOf / pushInsteadOf
│   ├── proxy.rs         系统代理探测 + Git 代理开关
│   ├── download.rs      下载直链生成与镜像验真
│   ├── update.rs        GitHub Release 检查与便携版自更新
│   └── service.rs       业务编排与 ServiceEvent
├── win32/
│   ├── admin.rs         管理员检测、UAC 续接、单实例
│   ├── winpos.rs        窗口定位、图标、拖放、剪贴板
│   └── tray.rs          纯 Win32 系统托盘
ui/
└── window.slint         单文件 Slint UI
```

---

## 鸣谢

本项目在需求分析、问题定位和功能思路上参考了以下开源项目，特此致谢：

- **[898838605/GitHubAccelerator](https://github.com/898838605/GitHubAccelerator)**（v5.4.0）——原 Python 版 GitHub 加速器。JSgithub 使用 Rust + Slint 独立重写，并重点修复了原项目在只读 hosts、杀软拦截、失败残留 `.tmp` 等真实环境下的问题。感谢原作者的开源工作。
- [Slint](https://slint.dev/) —— 声明式 GUI 框架。
- [rustls](https://github.com/rustls/rustls) / [webpki-roots](https://github.com/rustls/webpki-roots) —— TLS 与根证书。
- [ureq](https://github.com/algesten/ureq) —— 轻量 HTTP 客户端。
- 以及 GitHub520、HelloGitHub hosts 等公开 hosts 源维护者。

---

## 说明

- 本项目仅用于学习、开发效率与网络连通性研究，请遵守所在地法律法规及 GitHub 服务条款。
- hosts 加速依赖第三方公开 IP 源与网络环境，无法保证任何时间、任何地区都可用。
- 本项目不是 GitHub 官方产品，与 GitHub, Inc. 无关联。

---

## License

本项目基于 MIT License 开源。详见 [LICENSE](LICENSE)。
