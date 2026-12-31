# Sarko

[English](README) | 简体中文

Sarko 是一个以"标签页瞬时休眠"为核心的浏览器引擎。一个标签页的完整状态可以在几毫秒内保存到磁盘
并恢复，既可以在原进程中，也可以在新进程中，且无需从网络重新加载任何内容。

- 网站：https://sarko.kabeers.network/zh/
- 版本发布：https://github.com/kabeer11000/sarko/releases
- 问题反馈：https://github.com/kabeer11000/sarko/issues

当前状态：alpha。目前发布 Windows 10 和 11（x64）版本；Linux 和 macOS 移植正在进行中。许多网站可以
正常使用，也有许多还不行。Sarko 尚不适合日常浏览。

本文档译自英文版 [README](README)；两者如有出入，以英文版为准。

## 为什么要休眠

浏览器通过丢弃后台标签页来回收内存。回到被丢弃的标签页时，它会从网络重新加载，页面自身没有保存的
内容都会丢失：滚动位置、表单输入、媒体播放进度、应用状态。

Sarko 改为挂起标签页。休眠的标签页释放其全部内存和 CPU，再次选中时从停下的地方原样继续。

## 工作原理

每个标签页拥有的一切（DOM、样式、布局、JavaScript 堆以及 JIT 编译出的代码）都分配在位于固定地址的
同一块内存区域（称为 arena）中。休眠时把 arena 中用到的内存页写入文件；恢复时把该文件映射回同一地址，
因此所有内部指针依然有效，无需重建任何东西。如果可执行文件加载到了不同的地址（例如重启之后），
指向它的指针会在恢复过程中重定位。即时的后退/前进导航和会话恢复也基于同一机制。

引擎各部分遵循的设计规则见 CLAUDE.md 和网站上的"文档"页。各模块的详细设计笔记在 tasks/ 目录中。

## 组成部分

| 模块 | 说明 |
| --- | --- |
| 引擎 | Blitz（Stylo CSS 引擎、Taffy 布局、Parley 文本），经修改后运行在每个标签页的 arena 中。 |
| JavaScript | SpiderMonkey 及其 JIT，位于标签页 arena 内。编译后的代码随标签页一起保存，恢复后无需重新编译即可运行。 |
| 渲染 | 基于 GPU 的 Vello（通过 wgpu 使用 Vulkan 或 DirectX 12），带 CPU 回退。 |
| Web 平台 | ES 模块、自定义元素、shadow DOM、各类 observer、支持流式响应体的 fetch 和 XHR、表单、history、canvas 2D、localStorage、IndexedDB、WebSocket、EventSource、worker、Web Crypto、Intl、CSS `:has()`、grid 与 subgrid、滤镜、过渡、动画与 Web Animations、popover 与 dialog、编辑、WebAssembly、音视频（H.264/AAC、VP9/AV1/Opus、Media Source Extensions）。 |
| 网络 | HTTP/2、按配置文件隔离的 HTTP 缓存和 cookie、brotli 与 zstd。 |
| 进程模型 | 每个标签页一个独立进程，带受限沙箱（Windows 上使用 GPU 渲染时默认开启）。休眠标签页的进程会退出。 |
| 嵌入 | 进程内：Rust 程序承载视图，绘制到共享的 wgpu 纹理（canvas host;`sarko-host.exe --selftest-canvas` 演示同一画面上的两个视图）。进程外：`sarko-host`，基于 stdio 的协议，视图为子窗口，支持导航、请求拦截、广告拦截钩子、代理、cookie 和下载，附带 Node 和 Bun 客户端。 |

性能数据（详见 tasks/bench.md 和网站的"状态"页）：恢复到运行中的进程耗时 3-8 ms；在每标签页独立进程
模式下，典型页面每个标签页占用 13-37 MB 私有内存；10 个标签页约 420 MB。

## 基于 Sarko 的浏览器

- **Panes**：面向 Windows 和 Mac 的浏览器，公开测试中（https://panes.kabeers.network）。标签页可以作为
  卡片排布在画布上，并提供笔记、分屏和 Spaces。Panes 目前运行在 Electron 上，正在迁移到以 Sarko
  作为引擎；其标签页已在测试中运行于 Sarko 之上。
- **Oddspace**：开发中的原生浏览器，承接 Panes 的经验，从一开始就运行在 Sarko 上。

## 安装（Windows）

从最新发布版下载 `sarko-<version>-windows-x64.zip`，解压后运行 `sarko.exe`。它会为当前用户安装
（无需管理员权限）到 `%LOCALAPPDATA%\Programs\sarko`，添加开始菜单和桌面快捷方式，并从该位置启动。
新版本在后台安装，下次启动时生效（设置 > Automatic updates）。可在"设置 > 应用 > 已安装的应用"中卸载；
配置文件会保留，卸载提示中会说明其位置。`sarko.exe --portable`（或 `SARKO_PORTABLE=1`）则原地运行，
不进行安装。

系统要求：Windows 10 或 11（x64），以及支持 Vulkan 或 DirectX 12 的 GPU（没有的话可用
`SARKO_RENDER=cpu` 进行软件渲染）。

