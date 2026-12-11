# 岚乔 GitHub 加速器演进史与坑点档案

> 本文件按 `project-mandatory-workflow` 阶段⑤规范实时维护，记录自项目启动以来的每一次关键变更与踩坑排障历程。

---

## 一、演进日志

## [2026-12-02] 变更 1：项目立项、原源码深度诊断与落地版 PRD 冻结
- **变更类型**：重构 / 范围冻结
- **触发原因**：用户要求基于 `898838605/GitHubAccelerator v5.4.0` 源码修复 `hosts` 写入 `WinError 5` 报错与不合理设计，在 `D:\zcod\GIThubjiasu` 使用 Rust + Slint 1.19 按岚乔 UI 标准 v1.7 完全重构，核心目标「无论什么环境下，都能实现一键加速」且失败绝对不留缓存垃圾。
- **改了什么**：创建并冻结 `docs/PRD.md`（七章节落地版，通过六项自检），初始化 `docs/EVOLUTION.md`。
- **影响面**：确立完整项目架构、四级容错一键加速链路、方案 A 岚乔 Slint 布局及 `D:\zcod\GIThubjiasu` 目录结构树。
- **回归验证**：PRD 已对照 `prd-template.md` 六项自检及岚乔 UI 标准 v1.7 / zhufang-slint v1.0 全部核验通过。

## [2026-12-02] 变更 2：Rust + Slint 1.19.1 核心架构与岚乔 UI 全量落地
- **变更类型**：新增功能 / 重构
- **触发原因**：阶段③编码实现（严格对照冻结 PRD 与岚乔 UI 标准 v1.7 / zhufang-slint v1.0）
- **改了什么**：
  - 构建配置：`Cargo.toml`（锁定 `slint = "1.19.0"` + `renderer-software` + release LTO）、`build.rs`（嵌入 `assets/lanqiao.ico` 与岚乔版本资源）；
  - 核心引擎：`src/core/{fileio,hosts,network,git_accel,download,proxy,config,logger,service}.rs`（零残留 RAII 守卫、只读属性剥离、原子替换→原地覆写→自动降级 Git 镜像四级容错）；
  - Win32 集成：`src/win32/{admin,winpos,tray}.rs`（单实例、UAC 续接、run() 前中心上移 4% 定位、150ms 主线程 Timer 装图标与文件拖放子类、纯 Win32 系统托盘）；
  - UI 与粘合：`ui/window.slint`（单文件岚乔令牌/绝对定位表格/5 个模态弹窗/全居中关于页）、`src/state.rs`、`src/main.rs`。
- **影响面**：完成项目全部 P0/P1 功能落地。
- **回归验证**：`cargo check --offline` 首次 0 错误通过；随后消除全部 3 处 Slint 1.19 弃用属性（`viewport-*` → `content-*`）与 6 处 Rust 警告，补充 `fileio` 只读覆写/零残留与 `hosts` 字节无损/白名单单元测试。

## [2026-12-02] 变更 3：Release 打包四查与实机启动探针验收通过
- **变更类型**：回归验证
- **触发原因**：阶段③出口闸门自检（岚乔打包四查 + 运行时探针验证）
- **改了什么**：构建 `target/release/lq-github-accel.exe` 并输出至 `D:\zcod\GIThubjiasu\lq-github-accel.exe`（11.74 MB）。
- **影响面**：无代码变更，验证交付产物完全达标。
- **回归验证**：
  - 单元测试 `cargo test --offline`：4/4 通过，0 警告；
  - PE 校验：`Subsystem = 2 (Windows GUI)` 无黑窗；`CompanyName = 岚乔`、`FileDescription = 岚乔 GitHub 加速器`、`LegalCopyright = Copyright © 2026 岚乔. All rights reserved.`、`OriginalFilename = lq-github-accel.exe`、`FileVersion = 1.0.0.0`；
  - 实机启动探针：`Title=[岚乔 GitHub 加速器]`、`W=1196 H=779`、`Pos=(370,105)`（精准中心上移 4%）、`SendMessage(0x8001) == 0x50524F42`（Win32 文件拖放子类健康）、托盘隐藏窗 `LanQiaoGitHubAccelTrayWnd` 就绪。

## [2026-12-02] 变更 4：用户实机验收反馈三项精修（艺术字 G 图标 / 按钮居中修复 / 闪电闪动动画）
- **变更类型**：修改行为 / 修 bug
- **触发原因**：用户实机验收截图反馈：① 应用图标内部白色方框改为艺术字 G 居中；② 顶部「设置」及「✓ Git 镜像」因字体缺失 Unicode 符号呈空白占位导致文字右偏；③ 点击开始加速时闪电图标需闪动。
- **改了什么**：
  - `assets/lanqiao.ico`：重绘 7 尺寸（16/24/32/48/64/128/256）4× 超采样岚乔蓝渐变圆角图标，内嵌立体白色 Georgia Bold 艺术字 `G` 严格几何居中；
  - `ui/window.slint`：去除软件渲染器下缺字的 `⚙`/`✓`/`🧹` 字符；为 `LqButton` 增加 `active` 矢量绿点高亮与严格居中布局；新增 `AccelButton` 含纯 Slint `Path` 矢量闪电图标及 `opacity`/`fill` 脉冲闪动动画；
  - `src/main.rs`：新增 `accel_running`/`bolt_flash` 状态联动与 240ms 轻量闪烁定时器（仅加速执行期间触发，静止零开销）。
- **影响面**：图标资源与顶部工具栏/加速条交互呈现。
- **回归验证**：`cargo build --release --offline` 0 警告编译通过并更新 `D:\zcod\GIThubjiasu\lq-github-accel.exe`，实机探针启动验证 `Title=[岚乔 GitHub 加速器]`、`Probe=0x50524F42` 通过。

## [2026-12-02] 变更 5：全面重构现代化 UI 布局（左侧矢量导航轨 + Hero 仪表盘 + 自绘现代开关）
- **变更类型**：重构 / UI 升级
- **触发原因**：用户反馈沿用原版平铺堆砌按钮的布局不够美观直观，要求按现代桌面设计重新规划布局，做到逻辑清晰、一眼知道怎么操作、按钮与组件高度现代化，同时保持岚乔统一关于页不变。
- **改了什么**：
  - `ui/window.slint`：全新设计「左侧可拖宽 5 项纯矢量导航栏（概览加速 / 节点管理 / 下载加速 / 诊断日志 / 偏好设置）+ 右侧聚焦工作区 + 36px 底部状态栏」；首页打造大号 Hero 状态主控卡（56px 矢量闪电圆徽 + 40px 岚乔蓝大号主按钮 + 加速中双处闪电同步脉冲闪动）与三张等宽能力卡片；将原弹窗的下载链接与设置升级为整洁专属页；新增现代胶囊滑动开关 `LqSwitch` 替代原生 `CheckBox`；全界面图标纯 Slint `Path` 矢量绘制；
  - `src/main.rs`：同步新增 `hosts_enabled` 绑定与内嵌设置/下载页回调；
  - `docs/PRD.md`：同步刷新第二章页面结构定义，保持三文档一致。
