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
- **实时链路守护（默认开启）**：后台以低优先级线程按毫秒级间隔探测当前 hosts 链路；发现超时、拒绝或 TLS 干扰后，自动从内置官方 IP 与本地候选中并发选优、校验并原子切换 hosts，刷新 DNS 后继续访问，无需手动操作。任一条链路超时只切换该条 IP，不影响其他域名。
- **五链路并发实测**：一键并发测试 `github.com`、`api.github.com`、`raw.githubusercontent.com`、`codeload.github.com`、`github.githubassets.com`，自动切换或手动重新优选后同步刷新实测状态与测试时间。
- **全环境容错**：自动清理只读属性；原子替换失败时回退原地覆写；hosts 完全锁死时自动降级为 Git 镜像加速。失败不留 `.tmp` 残留。
- **Git 镜像加速**：自动测速并写入 `url.<mirror>.insteadOf`，保留 `pushInsteadOf` 让 push 仍走官方；修改前备份，失败自动回滚。
- **下载加速**：把 GitHub 仓库 / Release / Raw / Blob 链接转换为镜像直链；镜像测速会校验 ZIP 魔数，过滤“假 200”广告页。
- **GitHub 更新**：启动时自动检查一次 Release；设置中可配置运行期间自动检查间隔；状态栏提供「检查更新」；直连失败时自动切换到可用加速链路。便携版只下载 `JSgithub.exe` 单文件，安装版只下载 setup/MSI 安装包，两种形态不会串用更新资产。
- **启动即实测**：每次启动或从托盘重新打开界面，自动多源更新 IP 列表、对候选节点做延迟与真实下载测速，并并发实测五条核心链路，概览与节点表不再显示空数据。
- **GitHub 专属抗 SNI 加速代理（免证书）**：本地 `127.0.0.1` HTTP CONNECT 代理只处理 GitHub 域名，系统其他流量不受影响；内置免证书 **TLS ClientHello SNI 分片** 抗阻断、**首包 ServerHello 失败透明瞬切重试**与 **坏 IP 120 秒熔断冷却**；上游可选内置优选 IP、复用系统 HTTP/SOCKS 代理或自定义 HTTP/SOCKS5。通过内置 **`http://127.0.0.1:{port}/jsgithub_proxy.pac`** 提供标准 HTTP PAC（彻底规避现代 Windows/Chrome 禁用 `file://` PAC 的问题），停用/退出/卸载按备份精确还原系统代理。
- **双引擎一键加速（免提权也能畅通网页）**：管理员模式一键加速默认联动启用「Hosts 优选（HTTPS 首字节验真、拒绝写入毒丸 IP）+ 本地抗 SNI 代理」；普通权限无需提权即可一键启用「本地抗 SNI 代理 + HTTP PAC + Git 镜像」。
- **实时链路监测与连接日志**：链路超时立即切换节点，节点列表与实测状态实时刷新；诊断页连接日志记录应用名、URL、延迟、网速、结果，支持请求详情、一键到底、自动滚动与可拖拽滚动条。
- **并行测速与 API 观测**：延迟测试与真实下载测速同时进行并同时展示；GitHub API 超时/403/429 分类展示，超时与重试次数可在偏好设置调整。
- **管理员状态按钮**：左侧栏常驻；普通权限红色闪动「以管理员方式运行」，点击弹出 UAC 自动重启；管理员绿色「当前管理员模式」。
- **系统集成**：设置页可开启 `GithubJS` SYSTEM 守护服务与当前用户开机启动（写 HKCU Run 绝对路径）；关闭服务即停止并删除服务项、服务日志，关闭开机启动即删除启动项，无文件残留。
- **安装 / 便携双形态**：Release 同时提供便携 `JSgithub.exe`、`JSgithub-1.6.0.0.msi`、`Setup-1.6.0.0.exe`；两种形态统一把运行数据放在 `%LOCALAPPDATA%\JSgithub`，卸载自动停服务、删启动项、完整还原 hosts/Git/系统代理/PAC 并清理数据目录。MSI 与 setup 均带应用图标；setup 使用自定义 `HyperlinkTheme.xml` 指定窗口/任务栏图标，界面左上角显示 JSgithub 标识，不再出现黑块或未知程序图标。
- **数据加密**：配置文件（config、节点清单、Git/WinINET 备份、访问记录、服务状态）统一使用 AES-256-CBC 加密，并携带 SHA1 + MD5 双摘要校验；v1.2 明文数据首次运行自动迁移升级。
- **GitHub 访问记录**：自动识别本机所有主流浏览器（Chrome / Edge / Firefox / Brave / Opera / Vivaldi / 360 / QQ / UC / 搜狗 / 华为等 Chromium 与 Firefox 内核），只筛选可加速的 GitHub 域名并记录访问时间、浏览器、标题、链接与次数；本机保存、可清空，卸载时一并删除。
- **岚乔 UI**：浅色/深色/跟随系统三态主题，6 页导航、5 列节点表、搜索/排序/列宽拖拽、整窗拖放导入、系统托盘常驻；加速生效时概览页闪电图标持续闪动。
- **退出点星**：退出时提示前往 GitHub 点 Star，可直接打开项目页；选择「永久不再提示」后写入加密配置，后续退出不再展示。
- **便携**：配置、日志、候选与备份统一放在 `%LOCALAPPDATA%\JSgithub`（`config`/`log`/`data`/`runtime` 分类），不污染 exe 目录。