发布版本会发送匿名使用统计：启动耗时、崩溃位置和错误计数，绝不包含 URL、页面内容或任何输入内容。
可在"设置 > Usage statistics"中或通过 `SARKO_TELEMETRY=0` 关闭。`SARKO_UPDATE=0` 关闭更新检查。

## 使用方法

```
sarko.exe [--fresh] [url ...]         （开发构建中为 browser.exe）
```

| 快捷键 | 功能 |
| --- | --- |
| Ctrl+T / Ctrl+W | 新建 / 关闭标签页（Ctrl+Shift+T 重新打开） |
| Ctrl+L / Alt+D | 聚焦地址栏（输入网址或搜索词） |
| F5 / Ctrl+R | 重新加载 |
| Ctrl+F | 页内查找 |
| Ctrl+H / Ctrl+J | 历史记录 / 下载 |
| Ctrl+D | 收藏当前页面（Ctrl+Shift+O 查看书签） |
| Ctrl+= / Ctrl+- | 缩放（Ctrl+0 重置） |
| Ctrl+Shift+H | 休眠所有后台标签页 |
| Hibernate 按钮 | 休眠当前标签页（休眠的标签页带 "zz" 前缀） |

| 选项 | 作用 |
| --- | --- |
| `--fresh` | 启动时不恢复上次会话 |
| `SARKO_PROCESS=0` | 所有标签页共用一个进程（`1`：每个标签页一个沙箱进程） |
| `SARKO_RENDER=cpu` | 软件渲染 |
| `SARKO_SCALE=1.5` | 覆盖显示缩放比例 |
| `SARKO_DATA=<dir>` | 配置文件目录（会话、快照、cookie、缓存） |
| `SARKO_LOG=<spec>` | 日志级别，例如 `info`、`net=debug,js=info`、`page-console=info` |

日志写入 `<profile>/logs/sarko-YYYY-MM-DD.log`。配置文件目录：Windows 为
`%LOCALAPPDATA%\sarko-blitz`,Linux 为 `~/.local/share/sarko-blitz`,macOS 为
`~/Library/Application Support/sarko-blitz`。默认只记录警告、错误以及启动、会话和更新信息。
`sarko.exe --log-summary [days]` 按类别汇总并计数输出错误和警告；菜单中的 "Copy diagnostics" 会把同样的
摘要复制到剪贴板，便于提交问题报告。

## 从源码构建

要求：Windows 10 或 11（x64）、通过 rustup 安装的 Rust（rust-toolchain.toml 指定的工具链会自动安装）、
带 C++ 工作负载和 Windows SDK 的 Visual Studio 2022 Build Tools，以及 clang。首次构建会下载预编译的
SpiderMonkey 库（约 90 MB）。

```
git clone https://github.com/kabeer11000/sarko
cd sarko
cargo build -p blitz-arena --release --bin browser --bin sarko_content
```

开发构建通过读取 `target/release/deps/` 中的链接器 map 文件来定位 SpiderMonkey 状态。发布构建是单个自包含
的可执行文件：`scripts/release-alpha.sh` 会嵌入该布局信息，并编入 D3D12 着色器编译器。

测试：

```
scripts/check.sh                  全部必需检查
cargo test -p sarko               arena、快照格式和跨进程测试
browser.exe --selftest            在独立进程中恢复，逐像素比较
browser.exe --selftest --jstest   JavaScript 和 DOM 检查
bench.exe --quick                 性能基准
```

## 参与贡献

欢迎用中文或英文提交 issue 和 pull request。代码注释和提交信息请使用英文。

请先阅读 CLAUDE.md。每一处改动都必须保证标签页仍可在独立进程中恢复，对性能敏感代码的改动必须用
bench 实测。较大的改动请先在 issue 中讨论，再开始动手。

仓库结构：

| 目录 | 内容 |
| --- | --- |
| `src/` | arena、快照格式和网络（crate "sarko"） |
| `spikes/blitz-arena/` | 引擎、JavaScript 绑定、渲染器、浏览器、嵌入宿主、基准测试 |
| `vendor/` | 打了 Sarko 补丁的第三方 crate（每处以 "sarko patch:" 标记） |
| `tasks/` | 各模块的设计笔记、状态和计划（从 roadmap.md 和 backlog.md 看起） |
| `scripts/` | 构建、测试和发布脚本 |

## 已知限制

- 发布版本仅支持 Windows。Linux 和 macOS 移植正在进行中。
- 不支持 WebRTC、service worker 和 DRM（Netflix、Spotify 网页播放器）。WebGL 支持不完整。
- 部分网站会被人机验证拦截（Cloudflare Turnstile，以及播放约一分钟后的 YouTube）。
- 滚动和页面交互可能比 Chrome 或 Edge 慢，SVG 动画较慢。
- 每标签页独立进程模式下暂不支持 WebGPU（`SARKO_PROCESS=0` 可用）。
- 休眠的标签页与保存它的构建版本绑定；更新后会从其 URL 重新加载。

各版本的发布说明见 releases 页面。

## 许可证

GNU Affero 通用公共许可证第 3 版（仅此版本，AGPL-3.0-only），见 [LICENSE](LICENSE)。版权归
Kabeers Network 和 Sarko 项目作者所有。vendor/ 下的第三方代码保留其原有许可证。