- **影响面**：UI 交互体验全面升级，核心加速引擎与零残留逻辑 100% 保持不变。
- **回归验证**：`cargo build --release --offline` 0 错误 0 警告编译通过并更新 `D:\zcod\GIThubjiasu\lq-github-accel.exe`，实机探针验证窗口启动、尺寸定位与 `0x50524F42` 拖放子类全部通过。

## [2026-12-02] 变更 6：真实网络下载测速、日志 Debug 开关与颗粒度过滤、岚乔标准 v1.8（规则 16）同步落地
- **变更类型**：新增功能 / 规范升级 / UI 优化
- **触发原因**：用户要求：① 节点测速除延迟外增加真实网络下载速度（MB/s / KB/s）；② 诊断日志增加 Debug 开关与 `DEBUG / INFO / ERROR` 颗粒度切换；③ 将「避免不必要辅助标签与说明，让布局本身发挥解释作用」写入岚乔标准强制执行并落地本程序；④ 顺手修复切换节点页时表格右侧留白。
- **改了什么**：
  - 标准沉淀：升级 `E:\bul\ui-standard\README.md` 与 `lanqiao-ui/SKILL.md` 至 v1.8，新增硬性规则 16（界面自解释、零多余说明书）；
  - `src/core/network.rs` & `src/core/service.rs`：新增直连指定 IP + TLS SNI 载荷下载的 `measure_real_speed()` 与 4 并发 `test_real_speeds_concurrent()`，实测真实下行吞吐并边测边回传 UI；连通性诊断同步附带实测网速；
  - `src/core/logger.rs` & `src/core/config.rs`：新增 `LogLevel::Debug`、持久化 `debug_logging` 开关与 `filtered_text(0=DEBUG / 1=INFO / 2=ERROR)` 颗粒度过滤，在网络/TLS/真实测速全链路补充 `[DEBUG]` 埋点；
  - `src/state.rs`、`ui/window.slint`、`src/main.rs`：表格升级 5 列（新增可排序「下载速度」列），常驻工作区监听宽度彻底消除右侧留白；诊断日志顶栏新增现代分段胶囊 `[ DEBUG | INFO | ERROR ]` 与 `Debug 采集` 滑动开关；全界面按规则 16 精简冗余说明文案。
- **影响面**：节点测速、连通性诊断、日志系统与全页面精简体验。
- **回归验证**：`cargo build --release --offline` 0 错误 0 警告编译通过并更新 `D:\zcod\GIThubjiasu\lq-github-accel.exe`，实机探针验证 `Title=[岚乔 GitHub 加速器]`、`Probe=0x50524F42` 通过。

## [2026-12-02] 变更 7：全网实测扩充加速生态（7 源聚合 + DoH 无污染发现 + 7 活镜像/gitclone + jsDelivr Raw CDN + Git 传输调优）
- **变更类型**：新增功能 / 性能优化
- **触发原因**：用户要求全网寻找除原参考程序外的可用加速节点与加速方式，全面丰富与优化本程序。
- **改了什么**：
  - 全网 25+ 节点本机实测淘汰已失效/假 200 站点（如原版已超时的 `ghfast.top`、`ghproxy.net` 与返回 HTML 的假代理）；
  - `src/core/config.rs` & `src/core/hosts.rs`：扩展至 7 个实测存活 Hosts 在线源（GitHub520 / `hosts.gitcdn.top` / `ineo6` / `maxiaof` / 3×jsDelivr CDN）、7 个实测返回真实 ZIP 的高速下载镜像（`gh-proxy.org` 824ms 首选、`gh-proxy.com`、`gh-proxy.net`、`gh.dpik.top`、`hk.gh-proxy.com`、`gh.catmak.name`、`ghfile.geekertao.top`）及扩充全球 Azure/Fastly 官方兜底 IP；
  - `src/core/network.rs` & `src/core/service.rs`：升级为多源并发聚合拉取 + **AliDNS/DNSPod DoH 无污染实时发现引擎**（实测 15~50ms，15 个核心域名实时获取最新边缘 IP）；
  - `src/core/download.rs`：新增 ZIP `PK` 魔数验真拦截“假 200”广告/限流页；新增 **jsDelivr Fastly / CF 全球 CDN** 单文件 Raw/Blob 一键转换；
  - `src/core/git_accel.rs`：新增 `gitclone.com` 保底克隆通道与 **Git 协议级传输调优**一键开关（`HTTP/1.1` + 500MB `postBuffer` + 防弱网超时，含 JSON 备份可一键还原）；
  - `ui/window.slint` & `src/main.rs`：首页接入「传输调优」按钮、下载页接入可横向滚动镜像条与 jsDelivr CDN 按钮、设置页接入 DoH 开关。
- **影响面**：大幅扩展多通道可用率与节点优选池质量。
- **回归验证**：`cargo test --offline` 5/5 通过、`cargo build --release --offline` 构建成功并更新 `D:\zcod\GIThubjiasu\lq-github-accel.exe`，实机探针验证 `Title=[岚乔 GitHub 加速器]`、`Probe=0x50524F42` 通过。

## [2026-12-02] 变更 8：交付前终极视觉打磨（彩色日月主题图标 + 5 列黄金比例分摊 + 生效/速度/状态胶囊徽标）
- **变更类型**：UI 优化
- **触发原因**：用户确认可以交付，并提出最后两项收尾美化：① 主题切换按钮加入随模式变化的彩色太阳/月亮图标；② 域名列独占剩余宽度导致空白过多，优化表格视觉均衡与美观度。
- **改了什么**：
  - `ui/window.slint`：新增纯矢量彩色 `ThemeGlyph`（自动=金日+蓝月双拼、浅色=金橙太阳、深色=星月弯月）；表格「域名」列右侧为当前系统 hosts 生效节点显示蓝色 `生效` 微胶囊；「下载速度」与「状态」列升级为圆角语义胶囊徽标；
  - `src/state.rs` & `src/core/hosts.rs` & `src/main.rs`：将 5 列剩余视口宽度按 `[0.20, 0.36, 0.13, 0.17, 0.14]` 黄金比例均衡分摊，彻底消除域名列空旷感，并实时同步系统 hosts 生效映射标记。
- **影响面**：节点表格视觉与主题按钮外观。
- **回归验证**：`cargo build --release --offline` 0 错误 0 警告编译通过并更新 `D:\zcod\GIThubjiasu\lq-github-accel.exe`，实机探针验证 `Title=[岚乔 GitHub 加速器]`、`Probe=0x50524F42` 通过。

