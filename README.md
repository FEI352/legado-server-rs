# legado-server-rs

[Legado Server](https://github.com/lukelzlz/legado-server) 的全功能 **Rust** 重写版（单二进制部署，内置上游 React 19 Web UI 与 Kindle `/simple/` 墨水屏界面，100% 兼容 SQLite WAL 数据库结构与前后端 API / WebSocket / WebDAV 协议）。

> **Upstream Attribution & License / 上游致谢与协议**
> 本项目基于 [`lukelzlz/legado-server`](https://github.com/lukelzlz/legado-server)（Kotlin / Ktor）重写后端为 Rust，并直接复用其 React 19 + TypeScript + Vite 前端（`web/`）及墨水屏极简界面（`assets/simple/`）。
> 遵循上游 **GNU General Public License v3.0 (GPL-3.0)** 开源协议，详见 [`LICENSE`](./LICENSE)。

---

## 核心特性 (Features)

- **极低内存与单二进制交付**：基于 Rust (`axum` 0.8 + `tokio` + `rusqlite` bundled + `rquickjs` QuickJS + `rust-embed`)，将 React 19 生产包与 `/simple/` 界面直接编译进单一可执行文件，零 JVM 冷启动与堆内存负担。
- **100% 上游 SQLite WAL 架构兼容**：完整实现 23 张数据表、26 条索引、启动自动列迁移与 v3 缓存目录布局迁移（`<data>/{covers,comic,images,audio}` 无中文名哈希定位 + 原子 `.part` 落盘）。
- **Legado 书源规则引擎 + QuickJS 沙箱**：
  - 完整支持 `@css:`、Legado `@` 链式选择器（`id.`/`tag.`/`class.`/`.N`/`children`/`!0:1`）、JsonPath、`##regex##repl`、`{{...}}`、`@js:`/`<js>...</js>`、`mainJs` JS 书源与 `data:;base64,...` 聚合书源。
  - 内置 QuickJS 沙箱（64 MiB 内存上限 + 15s 中断超时）并完整桥接 `java.*`（含 HTTP/AES/DES/MD5/Base64/Hex/`toNumChapter`/`t2s`/`getString`）、`source.*`、`cookie.*`、`book.*`（实时变量同步）、`chapter.*`。
  - 强化 SSRF 防护：拦截环回、私网、链路本地、CGNAT `100.64.0.0/10`、IPv6 ULA `fc00::/7` 与元数据地址，并在所有重定向跳点重复校验（补齐上游 WebViewProxy 重定向校验缺口）。
- **全模态阅读与离线缓存**：
  - **小说**：并发离线章节缓存、断点续传、正文插图安全清洗（`@@LEGADO-ILLUSTRATION-N@@`）与本地插图缓存、替换净化规则与重洗（Reclean）、全局本地搜索（书架 / 目录 / 正文片段）。
  - **本地书解析**：TXT（BOM / UTF-8 / GB18030 自动探测 + 正则分章 + 4000 字兜底分页）与 EPUB（OPF / NCX / EPUB3 Nav / Spine + 4 级封面提取与 SVG 转义兜底）。
  - **漫画 & 有声书**：章节清单、并发限流拉取、HTTP `206 Partial Content` 字节范围流式分发、滑动窗口配额 GC（默认漫画 10 GiB / 音频 20 GiB，90%→75% 滞回回收 + Pin 豁免）、三类独立定时自动缓存调度器。
- **语音朗读 (TTS)**：
  - 内置微软 Edge TTS WebSocket 合成（`Sec-MS-GEC` Windows FILETIME 签名 + 13 个内置音色）、自定义 HTTP TTS（`httpTTS.json` + JS 模板渲染）、流式朗读会话（144B MP3 静音前导帧 + 帧级时长估算 + SSE `chunk_start`/`chunk_end`/`tts_error` 事件流）。
- **完整 WebDAV Class 1/2 & Legado 备份 / 进度同步**：
  - `/webdav` 支持 `OPTIONS`、`PROPFIND`、`PROPPATCH`、`GET`、`HEAD`、`PUT`、`DELETE`、`MKCOL`、`COPY`、`MOVE`、`LOCK`、`UNLOCK`，兼容 HTTP Basic 与浏览器 Session 双轨认证。
  - 7 文件标准 Legado 备份 ZIP 导出/导入（`bookGroup.json` / `bookmark.json` / `bookshelf.json` / `bookSource.json` / `httpTTS.json` / `replaceRule.json` / `rssSources.json`）与定时/关闭触发自动导出。
  - `bookProgress/` 双向进度同步（按小说/听书/漫画严格后缀隔离 + 三级标题对齐合并）。
- **内置浏览器代理与书源导入**：
  - WebView 反向代理（30 分钟票据、eTLD+1 域名白名单、Cookie 收割、HTML/CSS 重写、`legado://` 与 `yuedu://` 导入拦截、设置中心结果自动采集）。
  - 两步预审网络/本地书源导入、订阅定时更新、RSS 源与在线导入分派。

---

## 快速开始 (Quick Start)

### Docker Compose

```bash
cp .env.example .env
# 编辑 .env 设置 ADMIN_PASSWORD
docker compose -f compose.server.yml up -d --build
```

服务默认监听 `http://localhost:8080`，墨水屏极简界面位于 `http://localhost:8080/simple/`（或 `/kindle`）。

### 从源码编译运行

环境要求：Node.js 20+、Rust 1.85+（支持 Edition 2024）。

```bash
# 1. 构建 React 19 前端（将被嵌入 Rust 二进制）
cd web && npm ci && npm run build && cd ..

# 2. 编译 Release 二进制
cargo build --release

# 3. 启动服务
ADMIN_PASSWORD="your-strong-password" LEGADO_SECURE_COOKIES=false ./target/release/legado-server-rs
```

### 重置管理员密码 CLI

```bash
LEGADO_DATA_DIR=/data ./target/release/legado-server-rs reset-password "new-password"
```

---

## 环境变量与配置 (Configuration)

优先级：**环境变量 > `config/config.yaml` > 内置默认值**。首次运行若未设置任何核心环境变量，将在程序目录生成 `config/config.yaml` 并退出提示配置。

| 环境变量 | YAML 键 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- |
| `LEGADO_HOST` | `server.host` | `0.0.0.0` | 监听地址 |
| `LEGADO_PORT` | `server.port` | `8080` | 监听端口 |
| `LEGADO_DATA_DIR` | `data.dir` | `/data` 或 `./data` | 数据根目录 |
| `LEGADO_DATABASE` | `database.sqlite.file` | `<data>/legado.sqlite` | SQLite 数据库路径 |
| `ADMIN_PASSWORD` | `auth.password` | *(首次必填)* | 初始管理员密码（PBKDF2-SHA256 600k 轮） |
| `LEGADO_SECURE_COOKIES` | `auth.secure_cookies` | `true` | Cookie `Secure` 标志（纯 HTTP 内网请设 `false`） |
| `LEGADO_MANGA_CACHE_MAX_GB` | `cache.manga.max_gb` | `10` | 漫画图片缓存配额（GiB） |
| `LEGADO_AUDIO_CACHE_MAX_GB` | `cache.audio.max_gb` | `20` | 有声书缓存配额（GiB） |
| `LEGADO_STATIC_DIR` | `server.static_dir` | *(内置嵌入)* | 可选外部静态目录覆盖内置 `web/dist` |

---

## 测试 (Testing)

```bash
cargo test
```

涵盖 21 项核心模块单元测试与全链路 HTTP / Multipart / WebDAV / 7 文件 Legado 备份往返 / React 19 静态资源 / WebSocket 流式搜索集成测试。
