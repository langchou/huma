<div align="center">

# `huma`

**面向 AI Coding Session 的 Git 原生版本控制与可自托管 Session Hub。**

像用 GitHub 管理代码一样管理你的 AI 编程会话：一键部署个人云端 Hub、浏览器授权多端克隆、分支化、语义对比、跨工具还原——零污染业务代码仓库。

[![CI](https://github.com/langchou/huma/actions/workflows/ci.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/ci.yml)
[![Release](https://github.com/langchou/huma/actions/workflows/release.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)

[English](./README.md) · **简体中文**

[快速安装](#-快速安装) · [Huma Host 云端托管](#-huma-host你的个人-session-hub) · [第二台电脑一键接入](#-第二台电脑一键克隆接入) · [自由切换存储后端](#%EF%B8%8F-自由选择存储后端) · [使用指南](#-使用指南) · [架构设计](#-架构设计)

</div>

---

```bash
# 电脑 A — 一行命令自动弹开浏览器登录 Cloudflare 点一下授权即可挂载 R2（零 Server、零手动配密钥！）
$ huma mount cloudflare
Mounted Cloudflare R2 via browser OAuth!
  Remote:    origin [cf-r2] → cf-r2://huma-storage
  Bucket:    huma-storage (newly created)

$ huma sync
Committed [main 1803161] huma: sync snapshot (+41 turn(s), 2 artifact(s))
Push [cf-r2] origin/main — Pushed bundle for main (1803161)

# 电脑 B — 同样只敲这一行！浏览器点一下 Cloudflare 授权，自动发现已有存储桶并拉取全部会话！
$ huma mount cloudflare
Mounted Cloudflare R2 via browser OAuth!
  Pull:      Joined remote repository: adopted origin/main (1803161)
  Sessions:  3 project(s), 12 session(s)

$ huma checkout refactor-auth-pipeline --to claude-code
```

> 如果想给同一个 R2 桶再套一层类似 GitHub 的 **Web 网页门户**（手机/任意浏览器查看会话、按设备吊销 Token），随时执行 **`huma host deploy`** 即可，底层存储 100% 互通、数据零迁移。

---

## 为什么做 `huma`？

AI 辅助开发过程中沉淀了最宝贵的工程上下文（架构取舍、排错轨迹、计划文档与产物），但今天它们被困在各台电脑的本地孤岛里：

| 痛点 | `huma` 的解法 |
| :--- | :--- |
| **纯靠网盘/硬盘多端同步，新电脑配置和克隆都很麻烦** | 内置 **Huma Host**（类似个人私有 GitHub 门户），支持 **Cloudflare Workers + R2** 与 **Docker / `huma serve`**。新设备一行 `huma login <url> --clone` 浏览器点一下即可克隆全部会话。 |
| **在命令行配一堆 Token / Bucket / Secret 心智负担重** | `huma host deploy` 自动弹开浏览器做 Cloudflare OAuth（`wrangler login`），自动建 R2 Bucket、自动写 Secret、部署 Worker 并绑定本机 CLI。 |
| **不想污染公司或开源项目的业务代码仓库** | 业务目录零侵入。自动通过 **Git Root Commit + 标准化 Remote URL 指纹** 将会话归档到隔离的 `~/.huma/repo/` 真 Git 仓库。 |
| **两台电脑离线并行开发容易覆盖冲突** | 每轮对话拆为独立文件（`0001_<device>_<hash>.json`），远端分叉自动落入 `device/<deviceId>/<branch>`，绝不强推覆盖。 |
| **不想被单一托管方式或云盘绑定** | 既可用 **Huma Host**（含 Web 门户），也可随时用 `huma remote set-url` 热切换至 **原生 Git**、**原生 WebDAV**（坚果云/NAS/Alist）、**原生 S3 / R2 / MinIO** 或 **rclone://**。 |
| **想把历史节点带到另一个 AI 工具续聊** | `huma checkout <ref>:<session> --to <harness>` 可从任意历史 Commit/Checkpoint 还原并生成 Antigravity 续聊或跨工具便携 `HANDOFF.md`。 |

---

## ⚡ 快速安装

### 独立二进制一键安装（macOS / Linux — 推荐，无需 Node 或 Bun）

```bash
curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh
```

脚本自动识别系统与架构（`darwin-arm64` / `darwin-x64` / `linux-x64` / `linux-arm64`），下载 GitHub Releases 预编译单文件二进制并校验 SHA-256，安装至 `~/.local/bin/huma`（未命中 Release 时自动回退源码编译）。二进制内置了 Cloudflare Worker 部署包，无需克隆仓库即可直接运行 `huma host deploy`。

<details>
<summary>其他安装方式（Bun / npm / 源码编译）</summary>

```bash
# 通过 Bun 或 npm 全局安装
bun install -g huma-git
npm install -g huma-git

# 自定义安装目录或版本
HUMA_INSTALL_DIR=/usr/local/bin HUMA_VERSION=v0.2.0 \
  curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh

# 从源码编译（需 Bun >= 1.3）
git clone https://github.com/langchou/huma.git
cd huma
bun install
bun run build:binary
install -m 755 dist/huma ~/.local/bin/huma
```

</details>

---

## 🌐 Huma Host（你的个人 Session Hub）

Huma Host 是基于 **Hono** 构建的双运行时服务端（一份代码同时支持 **Cloudflare Workers + R2** 与 **Docker / 本机单进程**），内置开箱即用的 **Huma Hub Web 门户**：
- 按项目 / 分支 / Checkpoint 浏览所有同步的 AI 会话、完整 Turns、思考链、`context.md` 与 Artifacts 预览/下载；
- 一键复制任意会话的 `huma checkout` / 跨工具 handoff 命令；
- 签发、吊销按设备隔离的 API Token，并支持浏览器一键批准新设备登录。

### 方式一：一键部署到 Cloudflare Workers + R2（推荐，浏览器 OAuth 授权）

不用去后台手动抄 API Token，直接在终端执行：

```bash
huma host deploy
```

CLI 会自动：
1. 弹开浏览器完成 Cloudflare OAuth 登录授权（`wrangler login`）；
2. 自动创建 R2 存储桶（默认 `huma-storage`，免费额度 10 GB/月）；
3. 自动生成强随机 `HUMA_ADMIN_TOKEN` 并加密写入 Worker Secret；
4. 部署 Huma Host Worker 与 Web 门户，并自动配置本机 `origin` 远端与打开门户页面。

<details>
<summary>自定义 Worker 与 R2 名称</summary>

```bash
huma host deploy \
  --name my-huma-hub \
  --bucket my-huma-storage \
  --remote origin
```

</details>

### 方式二：Docker 自托管（VPS / 群晖 NAS / HomeLab）

```bash
git clone https://github.com/langchou/huma.git
cd huma
docker compose up -d
```

访问 `http://localhost:8787`（首次启动自动生成 `HUMA_ADMIN_TOKEN` 并落盘至 `/data/.admin-token`，可通过 `docker compose logs huma-host` 查看，也可在 `.env` 中预设）。

### 方式三：本机单命令启动

```bash
huma serve --host 0.0.0.0 --port 8787 --open
```

---

## 💻 第二台电脑一键克隆接入

在新电脑或办公电脑上，只需两步：

```bash
# 1. 安装 huma
curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh

# 2. 登录并拉取全部会话（自动弹开浏览器，点击 "Approve Device" 即完成授权！）
huma login https://huma-host.you.workers.dev --clone

# 3. 查看会话、一键续聊、开启后台自动同步
huma list --all
huma checkout <session-slug>
huma daemon start
```

> **无桌面 / SSH 远程服务器？** 在 Huma Hub 网页端点击 `+ Connect Device` 生成设备 Token，然后直接运行：
> ```bash
> huma login https://huma-host.you.workers.dev --token huma_tok_... --clone
> ```

---

## ☁️ 自由选择存储后端

如果你不想部署服务端，也可以直接挂载任意网盘、对象存储或私有 Git 仓库；随时通过 `huma remote set-url origin <url>` 无缝切换。凭据严格保存在本机 `~/.huma/credentials.json`（权限 `0600`），绝不入库。

| 后端 | URL 格式 | 外部依赖 | 特性与并发控制 |
| :--- | :--- | :--- | :--- |
| **Cloudflare R2（浏览器 OAuth 直连，零 Server）** | `cf-r2://huma-storage` | `wrangler`（`huma mount cloudflare` 自动调用） | **浏览器点一下授权即挂载**，零密钥、零服务端，新电脑自动拉取全部会话 |
| **Huma Host**（Cloudflare Workers / Docker / `huma serve`） | `https://...` / `huma://...` | **无** | 内置 Web 门户 + 浏览器设备授权 + HTTP `ETag` CAS + Blob Store |
| **原生 Git**（GitHub / GitLab / SSH / NAS） | `git@github.com:...` / `https://...git` | 仅 `git` | Git 快进 + 分叉自动建设备分支 |
| **原生 WebDAV**（坚果云 / Nextcloud / 群晖 NAS / Alist） | `webdavs://...` / `webdav://...` | **无** | 自动 `MKCOL` + HTTP `ETag`/`If-Match` 原子锁 + Blob Store |
| **原生 S3 / Cloudflare R2 / MinIO / 阿里云 OSS** | `r2://...` / `s3://...` | **无** | `Bun.S3Client` SigV4 签名 + 乐观锁 + Blob Store |
| **可选 `rclone://`**（Google Drive / OneDrive / `crypt`） | `rclone://<remote>/<path>` | `rclone` CLI | Bundle 传输 + 租约乐观锁 + Blob Store |

```bash
# 原生 WebDAV（坚果云 / Nextcloud / 群晖 NAS / Alist）
huma remote add origin webdavs://dav.jianguoyun.com/dav/huma \
  --username your@email.com --password your-app-password

# 原生 Cloudflare R2 / S3 / MinIO
huma remote add origin r2://my-huma-bucket/sessions \
  --account-id <cf-account-id> --access-key <key> --secret-key <secret>

# 原生 Git 私有仓库
huma remote add origin git@github.com:you/my-ai-sessions.git

# 验证连通性
huma remote verify origin
```

---

## 🤖 AI Agent Quick Start

直接把下面这段 Prompt 发给 **Antigravity**、**Claude Code**、**Codex CLI** 或 **Cursor**，让 AI 自动帮你安装并接入：

```text
请帮我安装并配置 huma（Git-Native AI Coding Session 版本控制与自托管 Hub）：
1. 执行 `curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh` 安装 `huma` CLI。
2. 执行 `huma --version` 确认安装成功（如提示未找到命令，将 ~/.local/bin 加入 PATH）。
3. 执行 `huma init` 初始化 ~/.huma/ 并探测本机已安装的 AI Harness。
4. 执行 `huma status` 与 `huma list --all` 向我展示当前项目指纹和已有会话。
5. 询问我是想一键部署个人 Cloudflare Huma Host（`huma host deploy`）、连接已有的 Huma Host（`huma login <url> --clone`），还是直接挂载 WebDAV / R2 / Git，然后协助我完成首次 `huma sync` 并询问是否开启 `huma daemon start`。
```

---

## 🚀 使用指南

### 日常工作流

```bash
# 每台设备初始化一次
huma init

# 在任意业务项目目录查看项目指纹、未提交更改与实时 Harness 会话
huma status
huma list                  # 当前项目聚合会话
huma list --all            # 跨项目所有会话 + _global

# 自动增量摄取并提交（幂等，无新增轮次不会产生空提交）
huma commit -m "备份重构讨论"
huma commit --all          # 全项目快照

# 手动双向同步或开启后台守护进程
huma sync                  # 摄取 → 提交 → pull 快进 → push（含 Web 门户索引同步）
huma daemon start          # 启动后台自动监听、快照与同步（默认每 30s）
huma daemon status
huma daemon stop
```

### 分支、里程碑、语义 Diff 与历史还原续聊

```bash
# 创建命名里程碑（生成 checkpoint/<name> 注释标签）
huma checkpoint v1-spec -m "接口契约定稿"

# 基于里程碑开实验分支并切换
huma branch exp/graphql v1-spec -c

# 语义级对比 Turn / Artifact / Metadata / context.md 差异
huma diff main exp/graphql
huma diff main exp/graphql --raw

# 查看分支树与里程碑历史
huma log --graph --all

# 还原当前或历史 Checkpoint 会话（支持原生可回翻历史记录）
huma checkout my-session-slug --to claude-code   # 原生写回 ~/.claude/projects/ JSONL（claude --resume 直接往回翻）
huma checkout my-session-slug --to codex         # 原生写回 ~/.codex/sessions/ rollout（codex resume 直接往回翻）
huma checkout my-session-slug --mode native      # 实验性 Antigravity 原生 .pb + SQLite 镜像恢复（自动备份 + 路径重映射）
huma checkout v1-spec:my-session-slug --handoff-only
```

<details>
<summary>完整命令速查表</summary>

| 命令 | 说明 |
| :--- | :--- |
| `huma mount cloudflare [--bucket <name>]` | **零 Server**：弹开浏览器 Cloudflare OAuth 一键挂载 R2 并自动拉取已有会话 |
| `huma host deploy` | 可选：浏览器 OAuth 一键部署 Cloudflare Workers + R2 Web 门户 |
| `huma serve` | 本机/服务器启动 Huma Host 服务端与 Web 门户 |
| `huma login <hostUrl> [--clone] [--token <tok>]` | 连接 Huma Host（浏览器一键批准或设备 Token） |
| `huma logout [remote]` | 清除指定远端保存的本机凭据 |
| `huma clone [url]` | 新电脑初始化 `~/.huma/` 并拉取云端会话 |
| `huma init` | 初始化 `~/.huma/` 并自动探测本机 AI Harness |
| `huma status [--all] [--no-live]` | 查看项目指纹、待提交更改与实时 Harness 增量 |
| `huma list [--all \| --project <fp>]` | 按项目聚合列出已追踪与实时会话 |
| `huma commit [-m "..."] [--all \| --conversation <id>]` | 增量摄取实时会话并提交快照 |
| `huma checkpoint [name] [-m "..."]` | 打命名里程碑并创建 `checkpoint/<name>` 标签 |
| `huma branch [name] [fromRef] [-c \| -s \| -d]` | 列举、创建、切换或删除会话分支 |
| `huma diff [refA] [refB] [--raw] [--project]` | 语义对比 Project / Session / Turns / Artifacts / `context.md` |
| `huma log [--graph] [--all] [--project] [--oneline]` | 查看提交历史与里程碑 |
| `huma setup antigravity` | 安装内置 Antigravity Skill（`~/.gemini/config/skills/huma/`），在 Antigravity 内一句话直接把会话恢复到左侧栏 |
| `huma checkout <target> [--to <harness>] [--exec]` | 还原会话到 Antigravity 左侧栏 / 终端直接续聊（`--exec`），或切换分支 |
| `huma remote [list \| add \| set-url \| remove \| verify]` | 管理与热切换 Huma Host / Git / WebDAV / S3 / R2 / rclone 后端 |
| `huma push / pull / sync` | 推送、拉取或双向同步（含大文件 Blob 与门户索引传输） |
| `huma daemon [start \| stop \| status \| tick]` | 启停后台守护进程或执行单次 Hook 同步 |

所有命令均支持 `--json`、`--home <dir>`（或 `HUMA_HOME`）和 `--cwd <dir>`。

</details>

---

## 📐 架构设计

```mermaid
flowchart LR
    H["AI Harnesses\n(Antigravity · Claude Code · Codex · Gemini CLI)"] --> A["@huma/adapters\n转录与产物解析器"]
    A --> C["@huma/core\nCanonical IR (Zod) · 项目指纹 · Git 引擎 · 语义 Diff"]
    C --> R["~/.huma/repo/\n独立托管 Git 仓库"]
    R --> S["@huma/storage\nHuma HTTP · 原生 Git · WebDAV · S3/R2 · rclone"]
    S --> HUB["@huma/server (Hono)\nCloudflare Workers + R2  或  Docker / huma serve"]
    HUB --> WEB["Huma Hub Web 门户\n会话浏览 · 浏览器设备审批 · 复制 Checkout 命令"]
    D["huma daemon\nfs.watch + 定时轮询"] -. 自动快照与同步 .-> A
    D -.-> S
    C --> O["huma checkout\nConversationService / agy / 便携 HANDOFF.md"]
```

<details>
<summary><code>~/.huma/</code> 目录布局</summary>

```text
~/.huma/
├── config.json                  # 设备 ID、默认分支、Remote 配置（不含密钥）
├── credentials.json             # 本机隔离凭据与设备 Token（权限 0600，绝不入库）
├── device-paths.json            # 本机绝对路径 ↔ 项目指纹映射（跨设备隔离）
├── daemon.pid / daemon.log      # 后台守护进程 PID、状态与日志
├── server-data/                 # 本地 `huma serve` 默认持久化目录
├── cache/                       # 大文件 Blob 缓存、Bundle 缓存与 checkout Handoff 包
└── repo/                        # 真实的 Git 托管仓库
    ├── huma.json
    └── projects/
        ├── _global/
        └── <project-fingerprint>/
            ├── project.yaml
            └── sessions/<session-slug>/
                ├── meta.yaml
                ├── turns/0001_<device>_<hash>.json
                ├── artifacts/   # 超阈值大文件（>1 MiB）自动存 .huma-blob.json 指针
                ├── context.md
                └── merges/
```

</details>

---

## 🗺️ 路线图

- [x] **Phase 1 — Core Git IR 引擎与 CLI**：Canonical IR (Zod)、跨设备项目指纹、`~/.huma/` 隔离、语义 Diff、`init / status / commit / checkpoint / branch / log / diff`
- [x] **Phase 2 — Antigravity Adapter**：只读解析 `conversation_summaries.db` + `transcript.jsonl` / `transcript_full.jsonl` + Artifacts，打通增量 `list / commit / checkout`
- [x] **Phase 3 — 多存储后端 & 后台 Daemon**：原生 Git + 零依赖原生 WebDAV（`ETag` 原子锁）& 原生 S3/R2（`Bun.S3Client`）+ 可选 `rclone://`、Blob 分离与 `huma daemon`
- [x] **Phase 3.5 — Huma Host 与浏览器一键授权**：双运行时 Hono 服务端（Cloudflare Workers + R2 与 Docker / `huma serve`）、内置 Web 门户、`huma host deploy`（浏览器 Cloudflare OAuth）与 `huma login --clone`（浏览器一键设备批准）
- [ ] **Phase 4 — 双层 3-Way `huma merge`**：Layer 1 无损结构合并 + Layer 2 可插拔 LLM（Gemini / Anthropic / OpenAI / Ollama）语义整合与冲突裁决（支持 `--no-llm` 回退）
- [x] **Phase 5 — 多 Harness 原生双向同步与写回**：原生接入 **Claude Code**（`~/.claude/projects/`）与 **Codex CLI**（`~/.codex/sessions/`）双向解析及原生可回翻写回，并支持 **Antigravity** 实验性原生 `.pb` + SQLite 镜像恢复（`--mode native`）与 `huma setup antigravity` Skill

完整技术设计详见 [DESIGN.md](./DESIGN.md)。

---

## 🤝 开发与贡献

```bash
git clone https://github.com/langchou/huma.git
cd huma
bun install
bun run typecheck    # 全仓 TypeScript 严格检查
bun test             # 完整隔离单元测试与集成测试
bun run build:binary # 编译当前平台单文件二进制 (dist/huma)
bun run build:npm    # 生成可发布的 huma-git npm 包 (dist/npm)
```

欢迎提交 Issue 和 Pull Request！

## 📄 开源协议

[MIT](./LICENSE) © 2026 [langchou](https://github.com/langchou)