## [2026-12-04] 变更 9：更名 JSgithub、接入 GitHub Release 更新机制并发布开源仓库
- **变更类型**：新增功能 / 品牌更名 / 发布
- **触发原因**：用户要求上传 GitHub、项目更名为 `JSgithub`、在底部状态栏增加「检查更新」，并实现启动自动检查与可配置检查间隔；同时在项目说明中鸣谢 `898838605/GitHubAccelerator`。
- **改了什么**：
  - 品牌：`Cargo.toml` 包名改为 `jsgithub`、二进制改为 `JSgithub.exe`，窗口标题/侧栏/关于页/托盘/单实例互斥名/User-Agent/数据目录统一更名；Cargo 包版本 `1.0.0`，Windows 文件版本与界面显示统一为 `1.0.0.1`；
  - 更新引擎：新增 `src/core/update.rs`，通过 GitHub Releases API 获取最新 tag、更新说明与 exe 资产；语义化版本比较、HTTPS 下载、PE `MZ` 魔数校验、等待当前进程退出的 cmd 替换脚本与自动重启；
  - 更新调度：`ServiceEvent` 新增 `UpdateCheckDone / UpdateProgress / UpdateDownloadDone`；启动时自动检查一次，运行期间按设置间隔（默认 24h，0=仅启动）检查；状态栏左侧新增「检查更新」，设置页新增「GitHub 更新」卡片；
  - 项目说明：新增 `README.md`（功能、构建、更新机制、项目结构、鸣谢与免责声明）、`.gitignore`、`.github/workflows/release.yml`（`v*` tag 自动构建并上传 Release 资产）；
  - 许可证：新增 `LICENSE`（MIT），README 增加 License 章节；上游项目仅在鸣谢中保留链接；
  - 文档：PRD 更新为 V1.0.0.1，移除“不包含自动升级器”，补充更新机制范围。
- **影响面**：程序名称、发布产物名、更新入口、设置页与状态栏布局。
- **回归验证**：`cargo check --offline` 0 错误 0 警告；`cargo test --offline` 7/7 通过（新增 2 个版本比较测试）；`cargo build --release --offline` 构建成功；已发布 `v1.0.0.1` Release，实机状态栏「检查更新」返回“已是最新版本 v1.0.0.1”，Release 资产下载 SHA256 与本地构建一致。

## [2026-12-06] 变更 10：实时链路守护、自动切换与更新链路回退
- **变更类型**：新增功能 / 稳定性增强
- **触发原因**：用户要求默认开启实时通断探测，链路超时后自动切换可用链路，探测间隔可毫秒级配置且不影响机器性能；同时让自动更新走可用链路，规避更新失败。
- **改了什么**：
  - 新增 `src/core/link_watch.rs`：低优先级后台线程；核心域名（`github.com`、`api.github.com`、`codeload.github.com`、`raw.githubusercontent.com`、`objects.githubusercontent.com`、`github.githubassets.com`、`gist.github.com`）每轮必测，其余域名每次最多轮转 8 个；严格 TLS 开启时 `github.com` / `api.github.com` 额外做 TLS 握手识别假连通；失败后从内置官方 IP 与本地候选中 6 并发选优、校验，合并当前映射后原子重写 hosts 并刷新 DNS；未找到备选或写入失败进入 30 秒冷却；普通权限只提示一次，不反复刷状态栏。
  - `src/core/hosts.rs`：新增 `active_accel_map()`、`accel_pairs_in_order()` 与 hosts 写锁，自动切换与一键加速/还原串行化，同域名以 hosts 中首个映射为准。
  - `src/core/config.rs`：新增 `link_watch_enabled`（默认 `true`）、`link_watch_interval_ms`（默认 `1000`，范围 100~10000）、`link_watch_timeout_ms`（默认 `1000`，范围 100~5000），旧配置缺字段自动补默认值。
  - `src/core/service.rs` + `src/main.rs`：新增 `LinkFailover` / `LinkWatchNotice` 事件，事件泵同步状态栏、候选表与生效映射；设置保存即时生效；启动守护线程，退出时停止。
  - `src/core/update.rs`：检查更新改为直连优先，失败后依次尝试 `gh-proxy.com`、首选镜像与最多 5 条镜像；镜像返回 404 视为链路异常继续回退；exe 下载同样直连 + 多镜像轮询，保留大小与 `MZ` 校验。
  - `ui/window.slint`：偏好设置新增「实时链路守护」卡片（开关、探测间隔、超时），超时默认值同步为 1000ms。
  - 版本：Cargo 包版本 `1.1.0`，exe 文件/产品版本与界面显示统一 `1.1.0.1`；README、PRD 补充实时守护、更新回退与字段规范；重新生成设置页与关于页截图；顺手修复 5 处既有 clippy 告警。
- **影响面**：后台网络探测与 hosts 自动写入、设置页新增卡片、更新检查/下载链路、版本号与发布产物。
- **回归验证**：`cargo check` 0 错误；`cargo test` 14/14 通过（新增旧配置默认值、范围钳制、候选收集、核心域名轮转 4 项测试）；`cargo clippy --all-targets -- -D warnings` 0 告警；`cargo build --release --locked` 成功；PE `FileVersion/ProductVersion = 1.1.0.1`，本地构建 `13,190,144` 字节、SHA256 `561CED168F882359899D28C52CCD846F1A7A23145666B4A6E1D435FF3ED6A2CF`；GitHub Actions 发布资产同为 `13,190,144` 字节、SHA256 `B6DA26C376543CBD74E6332116C146BE60A650ED843E4379F95DA49C685F87C5`（构建环境差异）；设置页/关于页截图经 Slint 预览程序实拍核对。首次 Actions 发布因 tag 尚未可被 Release API 发现而失败，重跑失败任务后成功，资产 `digest` 与 Release 页面一致。受当前会话非管理员权限限制，真实 hosts 自动改写切换需提权后实测。