---

## 快速开始

1. 从 [Releases](https://github.com/linglochen/JSgithub/releases) 下载 `JSgithub.exe`（便携版）、`JSgithub-1.6.0.0.msi` 或 `Setup-1.6.0.0.exe`（安装版）。
2. 双击运行。首次启用 hosts 加速时，程序会按需弹出 UAC 提权确认。
3. 点击「一键加速」。如果 hosts 写入受安全软件拦截，程序会自动尝试 Git 镜像降级。
4. 加速生效后，实时链路守护默认开启；可在「偏好设置 → 实时链路守护」调整探测间隔/超时或关闭。
5. 不想改 hosts 时，可在「节点管理 / 下载加速 / 偏好设置」中使用免提权的 Git 镜像与下载直链功能。
6. 普通权限时左侧栏显示红色闪动「以管理员方式运行」，点击即可 UAC 重启；管理员下显示绿色「当前管理员模式」。
7. 需要后台守护或开机启动时，在「偏好设置 → 系统集成」打开 `GithubJS` 服务或开机启动。

> 本地交付版本放在项目根目录 `交付/`：`JSgithub-1.6.0.0.exe`（单文件）、`JSgithub-1.6.0.0.msi`、`Setup-1.6.0.0.exe`、`SHA256SUMS.txt` 与 `交付说明.txt`。`target/release_assets` 等旧构建目录不再作为交付入口。

> 程序退出默认保留已写入的 hosts 加速，可在「偏好设置 → 运行与托盘」中关闭。
> 首次写入前会备份原 hosts 到 `C:\Windows\System32\drivers\etc\hosts.github_backup`。
> 自动切换 hosts 需要管理员权限；普通权限运行时守护只提示一次，不探测、不改写 hosts。
> 安装版由 MSI 写入 HKLM 安装标记；安装版与便携版的数据目录统一为 `%LOCALAPPDATA%\JSgithub`。卸载会停止并删除 `GithubJS` 服务、删除开机启动项、完整还原 hosts/Git/系统代理/PAC 并清理数据目录。
> 「访问记录」自动读取本机所有主流浏览器本地历史中的 GitHub 相关链接，数据仅保存在本机。

---

## 系统集成与卸载

### 管理员模式

- 左侧栏状态按钮实时反映当前权限：普通权限为红色闪动「以管理员方式运行」，点击后通过 UAC 以 `--elevated --action admin` 重启；管理员为绿色「当前管理员模式」。
- 修改系统 hosts、安装/删除服务、全量还原等操作必须管理员；免提权的 Git 镜像、下载直链、访问记录等功能不受影响。

### GithubJS 守护服务

- 「偏好设置 → 系统集成」可开启/关闭 `GithubJS` 服务；开启后由 Windows 服务管理器以 `LocalSystem` 自动启动，设置 `AUTO_START`，开机即后台守护 hosts。
- 服务进程以 `--service --config <配置> --candidates <候选>` 运行，复用同一套实时链路守护逻辑，状态写入 `service_status.json`。
- 关闭服务：停止 → 删除服务项 → 删除 `service.log`、`service_status.json`、`service_boot_error.log`；不残留服务注册表项或服务文件。

### 开机启动

- 开启后写入 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`，值为当前 exe 的绝对路径（带引号）；关闭即删除该值。
- 启动项只指向 exe，不复制任何文件；移动/更新 exe 后启动时会自动校正为新绝对路径。

### 安装与完美卸载

| 形态 | 文件 | 行为 |
|------|------|------|
| 便携版 | `JSgithub.exe` | 配置/日志/候选/备份统一在 `%LOCALAPPDATA%\JSgithub`，AES-256 加密 |
| MSI | `JSgithub-1.6.0.0.msi` | per-machine 安装到 `C:\Program Files\JSgithub`，写 HKLM 安装标记；用户数据仍在 `%LOCALAPPDATA%\JSgithub` |
| 安装引导 | `Setup-1.6.0.0.exe` | WiX Burn 引导，内嵌 MSI，双击安装/卸载 |

卸载流程：关闭正在运行的 JSgithub → 停止并删除 `GithubJS` 服务 → 删除 HKCU 开机启动项 → 停止本地加速代理与链路守护 → 还原 hosts（存在备份时）→ 还原 Git 镜像/代理/调优 → 按备份还原系统代理/PAC → 删除配置、日志、候选、各类备份与 `visit_history.json` → 用户令牌动作清理当前用户数据，SYSTEM 动作跨用户清理 ProgramData/AppData 旧目录 → MSI 删除 Program Files 文件、快捷方式与 HKLM 安装标记。升级安装不会触发数据清理，配置与备份会保留。

---

## 更新机制

- **启动检查**：每次启动自动请求 GitHub Releases API，检查是否有新版本。
- **定时检查**：默认每 24 小时检查一次；可在「偏好设置 → GitHub 更新」中修改间隔（0 = 仅启动时检查）。
- **手动检查**：底部状态栏左侧「检查更新」按钮，或设置页「立即检查」。
- **链路回退**：检查更新优先直连 `api.github.com`；直连超时或返回异常时，自动改用 gh-proxy 等加速链路。更新包下载同样支持直连 + 多镜像轮询，并按类型校验文件大小与 PE / MSI 魔数。
- **通道隔离**：便携版只认 Release 中的 `JSgithub.exe`；安装版只认 `*-setup.exe` 或 `.msi`。安装版不会下载便携 exe 覆盖 Program Files，便携版也不会误跑安装器。
- **便携单文件更新**：下载完成后弹窗询问“是否删除旧版本”。选“是”直接覆盖当前 `JSgithub.exe`，不保留旧文件；选“否”先把旧版本备份为 `JSgithub.exe.old` 再替换。开启 `GithubJS` 守护服务时，会先停服并等待文件释放，替换成功后自动恢复服务。
- **安装版更新**：下载 setup.exe 或 MSI 后，程序退出并启动安装器，由 MSI 的 MajorUpgrade 完成覆盖安装，配置与数据保留。
- **兜底**：如果 Release 没有当前形态对应的资产或下载失败，可直接打开 GitHub 发布页手动下载。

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
git tag v1.5.0.1
git push origin v1.5.0.1
```

推送到 `v*` tag 后，GitHub Actions 会在 Windows runner 上构建并上传 `JSgithub.exe` 便携版、`JSgithub-<版本>.msi` 与 `JSgithub-<版本>-setup.exe` 到对应 Release。

---

## 项目结构

```text
src/
├── main.rs              UI 粘合、Slint 回调、事件泵、定时器、卸载清理
├── state.rs             全局状态（表格、排序、列宽、更新状态）
├── core/
│   ├── config.rs        配置、默认源/镜像、数据目录、安装版识别
│   ├── logger.rs        文件轮转日志 + 内存环形缓冲
│   ├── fileio.rs        零残留安全写入（RAII + 原子替换 + 原地覆写）
│   ├── hosts.rs         系统 hosts 读写/备份/还原 + 候选清单
│   ├── link_watch.rs    实时链路守护：轮转探测、自动选优、原子切换、切换后测速
│   ├── network.rs       TCP/TLS/HTTPS 测速、五链路并发诊断、多源拉取、DoH
│   ├── git_accel.rs     Git 镜像 insteadOf / pushInsteadOf
│   ├── proxy.rs         系统代理探测 + Git 代理开关
│   ├── download.rs      下载直链生成与镜像验真
│   ├── update.rs        GitHub Release 检查与便携版自更新
│   ├── service.rs       业务编排与 ServiceEvent
│   ├── service_runtime.rs  GithubJS SYSTEM 服务运行时与配置热重载
│   └── visit_history.rs 全浏览器 GitHub 访问记录（Chromium + Firefox 内核）
├── win32/
│   ├── admin.rs         管理员检测、UAC 续接、单实例
│   ├── service.rs       SCM 安装/更新/启动/停止/删除/状态
│   ├── startup.rs       HKCU Run 开机启动
│   ├── winpos.rs        窗口定位、图标、拖放、剪贴板
│   └── tray.rs          纯 Win32 系统托盘
ui/
└── window.slint         单文件 Slint UI
installer/
├── Product.wxs          WiX MSI 定义
├── Bundle.wxs           WiX Burn setup.exe 定义
└── HyperlinkTheme.xml   Burn 安装界面主题（窗口图标修复）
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
