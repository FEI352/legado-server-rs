<div align="center">
  <img src="./web/public/logo.svg" width="84" height="84" alt="Legado Server Rust logo" />

  # Legado Server Rust

  **Rust 重写的高性能 Legado 阅读服务端 · 33 MiB 单二进制 · 空闲 14 MB 内存 · 现代 React 19 沉浸式阅读器**

  [![Rust](https://img.shields.io/badge/Rust-1.85%2B%20%C2%B7%20Edition%202024-CE422B?logo=rust&logoColor=white)](https://www.rust-lang.org/)
  [![Idle RSS](https://img.shields.io/badge/Idle%20RSS-14%20MB-2ea44f)](#实测性能rust-vs-jvm)
  [![Cold Start](https://img.shields.io/badge/Cold%20Start-0.24%20s-0f766e)](#实测性能rust-vs-jvm)
  [![Single Binary](https://img.shields.io/badge/Single%20Binary-33%20MiB-0f766e)](#实测性能rust-vs-jvm)
  [![React](https://img.shields.io/badge/React-19.1-61DAFB?logo=react&logoColor=black)](https://react.dev/)
  [![SQLite](https://img.shields.io/badge/SQLite-WAL%20Drop--in-003B57?logo=sqlite&logoColor=white)](#零迁移接管上游数据)
  [![License](https://img.shields.io/badge/License-GPL--3.0-blue.svg)](./LICENSE)
  [![CI](https://github.com/FEI352/legado-server-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/FEI352/legado-server-rs/actions/workflows/ci.yml)
  [![Release](https://img.shields.io/github/v/release/FEI352/legado-server-rs?display_name=tag&sort=semver)](https://github.com/FEI352/legado-server-rs/releases)

  <sub>100% 兼容上游 SQLite WAL 数据与 REST / WebSocket / WebDAV 协议 · 零迁移直接接管现有数据目录</sub>
</div>

---

**legado-server-rs** 是 [lukelzlz/legado-server](https://github.com/lukelzlz/legado-server)（Kotlin / Ktor）的完整 Rust 重写。它把整套阅读服务端——React 19 Web UI、Kindle `/simple/` 墨水屏界面与中文字体——全部编译进**一个 33 MiB 的单二进制**里：

- **内存只有 JVM 的 1/9.7**：空库空闲 **14.2 MB RSS / 9.4 MB PSS**；带 12 MB 真实书库的稳定运行实例也仅 **23.4 MB RSS**（上游 JVM 空库即 138.3 MB）。
- **冷启动 0.24 s**：从执行到 `/healthz` 就绪；无需等待 JVM、Ktor 与类加载。
- **阅读体验全面升级**：在复用上游 React 19 前端的基础上，补齐双栏平移分页、跨章滑入过渡、简繁实时转换、自托管思源字体、紧凑可调书架栅格与三套主题。
- **零迁移接管**：23 张 SQLite 表、26 条索引、WAL 布局以及 REST / WebSocket / WebDAV Class 1/2 协议与上游对齐，指向原数据目录即可直接启动。

---

## 界面预览

<div align="center">

### 书架 · 紧凑栅格 · 夜色与晓白双主题

| 夜读 Dark | 晓白 Light |
| :---: | :---: |
| <img src="./docs/images/screenshots/bookshelf-dark.png" alt="书架 · 夜读主题" width="100%" /> | <img src="./docs/images/screenshots/bookshelf-light.png" alt="书架 · 晓白主题" width="100%" /> |

### 沉浸式阅读器 · 双栏平移分页 · 思源宋体 · 简繁实时转换

| 夜读 Dark | 晓白 Light |
| :---: | :---: |
| <img src="./docs/images/screenshots/reader-dark.png" alt="阅读器 · 夜读主题 · 双栏平移分页" width="100%" /> | <img src="./docs/images/screenshots/reader-light.png" alt="阅读器 · 晓白主题 · 双栏平移分页" width="100%" /> |

### 阅读设置抽屉 · 功能菜单 · 移动端沉浸排版

| 阅读设置（字体 / 分页 / 分栏 / 简繁 / 净化） | 功能菜单（主题 / 语言 / 书架列数 / Kindle） |
| :---: | :---: |
| <img src="./docs/images/screenshots/reader-settings-dark.png" alt="阅读设置抽屉" width="100%" /> | <img src="./docs/images/screenshots/shelf-menu-dark.png" alt="功能菜单" width="100%" /> |

<img src="./docs/images/screenshots/mobile-reader-dark.png" alt="移动端单栏沉浸分页阅读" width="270" />

<sub>截图取自隔离的本地演示实例，仅载入公有领域古典文学 TXT；不包含任何个人数据、宿主地址或在线站点配置。</sub>
</div>

---

## 实测性能：Rust vs JVM

| 指标 | `legado-server-rs` (Rust) | 上游 `lukelzlz/legado-server` v0.2.1 (Kotlin / JVM) |
| :--- | :--- | :--- |
| **运行形态** | 单一 **32.8 MiB** 可执行文件（内嵌 Web UI、`/simple/` 与字体） | 38.3 MiB Fat JAR + Java 17 运行时；官方 GHCR 镜像压缩层合计 **127.4 MiB**（10 层） |
| **空库空闲内存** | **14.2 MB RSS / 9.4 MB PSS** | **138.3 MB RSS / 135.6 MB PSS**（HWM 161.2 MB） |
| **真实书库运行内存** | **23.4 MB RSS / 21.3 MB PSS**（HWM 24.7 MB，含 12 MB SQLite） | —（未测含数据场景） |
| **冷启动至可用** | **0.24 s**（exec → `/healthz`，含首次配置生成；systemd 启动至 listening **72 ms**） | **1.52 s**（exec → `/healthz`；Ktor 日志 `Application started in 1.15 seconds`） |
| **空闲线程数** | **8** | 47 |
| **JS 规则沙箱** | QuickJS (`rquickjs`)：**64 MiB 硬内存上限 + 15 s 超时** | Rhino on JVM：无同等单上下文硬上限 |
| **运行时依赖** | 无 JVM；单文件即跑 | 需要 Java 17 JRE |
| **升级 / 交付** | `rust-embed` 全量嵌入，替换一个文件即完成升级 | 前端资源 + JAR + JRE 分层分发 |

**换算**：空载 RSS 为上游的 **1/9.7**（PSS **1/14.4**，内存降低约 **90%**），冷启动快 **6.4×**；即使是带 12 MB 书库的运行实例，RSS 也只有上游空载时的 **1/5.9**（降低 83%），二进制体积仅为上游 GHCR 镜像压缩层的 **1/3.9**。

> **测量口径（2026-12-18，全部为实测值，非估算）**
> - **Rust 空库**：`legado-server-rs 0.2.0`，Linux x86_64，全新空数据目录，启动就绪后读取 `/proc/<pid>/status` 与 `/proc/<pid>/smaps_rollup`。
> - **上游空库**：官方 Release `legado-server-0.2.1.jar`，Temurin 17.0.21 JRE（与官方镜像同一大版本），空数据目录，启动就绪 2 s 后采样。
> - **Rust 运行实例**：systemd 托管的真实书库实例（SQLite 12 MB），稳定运行期间采样。
> - **GHCR 体积**：`ghcr.io/lukelzlz/legado-server:latest` amd64 manifest 各压缩层大小之和。
> - 两侧测量主机均为 x86_64 Linux 且测量时无其他负载；均为单次采样，内存会随书库与缓存配额增长而缓慢上升。

---

## 超越上游的 UI 与阅读体验升级

这一版并非“后端换语言”的等价移植——`web/` 前端在保留上游全部功能的基础上，针对真实长文阅读做了成体系的修复与打磨：

**📖 阅读器：精确到像素的平移分页**
- **双栏 / 单栏 / 自适应**三种分栏，左右轻扫、点击屏幕两侧或滚轮平滑翻页；顶栏与底栏可一键隐入沉浸模式。
- **整数像素栏宽锁定**：分页正文宽度取整并锁定列布局，彻底修复双栏右栏被截断的问题。
- **移除视口固定中线**：正文不再从屏幕中央分割线下穿过；分页容器预留固定顶栏高度，正文永不与顶栏重叠。
- **两段式分页 settle**：浏览器返回 / 恢复会话时准确落回原页偏移，不会跳回章首。
- **测量与加载竞态治理**：分页测量带 generation guard，打开即预取下一章；骨架屏延后显示，preload 通道去重章节请求。
- **跨章无缝衔接**：翻到下一章时旧页保持挂载并冻结，外层沿手势方向播放整章滑入动画（向后从右、向前从左），没有白帧或弹回第一页。
- **移动端**：单栏分页 + 底部章节滑块、快捷导航（目录 / 朗读 / 书签 / 阅读设置）与沉浸式自动显隐工具栏。

**🔤 排版、字体与简繁转换**
- **自托管可变字体**：Noto Serif SC / Noto Sans SC 以 `woff2` + `unicode-range` 打包进前端，离线可用、无第三方字体请求；字体预设通过 `--app-font-family` 同步到全站界面。
- **五档字体预设**：思源宋体、黑体 / 苹方、华文楷体、华文仿宋、系统字体；字号、行高、字距、段距、左右边距、版心宽度均可独立调节。
- **简繁实时转换**：基于 `opencc-js` 的 关闭 / 繁转简 / 简转繁 三档开关，只影响显示，不改动书架与数据库中的原文。

**📚 书架与全局体验**
- **紧凑书架栅格**：通过右上角菜单的「书架布局」切换 自动 / 6 / 8 / 9 / 10 / 12 列；默认直接落地书架而非书库页。
- **三套主题 + 四语言**：晓白（浅色）/ 护眼（暖纸）/ 夜读（深色）；简体中文、繁體中文、English、日本語在同一菜单切换。
- **本地书与封面**：TXT / EPUB 拖拽或一键导入，自动生成矢量艺术字封面，也支持上传并匹配自定义封面；导入即解析目录、随读随存。
- **内容清洗与目录一致性**：章节标题装饰清理（前端阅读与后端目录归一化）、正文点评计数片段剔除、默认自动缓存上限 30 章；全本缓存覆盖完整目录并显式报告缺失章节。
- **登录态可见**：内容站点登录状态明确区分「已登录 / 已过期 / 未登录」并支持一键清除；切换时对简繁标题做归一匹配，拒绝锁定试读片段。
- **PWA 与通知**：dark-first 图标、`display_override`、动态 `theme-color` 同步与 `Service-Worker-Allowed` 头；支持安装到桌面 / 主屏幕。

---

## 核心能力

| 模块 | 实现要点 |
| :--- | :--- |
| **单二进制交付** | `axum` 0.8 + `tokio` + `rusqlite`（bundled）+ `rquickjs` + `rust-embed`；前端、`/simple/` 页面、字体与静态资源全部内嵌。`opt-level="z"` + LTO + strip + panic=abort，产物约 33 MiB。 |
| **数据与协议兼容** | 100% 兼容上游 SQLite WAL 结构：23 张表、26 条索引、启动自动列迁移与 v3 缓存目录迁移；REST API、WebSocket 流式接口与 WebDAV Class 1/2 全量对齐。 |
| **规则解析引擎** | `@css:`、Legado `@` 链式选择器、JsonPath、`##regex##repl`、`{{...}}`、`@js:` / `<js>`、`mainJs`、`||` / `&&` 组合与 `@css+@js` DOM 桥；QuickJS 沙箱 **64 MiB 硬上限 + 15 s 超时**，sloppy mode 对齐 Android Rhino 语义。 |
| **本地书解析** | TXT（UTF-8 / UTF-16 / GB18030 自动探测、正则分章、4000 字兜底分页）与 EPUB（OPF / NCX / EPUB3 Nav / Spine、四级封面提取与 SVG 兜底）；本地全文搜索覆盖书架 / 目录 / 正文片段。 |
| **缓存与内容净化** | `raw_content` / `content` 双副本与一键重洗；持久 PageCache + SingleFlight 请求合并；页面页 / 封面 / 漫画 / 音频独立配额与滑窗 GC；漫画与有声书支持 HTTP `206 Partial Content` 流式分发。 |
| **语音朗读 (TTS)** | 内置 Edge TTS WebSocket 合成（13 个音色：普通话 / 方言 / 台湾国语 / 粤语 / 英语）、自定义 HTTP TTS 模板、SSE 流式朗读会话（`chunk_start` / `chunk_end` / `tts_error`）。 |
| **WebDAV 与备份** | `/webdav` 实现 RFC 4918 Class 1/2（PROPFIND / PROPPATCH / COPY / MOVE / LOCK / UNLOCK 等）；7 文件标准 Legado 备份 ZIP 导出 / 导入、定时自动导出；阅读进度双向同步。 |
| **安全加固** | SSRF 防护拦截环回、私网、链路本地、CGNAT `100.64.0.0/10`、IPv6 ULA 与元数据地址，并在**每一次重定向跳点**复验；PBKDF2-SHA256 600,000 轮；HttpOnly + SameSite=Strict 会话 Cookie 与 CSRF 校验。 |
| **PWA 与多端** | 移动端单栏沉浸分页与底部快捷导航；内置 Kindle / 墨水屏 `/simple/`（`/kindle` 自动重定向）；全栈 i18n 四语言；应用图标与主题色随主题实时同步。 |
| **隐私默认值** | 仓库、镜像与演示实例**不携带任何第三方站点配置、Cookie 或凭据**；所有数据仅保存在部署者本地的 `LEGADO_DATA_DIR`。 |

<details>
<summary><b>🏗️ 展开查看系统架构</b></summary>

```mermaid
flowchart LR
    subgraph Clients["客户端"]
        Browser["Desktop / Mobile PWA"]
        Kindle["Kindle / 墨水屏 /simple/"]
        DAVClient["WebDAV / Legado App"]
    end

    subgraph Binary["legado-server-rs · 单一 33 MiB 二进制"]
        Router["Axum 0.8 · REST / WebSocket / SSE"]
        Auth["PBKDF2-SHA256 600k · CSRF · SameSite"]
        Engine["Legado 规则引擎 + QuickJS 沙箱<br/>64 MiB 上限 · 15 s 超时"]
        Cache["PageCache · SingleFlight<br/>媒体配额缓存 + 滑窗 GC"]
        Local["TXT / EPUB 本地解析"]
        TTS["Edge TTS 13 音色 · HTTP TTS"]
        DAV["WebDAV Class 1/2<br/>备份 / 进度同步"]
        DB[("SQLite WAL<br/>23 表 / 26 索引")]
        Embed["rust-embed<br/>React 19 UI + /simple/ + 字体"]
    end

    Browser --> Router
    Kindle --> Embed
    DAVClient --> DAV
    Router --> Auth
    Auth --> Engine & Cache & Local & TTS & DAV
    Engine --> DB
    Cache --> DB
    Local --> DB
    DAV --> DB
```

</details>

---

## 快速开始

### Docker Compose（推荐）

```bash
cp .env.example .env      # 修改 ADMIN_PASSWORD
docker compose -f compose.server.yml up -d --build
```

- Web 阅读器：`http://localhost:8080/`
- Kindle / 墨水屏模式：`http://localhost:8080/simple/`（`/kindle` 自动重定向）
- 健康检查：`GET /healthz`

### 单二进制构建（Linux）

环境要求：Node.js 20+、Rust 1.85+（Edition 2024）。

```bash
# 1. 构建 React 19 前端（会被 rust-embed 嵌入二进制）
cd web && npm ci && npm run build && cd ..

# 2. 编译 Release 二进制
cargo build --release

# 3. 启动
ADMIN_PASSWORD='your-strong-password' LEGADO_SECURE_COOKIES=false \
  ./target/release/legado-server-rs
```

### 零迁移接管上游数据

数据结构、API、WebSocket 与 WebDAV 协议与上游完全兼容。停掉原 JVM 实例后，把同一个数据卷交给 `legado-server-rs` 即可：

```bash
LEGADO_DATA_DIR=/data LEGADO_SECURE_COOKIES=true ./legado-server-rs
```

启动时自动执行列迁移与 v3 缓存目录布局迁移（幂等）。已初始化过的库无需重置管理员密码（哈希保存在 SQLite 内）。升级前仍建议使用 `sqlite3 legado.sqlite ".backup ..."` 做 WAL 安全备份。

### 重置管理员密码

```bash
LEGADO_DATA_DIR=/data ./legado-server-rs reset-password 'new-password'
```

<details>
<summary><b>⚙️ 展开查看配置项（优先级：环境变量 > config/config.yaml > 内置默认值）</b></summary>

首次运行且未提供环境变量时，程序会生成带注释的 `config/config.yaml` 并退出；再次启动即可。只要提供了任意受支持的环境变量（如 Docker Compose），就会直接启动并继续用环境变量覆盖文件配置。

| 环境变量 | YAML 键 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- |
| `LEGADO_HOST` | `server.host` | `0.0.0.0` | 监听地址 |
| `LEGADO_PORT` | `server.port` | `8080` | HTTP / WebSocket / WebDAV 监听端口 |
| `LEGADO_DATA_DIR` | `data.dir` | `/data` 或 `./data` | 持久化根目录（数据库、封面、缓存、本地书、WebDAV） |
| `LEGADO_DATABASE` | `database.sqlite.file` | `<data>/legado.sqlite` | SQLite 数据库文件路径 |
| `ADMIN_PASSWORD` | `auth.password` | *(首次必填)* | 初始管理员密码（PBKDF2-SHA256 600,000 轮；仅在库内尚无管理员时生效） |
| `LEGADO_SECURE_COOKIES` | `auth.secure_cookies` | `true` | 会话 Cookie 的 `Secure` 标记；纯 HTTP 内网请设为 `false` |
| `LEGADO_PAGE_CACHE_MAX_GB` | `cache.page.max_gb` | `1` | 页面页缓存配额（GiB） |
| `LEGADO_PAGE_CACHE_TTL_SECS` | `cache.page.ttl_secs` | `900` | 页面页缓存 TTL（秒） |
| `LEGADO_COVER_CACHE_MAX_GB` | `cache.cover.max_gb` | `0.5` | 封面缓存配额（GiB） |
| `LEGADO_MANGA_CACHE_MAX_GB` | `cache.manga.max_gb` | `10` | 漫画图片缓存配额（GiB） |
| `LEGADO_AUDIO_CACHE_MAX_GB` | `cache.audio.max_gb` | `20` | 有声书音频缓存配额（GiB） |
| `LEGADO_STATIC_DIR` | `server.static_dir` | *(内置嵌入)* | 可选外部静态目录，覆盖内嵌前端 |
| `LEGADO_CONFIG_FILE` | *(仅环境变量)* | — | 显式指定 `config.yaml` 路径 |
| `LEGADO_DB_TYPE` | `database.type` | `sqlite` | 数据库类型（还支持外部 PostgreSQL） |

</details>

---

## 测试与质量

- **Rust**：`cargo test` —— 34 个测试（31 个模块单测 + 3 个端到端集成测试，覆盖 HTTP / Multipart / WebDAV / 7 文件备份往返 / React 静态资源 / WebSocket）。源码约 26,800 行 Rust。
- **前端**：`npm --prefix web test` —— 72 个测试文件、514 个用例，覆盖分页几何、阅读器交互与竞态、书架分页、TTS、PWA 与 i18n 一致性。
- **CI**：GitHub Actions 在 Node 22 + stable Rust 上执行前端构建、`cargo test` 与 `cargo build --release`。

---

## 上游致谢与许可

- 本项目基于 **[lukelzlz/legado-server](https://github.com/lukelzlz/legado-server)**（Kotlin / Ktor）重写为 Rust，并沿用其 React 19 + TypeScript + Vite 前端与 Kindle `/simple/` 界面设计。
- 上游灵感来源：**[Legado（开源阅读）](https://github.com/LegadoTeam/legado)** 与 **[hectorqin/reader](https://github.com/hectorqin/reader)**。
- 生态依赖：`axum`、`tokio`、`rusqlite`、`rquickjs`、`rust-embed`、`react`、`vite`、`opencc-js`、`@fontsource-variable/noto-serif-sc`、Microsoft Edge TTS 等。
- 遵循 **GNU General Public License v3.0 (GPL-3.0)** 开源协议，详见 [`LICENSE`](./LICENSE)。

> **隐私与内容说明**：本仓库、镜像、截图与发布说明均不包含任何个人数据、私有部署地址、凭据或第三方站点配置；所有内容与规则均由部署者在自己的实例中本地管理。