## [2026-12-07] 变更 11：管理员入口、GithubJS SYSTEM 服务、开机启动、MSI/setup 与五链路访问记录
- **变更类型**：新增功能 / 安装交付 / 视觉修复
- **触发原因**：用户要求非管理员时左侧栏显示红色闪动提权按钮、管理员显示绿色状态；新增 SYSTEM 守护服务 `GithubJS` 与开机启动；关闭后无残留；GitHub 同时提供 MSI、setup 与便携 exe；卸载与停用加速必须还原全部配置；自动/手动切换链路后同步测速并显示测试时间；主站与资源链路 3~5 条并发测速；记录浏览器中与 GitHub 加速相关的访问；修复托盘图标透明与 exe 左上角未知程序图标。
- **改了什么**：
  - 管理员入口：`ui/window.slint` 左侧栏新增状态按钮，普通权限红色 500ms 呼吸闪动「以管理员方式运行」，管理员绿色「当前管理员模式」；`main.rs` 调用 `admin::relaunch_as_admin("admin")` 发起 UAC 并退出当前实例，续接动作 `enable/disable/restore/clean/service-on/service-off`。
  - 服务与启动项：新增 `src/win32/service.rs`（SCM 安装/更新/启动/停止/删除/状态，`LocalSystem` + `AUTO_START`）、`src/core/service_runtime.rs`（`StartServiceCtrlDispatcherW`、控制处理器、配置热重载、复用 `link_watch`、写 `service_status.json`）、`src/win32/startup.rs`（HKCU Run 绝对路径写入/删除/校正）；设置页新增「系统集成」卡片，启动时自动校正；关闭服务删除服务项与 `service.log/service_status.json/service_boot_error.log`。
  - 安装交付：新增 `installer/Product.wxs`（WiX 5 per-machine MSI，Codepage 936，HKLM 安装标记，ProgramData ACL，快捷方式，`util:CloseApplication`，卸载自定义动作）与 `installer/Bundle.wxs`（Burn setup.exe）；`.github/workflows/release.yml` 增加 WiX 安装与 MSI/setup 构建、三资产上传。
  - 数据目录：`config.rs` 识别 HKLM `Mode=installed`，安装版数据落 `C:\ProgramData\LanQiao\JSgithub`，便携版仍优先 exe 同目录；`main.rs --action uninstall-cleanup` 停服务、删启动项、还原 hosts/Git 镜像/代理/调优、删配置/日志/备份/访问记录并清 ProgramData。
  - 测速：`network::run_connectivity_test()` 改为 5 条核心链路并发（`github.com`、`api.github.com`、`raw.githubusercontent.com`、`codeload.github.com`、`github.githubassets.com`）；`ConnectivityReport` 新增 `links`/`proxy_enabled` 与 `recompute_summary()`；自动切换后 `LinkSpeed` 更新对应链路与 `YYYY-MM-DD HH:MM:SS` 测试时间；手动「重新优选」完成后自动补做一次端到端测速。
  - 访问记录：新增 `src/core/visit_history.rs`（rusqlite bundled，只读复制浏览器 History/places.sqlite + `-wal/-shm`，自动识别 Chromium 内核 Edge、Chrome/Beta/Dev/Canary、Brave、Opera/GX、Vivaldi、360 安全/极速、QQ、UC、搜狗、华为、猎豹、傲游、百度、Yandex、Arc 等与 Firefox 内核 Firefox、LibreWolf、Waterfox、Pale Moon、SeaMonkey、Zen、Floorp、Mullvad、Tor 等，并浅层扫描未知浏览器数据目录；筛选 GitHub 相关加速域名，合并去重、最多 500 条、`visit_history.json` 本机保存）；UI 新增第 6 页「访问记录」，支持刷新、清空、点击行重新打开链接。
  - 图标修复：`winpos.rs` / `tray.rs` 原先用 `LoadIconW(inst, MAKEINTRESOURCE(2))`，读到的是单个图标资源而非图标组，导致窗口与托盘图标为空；改为资源 ID `1`（winresource 写入的 `GROUP_ICON` 名称）。
  - 版本：Cargo 包版本 `1.2.0`，exe 文件/产品版本与界面显示统一 `1.2.0.0`；PRD 增补功能 12 与五链路并发、测试时间验收点；README 增补系统集成、安装卸载、访问记录与三形态发布说明。
- **影响面**：左侧栏、设置页、诊断页/概览页实测卡片、新增访问记录页；SCM 服务与 HKCU 启动项；hosts/Git 全量还原；MSI/setup 打包；exe 与托盘图标。
- **回归验证**：`cargo check` 0 错误；`cargo test` 21 项全部通过；`cargo build --release` 成功（本地 15,170,560 B；CI 发布版 15,181,312 B，SHA256 `647B6868542C31689155C3B5BADB5B0D77B209EFFB9D8C192F9D230EAB3F19F7`）；发布 MSI 7,106,560 B（SHA256 `C896CD1BC571B2CE5E06E753418733812738D2A482C4A4CD49F8D9C57B3F2167`）、setup 7,959,433 B（SHA256 `0F32E557D47A3DB57E54519CC2FC3C510E83FC590E1B32AA78914EF758EC11BF`），MSI 管理安装解包出的 exe 哈希与发布 exe 一致，文件/产品版本均为 `1.2.0.0`。UI 实拍确认：非管理员红色闪动「以管理员方式运行」、5 链路并发实测（github/api/raw/codeload/assets 均带测试时间与延迟/速度）、诊断页 5 链路与代理状态、访问记录页自动识别 5 个浏览器共 129 条记录。GitHub Actions `release` 运行 47735826802 成功并上传三类资产。受当前会话权限限制，绿色管理员状态、服务安装/删除、hosts 自动切换与 MSI 安装卸载需管理员环境实测。

## [2026-12-09] 变更 12：GitHub 专属代理、实时连接日志、AppData 数据目录与 AES-256 配置加密
- **变更类型**：新增功能 / 安全加固 / 架构迁移 / 还原修复
- **触发原因**：用户要求 GitHub 访问走 hosts 或本地加速代理，代理绝不能影响系统其他流量；实测状态与节点列表实时更新；延迟与真实下载并行测速；连接日志展示应用名/URL/延迟/网速/结果并支持详情、自动滚动；API 超时与限流可观测可配置；运行数据统一放用户 AppData 的 `JSgithub`（配置 `config`、日志 `log`）；所有配置文件使用 AES256 + SHA1 + MD5；停用加速与卸载必须还原所有系统更改。
- **改了什么**：
  - 新增 `core/gh_domains.rs`：GitHub 域名判定、authority/URL 解析、GitHub-only PAC（非 GitHub 返回原静态代理或 DIRECT）。
  - 新增 `core/local_proxy.rs`：`127.0.0.1` HTTP CONNECT/HTTP 本地代理，仅接受 GitHub 域名；上游支持内置优选 IP、系统 HTTP/SOCKS 代理与自定义 HTTP/SOCKS5；连接失败自动换 IP；记录应用名（`GetExtendedTcpTable` + `QueryFullProcessImageNameW`）、URL、延迟、字节、均速、结果与详情；`ProxyLog` 事件实时推送 UI。
  - 新增 `core/wininet.rs`：应用 PAC 前备份 `ProxyEnable/ProxyServer/AutoConfigURL`，停用/退出/卸载精确还原；备份丢失且自身 PAC 生效时先清理再取快照，避免把自身 PAC 当原始配置。
  - 新增 `core/secure_store.rs`：`JSG1` 文件头 + AES-256-CBC 随机 IV + SHA1/MD5 双摘要 + PKCS#7；配置、Git/WinINET 备份、候选清单、访问记录、服务状态统一加密；旧明文兼容读取并在首次保存时升级。
  - 数据目录迁移：`config::data_dir()` 统一为 `%LOCALAPPDATA%\JSgithub`，分 `config/log/data/runtime` 四目录；首次运行从 ProgramData、旧 LanQiao 目录与 exe 同目录迁移并删除旧明文；PAC 放 `runtime` 供系统读取。
  - 停用全量还原：`dispatch_disable_or_restore` 先停链路守护，再由 `service::run_disable_or_restore` 依次还原 hosts、Git 镜像、Git 代理、本地代理、系统代理/PAC、Git 传输调优；`EngineStatusRefresh` 同步把代理状态刷回「未启用」。
  - 卸载：MSI 改为两条 deferred 自定义动作——用户令牌执行 `uninstall-cleanup`（还原 HKCU/Git/hosts 并删当前用户数据），SYSTEM 执行 `uninstall-sweep`（跨用户清理 ProgramData/AppData 旧目录）；`run_uninstall_cleanup` 增加 `local_proxy::stop_global()`，并清理新目录与旧便携目录。
  - UI：诊断页新增连接日志 `ListView`、详情弹窗、一键到底/自动滚动/清空/复制；设置页新增代理卡片、上游模式、PAC 开关、API 超时与重试；延迟与真实下载并行测速按钮。
  - 版本与发布：Cargo `1.3.0`，exe/界面 `1.3.0.0`；Release workflow 改为固定中文更新日志并上传 `JSgithub.exe`、`JSgithub-1.3.0.0.msi`、`JSgithub-1.3.0.0-setup.exe`。
