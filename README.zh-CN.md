<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="./assets/logo.png">
  <img alt="Huma logo" src="./assets/logo.png" width="96">
</picture>

# Huma

**面向 AGI 时代的纯 Rust 多端 AI 编程会话资产管理与高并发同步引擎。**

跨 **33 款 AI 编程工具（Harness）**、多台设备与自有云存储无缝同步、全文检索、并发分叉、汇总与跨工具续聊——单二进制原生 **Huma Desktop** 桌面端（零 CLI、零 `git`、零 `rclone` 依赖），并支持可选的企业级自托管 **`huma-server`**。

[![CI](https://github.com/langchou/huma/actions/workflows/ci.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/ci.yml)
[![Release](https://github.com/langchou/huma/actions/workflows/release.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)

[English](./README.md) · **简体中文**

[安装 Huma Desktop](#安装-huma-desktop) · [为什么是 Huma v2](#为什么是-huma-v2) · [双模同步（Mode A / Mode B）](#双模同步mode-a-与-mode-b) · [安全体系（DLP 与 HUMAENC2）](#安全体系分层-dlp-与-humaenc2) · [支持的 33 款 AI 工具](#支持的-33-款-ai-编程工具) · [自托管 `huma-server`](#自托管-huma-servermode-b) · [架构设计](#架构设计) · [开发与贡献](#开发与贡献)

</div>

---

## 为什么是 Huma v2？

AI 辅助开发沉淀了最宝贵的工程上下文（架构取舍、排错轨迹、工具调用与产物），但它们长期分散在各台电脑的本地数据库里。

**Huma v2** 彻底告别旧版 Git 单仓与 Bun CLI 运行时，全面演进为**纯 Rust Cargo Workspace**（`huma-core`、`huma-storage`、`huma-adapters`、`huma-server`），直接进程内嵌于 **Huma Desktop**（Tauri v2 + React 19）：

| 核心痛点 | Huma v2 的架构解法 |
| :--- | :--- |
| **需要装 CLI、配 `git`/`rclone` 或维护独立后台进程** | **零 CLI、零 `git`、零 `rclone` 依赖。** Huma Desktop 将完整 Rust 核心引擎与进程内 Tokio 托盘同步服务融为单一原生二进制，零子进程开销、首屏 `<20ms` 秒开。 |
| **多台电脑并发开发或中途切换 AI 工具容易互相覆盖** | **Multi-Head Fork-First 因果 DAG。** 每个逻辑会话拥有全局唯一 `UUIDv7` 主键，支持按设备与工具演进 `1..N` 条独立 `SessionHead`。电脑 A 用 Antigravity 跑长任务的同时，电脑 B 可用 Claude Code / Codex 分叉续写，零冲突零覆盖，并支持随时在桌面端显式 **Synthesize（多 Head 汇总）**。 |
| **全量克隆缓慢、`.db`/`.pb` 状态镜像占满流量与磁盘** | **按需懒加载（On-Demand Lazy Hydration）+ FastCDC 分块去重 + Zstd。** 本地 SQLite（WAL + FTS5 三元组及中英文全文检索）与文本 Turn 毫秒级自动同步；大体积原生二进制镜像按 FastCDC 内容分块去重并默认**按需拉取**（也可按远端切换为 `eager` 全量热备）。 |
| **云存储厂商锁定或共享清单写锁冲突** | **Mode A（零服务端纯 Rust）** 采用无锁 **Per-Writer 分区纯追加 WAL**，纯 Rust 原生直连 S3、Cloudflare R2、阿里云 OSS、MinIO、WebDAV/NAS、Google Drive REST PKCE 与本地同步目录（保留可选 `rclone://` 通道）。团队协作可平滑升级至 **Mode B（`huma-server`）**，获得 PostgreSQL/SQLite 行级 MVCC、预签名对象直传、RBAC 与 SSE 实时推送。 |
| **敏感密钥意外泄露至云端或缺乏企业合规治理** | **前置分层 DLP + `HUMAENC2` 双档信封加密。** 在哈希与加密之前对 Canonical Turn 与文本产物强制执行确定性脱敏，上传前扫描原生二进制镜像（支持 `StripMirror` / `AllowWithWarning` / `BlockSession`），所有云端对象统一采用 **零知识 E2EE** 或 **企业 KMS** 加密。 |
| **旧版 v1 历史会话如何安全无损升级** | **内置零 `git` 依赖的 `v1 → v2` 可视化迁移向导**，直接将 `~/.huma/repo/` 无损导入隔离的 `~/.huma/v2/`（绝不破坏旧数据），并保留一键 **导出为 Git 仓库布局** 逃生舱。 |

---

## 安装 Huma Desktop

Huma Desktop 是基于 **Tauri v2 + React 19** 构建的跨平台原生桌面客户端（支持 **macOS、Windows、Linux**），集成系统托盘/菜单栏便当浮窗、进程内 Tokio 后台同步引擎、多 Head 族谱树、FTS5 全文检索、DLP 审计中心、存储压缩/垃圾回收面板与全自动应用内更新。

### 一键免隔离安装（macOS & Linux）

```bash
curl -fsSL https://github.com/langchou/huma/releases/latest/download/install-desktop.sh | sh
```

脚本强制校验官方 `SHA256SUMS`（macOS 同时验证 `codesign --verify --deep --strict`），自动清除 macOS 隔离属性并刷新 LaunchServices / Dock 图标缓存，原子安装 `Huma.app`（Apple Silicon & Intel）或 `Huma.AppImage`（Linux x64）。

### 前往 [GitHub Releases](https://github.com/langchou/huma/releases/latest) 直接下载

- **macOS（Apple Silicon & Intel）**：`Huma-darwin-arm64.dmg` / `Huma-darwin-x64.dmg`（同步提供自更新 `.zip`）
- **Windows（x64）**：`Huma-windows-x64-setup.exe`（NSIS 安装包，支持退出静默自更新）
- **Linux（x64）**：`Huma-linux-x64.AppImage`（支持应用内自更新）或 `Huma-linux-x64.deb`

> **正在使用旧版 Huma Desktop `v0.3.4`？** 现有客户端会自动通过应用内自更新器检测、校验（`SHA256SUMS` + `codesign`）并无缝升级到 v2。首次启动 v2 时，**v1 → v2 迁移向导**会自动识别 `~/.huma/repo/` 并引导一键无损迁移至 `~/.huma/v2/`。

> **macOS Gatekeeper 与签名说明**：发布流水线在配置 Apple 证书与公证 Secrets 后会自动启用 Developer ID 硬化运行时签名与公证。对于临时签名的社区构建，推荐使用上方 `install-desktop.sh` 脚本完成校验并清理隔离属性。

### 桌面端核心能力

- **菜单栏/托盘下拉浮窗与亚 20ms 本地秒开**：Alabaster（浅色）与 Matte Obsidian（深色）编辑风便当 UI，直连本地 SQLite WAL，实时呈现日/周活跃趋势、云端配额环形图与后台同步控制。
- **多 Head 族谱树、FTS5 秒级全文检索与跨工具还原**：支持中英文全文检索会话与对话轮次，直观查看跨设备/跨工具 `SessionHead` 血缘图、创建分叉、多 Head 汇总（Synthesize）、按需触发原生镜像水合（Hydrate），并一键写回目标 AI 工具原生存储或生成便携 `HANDOFF.md`。
- **33 款 AI 工具独立开关与零系统调用 macOS TCC 防护**：独立 **Agent** 视图配官方原版图标与 `已连接 / 未连接` 开关；内置纯词法零系统调用 macOS TCC 路径防护（绝不触碰 `~/Desktop`、`~/Documents`、`~/Downloads`、`~/Library/Mobile Documents`）与 **权限与隐私** 中心。
- **进程内 Tokio 同步引擎与低占用性能模式**：支持 **节能（Eco）**、**均衡（Balanced）**、**快速（Fast）** 三档策略、空闲感知快照、Agent 分片轮询、实时 `~/.huma/v2/sync.log` 日志查看与退出优雅刷盘。
- **云端远端管理、配额监控与显式存储维护**：向导式配置 **Cloudflare R2**、**Google Drive（纯 Rust PKCE OAuth）**、**S3 / MinIO / 阿里云 OSS**、**WebDAV / NAS**、**本地同步文件夹**、**企业 `huma-server`** 以及可选 **`rclone://`**；按远端配置 **懒加载策略**（`on-demand` / `eager`）与 **加密档位**（`E2EE` / `Enterprise KMS`），内置带 Dry-Run 演练预览的 **WAL 压缩成 Epoch（Compact）** 与 **安全宽限期垃圾回收（GC）**。
- **安全卸载**：前往 **设置 › 常规 › 危险区域** 可视化预览并卸载，或运行下方独立 POSIX 卸载脚本（默认完整保留 `~/.huma/` 本地会话与凭据，除非显式传入 `--purge`）：
  ```bash
  curl -fsSL https://github.com/langchou/huma/releases/latest/download/uninstall.sh | sh -s -- --yes
  ```

---

## 双模同步（Mode A 与 Mode B）

Huma v2 严格采用**数据面（不可变内容寻址 `.hpack` 批处理包与 FastCDC `.hchk` 数据块）与目录控制面（`SyncCatalog` Trait）分离**架构：

### Mode A — 零服务端纯 Rust 对象存储

日常同步采用**按写入节点分区的纯追加 WAL**（`v2/writers/<deviceId>/wal/<hlc>-<ulid>.hwal`）——写路径 0 锁、0 条件写风暴、0 后台自动删文件。**Epoch 压缩**（`v2/epochs/*.hepoch`）与 **安全宽限期 GC**（默认 7 天）仅在桌面端显式触发并支持 Dry-Run 预览。

| 存储后端 | URL 格式 | 外部依赖 | 核心特性 |
| :--- | :--- | :--- | :--- |
| **Cloudflare R2** | `r2://...` / `s3://...` | **无**（纯 Rust SigV4） | 原生 S3 SigV4 签名，10 GB 免费额度监控，无需安装 `wrangler` |
| **Google Drive** | `gdrive://...` | **无**（纯 Rust REST + PKCE） | 内置本机回环 OAuth2 PKCE 授权、断点续传上传与 15 GB 额度条 |
| **Amazon S3 / MinIO / 阿里云 OSS** | `s3://...` / `oss://...` | **无**（纯 Rust SigV4） | 原生 SigV4 与自定义端点支持、FastCDC 去重上传 |
| **WebDAV / NAS** | `webdavs://...` / `webdav://...` | **无**（纯 Rust HTTP） | 兼容坚果云、Nextcloud、群晖 NAS、Alist，支持自动 `MKCOL` 与中文路径 |
| **本地同步文件夹** | `file:///path/to/vault` | **无**（纯 Rust 本地 FS） | 原子本地对象库，交由 iCloud / Syncthing / Dropbox / NAS 挂载同步 |
| **通用 `rclone://`（可选）** | `rclone://<remote>/<path>` | 可选 `rclone` 二进制 | 兼容 70+ 冷门网盘与加密通道的扩展逃生舱 |

### Mode B — 企业级自托管 `huma-server`

面向需要团队协作、权限隔离与合规治理的工程团队：
- **预签名直传不经过控制面**：`POST /v2/objects/presign` 执行批量哈希秒传去重并签发短期预签名 URL，大体积 `.hpack` / `.hchk` 直传企业自有 S3 / R2 / MinIO / OSS。
- **双存储驱动**：内置 **PostgreSQL**（企业高并发生产推荐，行级 MVCC）与 **SQLite**（小团队单二进制零运维开箱即用）。
- **实时 SSE 推送与治理**：提供 `POST /v2/sync/push`、`GET /v2/sync/pull`、`GET /v2/sync/stream`（SSE 实时变更推送）、组织/项目级 RBAC、KMS 密钥托管、合规审计日志与加密擦除（Crypto-Shredding）。

---

## 安全体系：分层 DLP 与 `HUMAENC2`

1. **前置分层 DLP 引擎（`crates/huma-core/src/dlp`）**：
   - 在计算 `turnHash` 与加密打包**之前**执行。
   - 对 Canonical Turn 与文本 Artifact 中命中的高置信度凭据（云密钥、LLM API Key、SSH/TLS 私钥、JWT、数据库连接串及自定义规则）确定性脱敏为 `[REDACTED:<RULE>:<sha8>]`。
   - 对原生二进制镜像（`.db` / `.pb`）执行只读字节/UTF-8 扫描，支持三种门控策略：**`StripMirror`**（安全默认——自动剥离含密镜像、保留已脱敏文本 Turn 以便安全重建）、**`AllowWithWarning`**（私有 E2EE 桶告警放行）或 **`BlockSession`**。
2. **`HUMAENC2` 双档信封加密（`crates/huma-core/src/crypto`）**：
   - 统一认证加密帧（`Zstd` + `AES-256-GCM`），每个项目或高敏会话拥有独立 256-bit DEK 并支持 `keyId` 密钥轮换（同时保留 `HUMAENC1` / `HUMACMP1` 只读解码器用于 v1 迁移）。
   - **档位 1 — Zero-Knowledge E2EE**：KEK 仅保存在客户端（Argon2id/scrypt 主口令或 X25519 多人公钥信封），云存储与 `huma-server` 均无法解密，全文检索完全在本地 SQLite FTS5 执行。
   - **档位 2 — Enterprise KMS**：KEK 托管于 AWS KMS / GCP KMS / HashiCorp Vault；对象存储始终强密文，成员离职时吊销 KEK 并轮换 DEK 即可即时撤权，同时支持内网 `huma-server` 建立全局检索与合规审计。
3. **本机凭据隔离**：远端密钥与加密配置仅存于 `~/.huma/credentials.json`（权限 `0600`），绝不上传云端。

---

## 支持的 33 款 AI 编程工具

`crates/huma-adapters` 以纯 Rust 原生支持全部 **33 款会话型 AI 编程工具**（100% 对齐 Magpie 目录），内置严格只读 SQLite + WAL 快照回退、零系统调用 macOS TCC 防护、基于 UUIDv5 的多 Head 防覆盖原生写回、写入前自动备份及跨工具便携 `HANDOFF.md` 接力：

| 工具家族 | Harness 标识 | 原生摄取与还原能力 |
| :--- | :--- | :--- |
| **Antigravity 与 Gemini** | `antigravity`（Desktop + Insiders）、`agy-cli`、`gemini-cli` | `.db` / `.pb` 原生镜像 + SQLite 镜像恢复、Desktop ↔ CLI 双向互迁、Gemini 会话摄取 |
| **Claude 家族** | `claude-code`、`claude-desktop`、`qoder`、`qoder-cn` | 原生项目 JSONL 读写（支持 `claude --resume` 直接回翻） |
| **OpenAI Codex** | `codex` | 原生 rollout JSONL 读写（支持 `codex resume` 直接回翻） |
| **OpenCode 与 Cursor** | `opencode`、`cursor` | 只读 SQLite 与旧版 JSON/工作区摄取 + 便携 `HANDOFF.md` |
| **Kimi / Moonshot** | `kimi`、`kimi-code` | 原生 `context.jsonl` + `wire.jsonl` + `state.json` 写回 |
| **ZCode** | `zcode` | 事务级 SQLite `session` / `message` / `part` 写回 |
| **Pi 树状 JSONL 家族** | `pi`、`pi-desktop`、`omp`、`stepcode`、`raft`、`cindy` | 原生 v3 树状 JSONL 与 `pi.sqlite` 写回 |
| **WorkBuddy / CodeBuddy** | `workbuddy`、`workbuddy-ai`、`codebuddy` | 原生 JSONL + SQLite 写回与嵌套项目摄取 |
| **其他主流 AI 编程工具** | `cline`、`droid`、`grok`、`dsh`、`hermes`、`devin`、`minimax-code`、`catpaw`、`amp`、`openfang`、`liveagent`、`alma`、`openmausbot`、`dim` | 声明式 JSONL/SQLite 驱动摄取 + 跨工具便携 `HANDOFF.md` 还原 |

---

## 自托管 `huma-server`（Mode B）

前往 [GitHub Releases](https://github.com/langchou/huma/releases/latest) 下载对应平台的单文件二进制（`huma-server-linux-x64`、`huma-server-linux-arm64`、`huma-server-darwin-arm64`、`huma-server-darwin-x64`），或通过 Cargo 从源码编译：

```bash
# 快速启动（小团队单二进制 SQLite 零运维模式）
./huma-server \
  --bind 0.0.0.0:8787 \
  --database-url sqlite://./huma-server.db \
  --default-org acme \
  --admin-token "replace-with-strong-secret-token" \
  --s3-bucket acme-huma-sessions \
  --s3-region us-east-1

# 企业生产 PostgreSQL 模式（通过环境变量配置）
HUMA_SERVER_BIND=0.0.0.0:8787 \
HUMA_SERVER_DATABASE_URL="postgres://huma:password@db.internal:5432/huma" \
HUMA_SERVER_DEFAULT_ORG="acme" \
HUMA_SERVER_ADMIN_TOKEN="replace-with-strong-secret-token" \
HUMA_SERVER_S3_BUCKET="acme-huma-sessions" \
HUMA_SERVER_S3_ENDPOINT="https://s3.internal.example" \
HUMA_SERVER_S3_REGION="auto" \
HUMA_SERVER_S3_ACCESS_KEY_ID="..." \
HUMA_SERVER_S3_SECRET_ACCESS_KEY="..." \
  ./huma-server
```

随后打开 **Huma Desktop › 云端远端 › 企业 `huma-server`**，填入服务地址（`https://huma.internal.example`）与 Bearer Token，校验连通后即可开启基于 SSE 的实时协同同步。

---

## 架构设计

```mermaid
flowchart TD
    subgraph Desktop["Huma Desktop (Tauri v2 + React 19 — 单一原生进程)"]
        UI["React 19 Editorial Bento 前端 (多 Head 族谱树 · FTS5 检索 · DLP · GC · 迁移向导)"]
        TAURI["apps/desktop/src-tauri (进程内 IPC 与内置 Tokio 托盘同步服务)"]
        ADAPT["crates/huma-adapters (33 款纯 Rust 适配器 · TCC 零弹窗防护)"]
    end

    subgraph Core["本地核心引擎 (crates/huma-core · ~/.huma/v2/)"]
        DB["SQLite 索引 (WAL + FTS5 三元组 + 多 Head 血缘图)"]
        CAS["本地 CAS (FastCDC 分块 + Zstd · 不可变 Pack / Chunk)"]
        SEC["分层 DLP -> HUMAENC2 (零知识 E2EE / 企业 KMS)"]
    end

    subgraph Sync["双模同步层 (crates/huma-storage)"]
        DATA["数据面: 纯 Rust S3 / R2 / OSS / WebDAV / GDrive / Local (+ rclone)"]
        MODEA["Mode A (零服务端): Per-Writer 纯追加 WAL + 显式 Compact/GC"]
        MODEB["Mode B (企业服务): crates/huma-server (Postgres/SQLite MVCC · RBAC · SSE)"]
    end

    UI <--> TAURI
    TAURI <--> ADAPT
    TAURI <--> DB
    ADAPT --> DB
    DB <--> CAS --> SEC
    SEC --> DATA
    SEC --> MODEA
    SEC --> MODEB
    MODEB -. "预签名对象直传" .-> DATA
```

<details>
<summary>Cargo Workspace 与本机 <code>~/.huma/v2/</code> 目录布局</summary>

```text
huma/
├── Cargo.toml                  # 纯 Rust Cargo Workspace 根目录
├── docs/ARCHITECTURE_V2.md     # 完整 Huma v2 架构 RFC（ADR-1 ~ ADR-12）
├── crates/
│   ├── huma-core/              # 领域模型、UUIDv7、HLC、SQLite WAL+FTS5、FastCDC CAS、DLP、HUMAENC2、v1 迁移器、Git 导出器
│   ├── huma-storage/           # 纯 Rust 对象存储客户端（S3/R2/OSS/WebDAV/GDrive/Local + rclone）、Mode A WAL、Mode B 客户端
│   ├── huma-adapters/          # 33 款 AI 编程工具纯 Rust 适配器 + 通用 JSONL/SQLite 声明式驱动
│   └── huma-server/            # 单二进制企业级 Sync Catalog Server（Postgres / SQLite + 预签名直传 + RBAC + SSE）
└── apps/desktop/               # Tauri v2 + React 19 桌面客户端（独立前端工程 + 进程内 Rust 宿主）
```

```text
~/.huma/
├── config.json                 # 设备 ID、远端配置、DLP 与懒加载策略（不含密钥）
├── credentials.json            # 本机隔离凭据与密钥（权限 0600，绝不上传）
├── device-paths.json           # 本机绝对路径 <-> 项目指纹映射
└── v2/
    ├── index.db                # SQLite WAL + FTS5 全文索引与多 Head 血缘图
    ├── cas/                    # 内容寻址不可变批处理包（.hpack）与 FastCDC 数据块（.hchk）
    └── sync.log                # 进程内 Tokio 后台同步诊断日志
```

</details>

完整技术设计详见 [**`docs/ARCHITECTURE_V2.md`**](./docs/ARCHITECTURE_V2.md)（包含 ADR-1 ~ ADR-12 全链路架构决策）。

---

## 开发与贡献

**环境要求**：Rust stable（`>= 1.82`）与 Bun（`>= 1.2`，用于构建 React/Vite 桌面前端与执行 Tauri 打包脚本）。

```bash
git clone https://github.com/langchou/huma.git
cd huma

# 检查并测试全部 Rust Workspace Crate（core / storage / adapters / server / desktop 宿主）
bun run rust:clippy        # cargo clippy --workspace --all-targets -- -D warnings
bun run rust:test          # cargo test --workspace

# 校验与启动 Huma Desktop 前端 / 桌面端应用
cd apps/desktop && bun install --frozen-lockfile && cd ..
bun run desktop:typecheck  # tsc --noEmit (apps/desktop)
bun run desktop:test       # bun test src/lib/__tests__ (apps/desktop)
bun run desktop:dev        # 以开发模式启动 Huma Desktop（Tauri v2 + Vite）

# 打包跨平台 Huma Desktop 安装包（.dmg/.zip、.exe、.AppImage/.deb）
bun run build:desktop

# 本地运行自托管企业服务端 huma-server
bun run server:run -- --help
```

欢迎提交 Issue 和 Pull Request！

## 开源协议

[MIT](./LICENSE) © 2026 [langchou](https://github.com/langchou)