- **影响面**：系统代理/PAC、hosts、Git 全局配置、本地代理、诊断页/设置页、MSI 卸载流程、数据目录与所有配置读写路径。
- **回归验证**：`cargo check` 0 错误；`cargo clippy --all-targets -- -D warnings` 0 告警；`cargo test` 37 项全部通过（新增加密回环、篡改拒绝、旧明文升级、PAC 分流、GitHub 域名判定、代理协议解析等）；`cargo fmt` 完成；`cargo build --release` 成功，本地 exe 15,830,528 B、SHA256 `CC4836107BEE7A2BB574D0124CED85306CF801C4C260BA65915A79A08501E6BD`，本地 MSI 7,286,784 B、setup 8,140,567 B。首次启动实拍确认数据目录迁移到 `%LOCALAPPDATA%\JSgithub`，`config/config.json`、`github_hosts.txt`、`visit_history.json`、`service_status.json` 文件头均为 `JSG1`，旧 ProgramData / LanQiao 目录已清除。GitHub Actions 运行 `48218581923` 成功并发布 `v1.3.0.0`：exe 15,845,376 B / SHA256 `79612b5b961b7dd3399c1076be2740fc9748c0f7983ff6415320d5d5c539a4bd`，MSI 7,286,784 B / SHA256 `1caefbb75c11b6222a9ce74e233e4ca3b7390db338ab63186539f605d0f327c6`，setup 8,140,733 B / SHA256 `e1eb027e24e62bdee5365201e41ba0d4750d0dfc7a10fab4197958cd9beae14b`。受当前会话非管理员限制，UAC、服务安装/删除、MSI 安装卸载、真实浏览器 PAC 分流与 SOCKS5 上游需管理员环境复测。

## [2026-12-09] 变更 13：安装器图标、更新形态隔离、启动实测与退出点星
- **变更类型**：缺陷修复 / 更新流程重构 / 交互增强
- **触发原因**：setup 与 MSI 安装界面左上角图标空白；便携版与安装版更新资产串用；单文件更新需要明确“是否删除旧版本”；开启守护服务时更新会因文件占用失败；启动后概览与节点数据为空；加速生效时闪电不闪；关于页缺少项目地址且版权位置不对；退出缺少点星提示。
- **改了什么**：
  - 安装器图标：`installer/Product.wxs` 增加 `Icon` 表与 `ARPPRODUCTICON=ProductIcon`；`installer/Bundle.wxs` 的 `WixStandardBootstrapperApplication` 增加 `LogoFile`，新增 `assets/setup-logo.png`（由 `lanqiao.ico` 128px 渲染）。针对 WiX 5 Burn 窗口/任务栏图标丢失（wixtoolset/issues#8104），新增 `installer/HyperlinkTheme.xml` 并在 `Window` 上指定 `IconFile="icon.ico"`，API 侧把图标作为 BA `Payload` 注入；本地构建与 `release.yml` 统一传入 `IconPath`、`LogoPath`、`ThemePath`。
  - 更新形态：`config::install_dir()` 读取 HKLM `InstallDir`，`config::is_installed_runtime()` 校验当前 exe 是否位于安装目录；`UpdateInfo.kind` 为 `Portable / InstallerExe / Msi`，便携版只选 `JSgithub.exe`，安装版优先 setup.exe、其次 MSI，不跨形态回退。
  - 便携更新：下载后弹窗询问是否删除旧版本；选“是”直接覆盖，选“否”保留 `JSgithub.exe.old`，选“取消”删除更新包；下载按 exe `MZ` / MSI OLE 魔数与文件大小校验。
  - 服务联动：`win32::service::stop_and_wait()` 停服并等待 `STOPPED`；`launch_installer` 在脚本中先停服、替换后 `sc start GithubJS`；主程序启动脚本失败时恢复服务。
  - 启动实测：`spawn_auto_probe` 在启动 1.5 秒后及从托盘重新打开且距上次超过 60 秒时，依次执行多源更新、延迟+真实下载测速、五链路连通性实测。
  - 闪电闪动：条件改为 `accel_running || hosts_enabled`，绿色状态持续脉冲。
  - 关于页：新增可点击项目地址 `https://github.com/linglochen/JSgithub`，版权移至“确定”按钮下方。
  - 退出点星：新增 `star_prompt_disabled` 配置；真正退出时展示点星弹窗，支持打开项目页、永久不再提示、暂不；更新重启跳过弹窗。
  - 版本与发布：Cargo `1.4.0`，exe/界面 `1.4.0.0`；Release workflow 更新 v1.4.0.0 中文日志与三类资产。
- **影响面**：更新检查/下载/替换、守护服务生命周期、启动与托盘交互、关于页/退出流程、MSI/setup 构建与安装界面。
- **回归验证**：`cargo fmt` 完成；`cargo clippy --all-targets -- -D warnings` 0 告警；`cargo test` 38 项全部通过（新增资产通道隔离测试）；`cargo build --release` 成功，本地 exe 15,948,288 B / SHA256 `3A326AA9E934A51770D4274F91452FABC3F2B681C77FD05FAD747FBD6ACEC7BF`，MSI 7,368,704 B / SHA256 `BA74ABDFC763FC2200F990AECED593107E27C128BB0255261FE38F95DADB31DB`，setup 8,297,786 B / SHA256 `9887158C1F0B81108DFFF867150308A04B81C62BC38D9154469479656DDC0982`。MSI 验证 `Icon` 表存在 `ProductIcon`；setup 解包确认 UX 容器包含 `icon.ico`、`thm.xml`、`logo.png` 与 `wixstdba.exe`，`BurnManifest` 中 `icon.ico` 已映射为独立 Payload。GitHub Actions 运行 `48247646493` 成功并发布 `v1.4.0.0`：exe 15,958,528 B / SHA256 `9821f988323f04c924487e77d3a589bdebc57baf54e722a9f57fc20b127c232e`，MSI 7,368,704 B / SHA256 `adad013e9153f3cca66273701c59d93393d0198e5cd2abf118a89dedfeaaf672`，setup 8,295,870 B / SHA256 `999597a138cd50172f516ae73d26128de3c9111f532c1f3129409730b218154a`；已下载发布资产复核哈希一致，setup UX 容器与 MSI 图标表均通过检查。受当前会话非管理员限制，UAC、服务停启、MSI 安装/卸载、setup 界面实拍与真实更新替换需管理员环境复测。

---

## [2026-12-09] 变更 14：v1.4.0.0 复核返工、安装器图标与 v1.5.0.0 交付
- **变更类型**：缺陷返工 / 交付规范 / 版本升级
- **触发原因**：v1.4.0.0 发布后实测发现 setup 界面与任务栏图标仍出现黑块、关于页项目地址点击无响应、启动后实测区域与节点测速列仍为空、用户拿到的单文件仍是 1.3 版本；要求按反馈逐项补齐，清理项目遗留文件，统一以 `1.5.0.0` 重新交付。
- **改了什么**：
  - 安装器：保留 `HyperlinkTheme.xml` 自定义主题与 `IconFile="icon.ico"`，`LogoFile` 维持透明 PNG 并由自定义主题正确渲染，避免透明像素在旧标准主题下显示成黑块；MSI 的 `Icon` 表与 `ARPPRODUCTICON` 保持有效。
  - 关于页：项目地址改为 `Rectangle + TouchArea` 独立点击区域，整段 URL 可点；版权固定在“确定”按钮上方。
  - 启动实测：自动任务顺序改为「五链路连通 → 多源更新列表 → 延迟+真实下载并行测速」，概览页优先出数据；保留 60 秒节流与 `auto_probe_running` 互斥，启动/托盘重新打开都会触发。
  - 版本：Cargo `1.5.0`，exe/界面 `1.5.0.0`；`src/main.rs` 版本兜底改为 `config::APP_VERSION`，所有版本标记与 Release 资产名同步。
  - 交付：项目根目录新增 `交付/`，放入单文件、MSI、setup、`SHA256SUMS.txt` 与交付说明；删除根目录旧 1.3 setup 副本、旧明文配置/日志/节点缓存与 `target/release_assets` 旧 1.4 资产。
- **影响面**：安装器 UI/图标、关于页、启动自动任务顺序、版本号、交付目录与发布流程。
- **回归验证**：`cargo fmt` 完成；`cargo clippy --all-targets -- -D warnings` 0 告警；`cargo test` 38 项全部通过；`cargo build --release` 成功。本地构建 exe 15,949,312 B / SHA256 `4075F67E845C8E0336019EC4403170691A9F4BF8C0BE0F05487627B4CB6461A6`，MSI 7,372,800 B / SHA256 `9EE6FEFDB1D3B902C99183FAFD0CE6A542CB0A22BD74C016AD45FA6ADA77E9E2`，setup 8,298,660 B / SHA256 `13AD96F6E74BF81B132A3CE4A4732A4F8E482E3664029CC8A76CFC96D777F840`。GitHub Actions 运行 `48266097279` 成功并发布 `v1.5.0.0`：exe 15,959,552 B / SHA256 `7E2345F8F7C54A7CB1FF75C53A7C9522E5965FCDE86B74E57FE866E0A18EF14A`，MSI 7,368,704 B / SHA256 `3CDCA18B19A01DC14E4139C496E5BB76EC8C9F65CF16A21CA5B1A3FB2F232BAE`，setup 8,296,656 B / SHA256 `82A37670CE9ACA97B05CE444497BE465D3DFCB85CE22B49684FD648A87274CBB`；`交付/` 已放入该 Release 的官方资产（便携 exe 重命名为 `JSgithub-1.5.0.0.exe`）与 `SHA256SUMS.txt`、交付说明。setup 实拍确认窗口与任务栏图标无黑块；关于页实拍确认版本为 1.5.0.0、项目地址可点、版权位于“确定”上方；启动实拍确认概览五链路实时出数据，状态栏显示 187/190 个节点完成延迟+真实下载测速。受当前会话非管理员限制，UAC、服务停启、MSI 安装/卸载与真实更新替换仍需管理员环境复测。

## [2026-12-09] 变更 15：v1.5.0.1 修复单文件更新在中文路径下的编码错误
- **变更类型**：缺陷修复 / 交付补丁
- **触发原因**：用户在 `D:\推推文件\JSgithub.exe` 上执行单文件更新，下载完成后弹出“Windows 找不到文件 `\\.\D:\锟斤拷锟斤拷锟窖┖╂\JSgithub.exe`”。定位为更新脚本以 UTF-8 写入中文路径，而 `cmd.exe` 按系统 ANSI 代码页读取 `.cmd`，中文路径被解码成乱码，`start` 找不到目标文件。
- **改了什么**：
  - `core/update::launch_installer` 生成的 `.cmd` 正文改为纯 ASCII，只保留命令与 PID。
  - 源文件、目标文件、`.old` 备份文件与错误标记文件路径全部通过 `Command::env("JSG_SRC"/"JSG_DST"/"JSG_OLD"/"JSG_ERR")` 传入，由 `cmd.exe` 从 Unicode 环境变量展开，避免批处理文件编码问题。
  - 增加路径类型校验与替换失败回滚；保留停服/恢复服务逻辑。
  - 版本升级为 exe/界面/标签/资产 `1.5.0.1`；Cargo 保持 `1.5.0`（沿用 v1.1.0.1 的版本约定）。
  - Release 安装包资产改名为 `Setup-<version>.exe`（不带 `JSgithub` 前缀）。旧版更新器按名称中的 `jsgithub` 关键字打分，setup 改名后分数低于 `JSgithub.exe`，不会再被便携版更新器误选；workflow 输出同步改为 `target\wix\Setup-$v.exe`，README/PRD/交付说明同步。
  - 特别说明：1.5.0.0 及更早版本内置的旧更新器仍有 UTF-8 中文路径缺陷，用户需手动替换一次 `JSgithub.exe`，或在 ASCII 路径/目录联接（junction）下完成一次更新到 1.5.0.1；之后单文件更新可正常处理中文路径。
- **影响面**：单文件更新脚本、中文/非 ASCII 路径用户、Release 资产命名与交付目录。
- **回归验证**：在 `%TEMP%\测试更新路径` 下用中文目录模拟完整替换流程，确认旧文件备份、新文件覆盖、源文件清理与 `start` 启动均正常；`cargo fmt`、`cargo clippy --all-targets -- -D warnings`、`cargo test` 全部通过。另用 v1.0.0.1 旧 exe 在 `D:\JSgithubOldTest`（ASCII 路径）实测：更新前 1.0.0.1 / 13,118,464 B，点击“立即更新”后自动下载 `JSgithub.exe`（不是 setup），替换为 1.5.0.1 便携版 15,960,576 B，未进入安装流程；随后在 `D:\JSgithub` 用同样的旧 exe 复测通过，启动项与桌面快捷方式已指向新路径。本地构建 exe 15,949,824 B / SHA256 `D671AD8CE9E6C070C81F355BB7A20B8060D05B754AB296334E5EFA2A7A1CD890`，MSI 7,372,800 B / SHA256 `A702940F93CD6D77B93C22A844587AD64E86A939F850B04CA783FFBC632F6BDC`，setup 8,300,048 B / SHA256 `C1C6BA9908018EDAA27E62FCDF7FF1A13A980937CF5D8F4CE9D133192F746D73`。GitHub Actions 运行 `48276432065` 成功并发布 `v1.5.0.1`：exe 15,960,576 B / SHA256 `2A4A32AA3ED768C35ED5C36E05EE1A4BB248DAB2614FD891C91F363CC1B10D34`，MSI 7,368,704 B / SHA256 `6019A00837EEAF537D4385DF8127C9B9A36AD72BE0703BE2B12AACB79ED6F729`，setup 资产 `Setup-1.5.0.1.exe` 8,296,728 B / SHA256 `6F05ABB334D6AA544CB6B63D13649D21C5AC85C1C2411D98FA95879E25FA36CA`；`交付/` 已更新为该 Release 的官方资产与 `SHA256SUMS.txt`、交付说明。受当前会话非管理员限制，服务停启、UAC 与 MSI 安装/卸载仍需管理员环境复测。

## [2026-12-11] 变更 16：v1.6.0.0 全网方案融合升级（免证书抗 SNI 分片 + 首包失败瞬切 + HTTP PAC + 双引擎一键加速 + 源池清洗）
- **变更类型**：架构升级 / 可用性大幅增强 / 缺陷修复
- **触发原因**：用户反馈加速后仍存在部分场景打不开 GitHub 的问题，要求结合全网同类开源项目与最新实测资源全面排查并提升可用性。实测与源码审计定位出 7 大根因：① WinINET PAC 用 `file://` 协议被现代 Windows/Chrome 禁用；② 本地代理裸 TCP 透传无抗 SNI 阻断与握手失败自动换 IP；③ 一键加速默认不开 HTTPS 验真且允许 TLS 失败回退写入“毒丸 IP”；④ 缺少 `github.githubassets.com`、`release-assets.githubusercontent.com` 等核心内置兜底且 `with_builtin_fallbacks` 会跳过未出现域名；⑤ `link_watch` 仅对 2 域做 TLS 探活且 1000ms 超时过紧；⑥ 在线源截断前 4 个跳过最快的 jsDelivr 源，且 `gh-proxy.net`（假 200）/ `gh.catmak.name`（403）已失效；⑦ 浏览器自带安全 DNS 绕过系统 hosts。
- **改了什么**：
  - `src/core/local_proxy.rs`：内置 `GET/HEAD /jsgithub_proxy.pac`（`Content-Type: application/x-ns-proxy-autoconfig`）HTTP PAC 服务端点；新增免证书 **TLS ClientHello SNI 中段 TCP 分片**抗 DPI 阻断；新增 **首包 ServerHello 缓冲瞬切重试**（缓存完整首包兼容后量子大 ClientHello，遇到 RST/EOF/超时自动熔断坏 IP 120s 并在浏览器无感知下无缝切下一节点）；自动合并内置兜底并补全 `.githubusercontent.com` / `.githubassets.com` 子域回退。
  - `src/core/wininet.rs`：`apply_pac` 改写 `http://127.0.0.1:{port}/jsgithub_proxy.pac?v=<ts>` 并保留原系统静态代理作为非 GitHub 兜底；彻底淘汰 `file://` PAC。
  - `src/core/config.rs`、`src/core/hosts.rs`、`src/core/network.rs`：清洗升级为 10 个今日实测真活 Hosts 源（全源并发聚合，取消前 4 截断）与 10 个 ZIP `PK` 魔数验真下载镜像；补全 `github.githubassets.com`、`release-assets.githubusercontent.com`、`uploads.github.com`、`collector.github.com`、`alive.github.com` 内置官方兜底与 TLS/DoH 列表；`with_builtin_fallbacks` 无条件补齐核心兜底；默认开启 `selection_probe_https`、`proxy_sni_fragment`、`enable_dual_engine`，关闭 `tls_failure_fallback`（拒绝写入毒丸 IP），收紧代理单次超时至 `3500ms` / 重试 `3` 次。
  - `src/core/link_watch.rs`：8 个核心域全部启用 TLS 探活，TLS 探活超时不低于 `2500ms`，每域 TLS 备选尝试增至 `5` 次。
  - `src/core/service.rs`、`src/main.rs`、`ui/window.slint`：实现「双引擎一键加速」（管理员联动 Hosts + 本地抗 SNI 代理；普通用户免提权直接一键启本地抗 SNI 代理 + HTTP PAC + Git 镜像，且停用免弹 UAC）；首页 Hero/能力卡与设置页接入「TLS 分片抗 SNI」「一键加速双引擎」滑动开关与状态联动；**诊断页「运行日志」同步补齐「自动滚动」开关与「一键到底」按钮**，与连接日志体验一致；同步更新版本号至 `1.6.0.0` 及 `README.md` / `docs/PRD.md` / `.github/workflows/release.yml`。
- **影响面**：本地代理引擎、WinINET PAC 生效机制、一键加速主流程、链路守护、源池、诊断运行日志与设置/首页 UI。
- **回归验证**：`cargo fmt`、`cargo clippy --offline --all-targets -- -D warnings` 0 告警；`cargo test --offline` **41/41 全部通过**（新增 SNI 切分偏移、HTTP PAC 端点、坏 IP 跳过并瞬切到存活节点端到端测试）；`cargo build --release --offline` 成功（16,032,256 B，SHA256 `5CF48EE09FDF6E1BED996B02D62D5031934AD09DB095A5DBB3A10388977ACA91`，PE `Subsystem=2`，`FileVersion/ProductVersion=1.6.0.0`，`CompanyName=岚乔`）。GitHub Actions 运行 `48765313818` 成功并发布 `v1.6.0.0`：exe `16,047,616` B / SHA256 `FC85C2EF45589D6834F69C5F079602406599D1665B8B9ECD11583975DB0824C4`，MSI `7,389,184` B / SHA256 `E2E7719C7C278320BCEA814C9C7B0AA9D942EA5BDC9A6DF357AD51BE17B96416`，setup `Setup-1.6.0.0.exe` `8,318,030` B / SHA256 `97FF5E6DDACD6192799852FF2261E3CB4005991304220FE017970168696FE62F`；`交付/` 已同步下载校验为该 Release 的官方三件套与 `SHA256SUMS.txt`、`交付说明.txt`。

---

## 二、坑点档案

## 坑 4：Windows 10/11 + Chromium 已禁用 `file://` 协议 PAC，导致写入 `AutoConfigURL` 后浏览器不走本地代理
- **症状**：开启本地加速代理并勾选“自动写入 GitHub-only PAC”后，注册表 `AutoConfigURL` 已写入 `file:///.../jsgithub_proxy.pac`，但 Chrome/Edge 仍直连原网络，连接日志无记录。
- **根因**：出于安全策略，现代 Windows WinHTTP 自动代理服务与 Chromium 内核默认拒绝通过 `file://` 加载本地 PAC 脚本，只接受 `http://` / `https://` 且返回正确 MIME 类型。
- **解法**：在本地代理监听端口 `127.0.0.1:{port}` 直接内置 `GET /jsgithub_proxy.pac` 端点（响应头 `Content-Type: application/x-ns-proxy-autoconfig; charset=utf-8` + `Cache-Control: no-store`），将 `AutoConfigURL` 设为 `http://127.0.0.1:{port}/jsgithub_proxy.pac?v=<timestamp>`。
- **预防**：Windows 桌面工具凡写入 `AutoConfigURL` 一律使用本地 HTTP 端点，禁止写入 `file:///` 路径。

## 坑 3：托盘图标透明、exe 左上角显示未知程序图标
- **症状**：exe 已通过 `winresource` 嵌入 `assets/lanqiao.ico`，文件属性有版本信息，但窗口左上角仍是空白/未知图标，系统托盘图标透明不可见。
- **定位**：`winpos::apply_icon_from_exe_resource()` 与 `tray::spawn()` 都使用 `LoadIconW(inst, MAKEINTRESOURCE(2))`。用 `EnumResourceNames` 检查 exe 资源发现 `RT_GROUP_ICON` 名称是 `1`，`RT_ICON` 有 `1..7` 个单尺寸资源；`LoadIconW` 必须传图标组名称，传单个图标 ID `2` 返回 0，窗口/托盘图标因此为空。
- **解法**：两处统一改为 `LoadIconW(inst, 1 as *const u16)`；MSI 直接用同一个 exe 作为图标来源，不再复制 ICO。
- **回归验证**：重新编译后窗口标题栏、任务栏、托盘均显示岚乔蓝图标；用 `EnumResourceNames` 核对 `GROUP_ICON=1`。

## 坑 2：Slint `renderer-software` 下 `⚙`/`✓` 等无变体符号在微软雅黑字体中渲染为空白占位导致按钮文字右偏
- **症状**：顶部「⚙ 设置」与加速条「✓ Git 镜像」文字视觉偏右，左侧留出约一个字符宽的空白。
- **定位过程**：核对用户实机截图，对比正常显示的 `🔗`/`⚡` 与空白的 `⚙`/`✓`。
- **根因**：`Microsoft YaHei UI` 无 `U+2699`(`⚙`) / `U+2713`(`✓`) 字形，且未带 `U+FE0F` 表情变体选择符，软件渲染器回退后按宽度留空但未绘制像素。
- **解法**：业务按钮统一采用纯中文文字，状态点与闪电图标改用 Slint 原生 `Rectangle` / `Path` 矢量绘制，彻底摆脱系统字形差异并保证绝对居中。
- **复现条件**：Windows + Slint `renderer-software` 混用特殊 Unicode 符号。
- **预防**：后续岚乔 Slint 工具的状态标记与主图标一律用原生 `Rectangle`/`Path` 矢量组件，不依赖生僻 Unicode 符号。

## 坑 1：原版 `utils/fileio.py` 遇到只读 `hosts` 引发 `WinError 5` 与 `.tmp` 垃圾堆积连环 Bug
- **症状**：即使程序已通过 UAC 提权以管理员身份运行，点击「启用加速」在最后一步写入 `C:\Windows\System32\drivers\etc\hosts` 必然抛出 `PermissionError: [WinError 5] 拒绝访问`，且每次失败后 `etc` 目录都多出一个 `hosts.xxxxxxxx.tmp` 文件（用户本机已累积 12 个）。
- **定位过程**：
  1. 用 `attrib` 与 `icacls` 实测用户本机 `hosts`，确认其带有只读属性 `R`（`-ar---`），而 `Administrators` 具备完全控制 `(F)`；
  2. 核查原版 `utils/fileio.py` 第 46–50 行，发现替换前先调 `_copy_mode(path, tmp_path)`，后调 `os.replace(tmp_path, path)`，异常时调 `_remove_quietly(tmp_path)`。
- **根因**：Windows 下 `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)` 覆盖只读目标文件会直接返回 `ERROR_ACCESS_DENIED (5)`；更糟的是 `shutil.copymode` 提前把 `hosts` 的只读属性复制到了 `.tmp` 临时文件上，导致异常清理 `os.unlink(tmp_path)` 同样报 `WinError 5` 被静默吞掉。
- **解法**：在 Rust `src/core/fileio.rs` 中：
  1. 绝不向 `.tmp` 复制只读属性；
  2. 引入 `TempFileGuard`（RAII `Drop`），无论失败/取消/panic 均先清除只读再删除 `.tmp`；
  3. 写入前自动清除目标 `hosts` 只读属性；
  4. 若原子替换仍被杀软/EDR 拦截（`WinError 5`），自动清零 `.tmp` 后降级为原地覆盖写入（依托 `hosts.github_backup` 安全网）；
  5. 提供 `cleanup_stale_temps()` 一键清理系统目录历史遗留的 `hosts.*.tmp`。
- **复现条件**：目标系统 `hosts` 带 `R` 属性或安装了对 `MoveFileExW` 敏感的终端防护软件。
- **预防**：所有涉及系统文件写入的模块统一走 `core::fileio::safe_write_bytes`，禁止裸用 `std::fs::rename` 覆盖可能只读的系统文件。
