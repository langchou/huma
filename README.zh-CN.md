<div align="center">

# `sgit`

**面向 AI Coding Session 的 Git 原生版本控制工具。**

用完整 Git 语义跨设备管理、分支化、对比、同步与还原你的 AI 编程会话——零污染业务代码仓库。

[![CI](https://github.com/langchou/sgit/actions/workflows/ci.yml/badge.svg)](https://github.com/langchou/sgit/actions/workflows/ci.yml)
[![Release](https://github.com/langchou/sgit/actions/workflows/release.yml/badge.svg)](https://github.com/langchou/sgit/actions/workflows/release.yml)
[![npm version](https://img.shields.io/npm/v/sgit-cli.svg)](https://www.npmjs.com/package/sgit-cli)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)

[English](./README.md) · **简体中文**

[AI 一键安装](#-ai-agent-quick-start) · [快速安装](#-快速安装) · [存储后端](#-自由选择存储后端) · [使用指南](#-使用指南) · [架构设计](#-架构设计) · [路线图](#-路线图)

</div>

---

```bash
$ cd ~/code/my-app
$ sgit status
sgit on branch main @ f5c4ec9
Project: my-app [my-app-217375793d43] (tracked)
Live Harness Sessions (1 found, 1 unsynced):
  [new] [antigravity] Refactor Auth Pipeline 46068662 · 156 steps

$ sgit commit -m "确定 JWT 轮换方案"
Ingested live sessions: 1 new, 0 updated (+41 turn(s), 2 artifact(s))
[main 1803161] 确定 JWT 轮换方案

$ sgit checkpoint v1-auth -m "实验 Passkey 前的基线里程碑"
$ sgit branch exp/passkeys v1-auth -c
$ sgit diff main exp/passkeys
Session Diff: main → exp/passkeys (3 file(s))
[~] Project my-app [my-app-217375793d43]
  [~] Session refactor-auth-pipeline — Refactor Auth Pipeline
    Turns (1):
      + #0042 [assistant] (gemini-4-neon) Switch refresh flow to WebAuthn passkeys

$ sgit sync                         # 同步至 Git / WebDAV / R2 / S3 / rclone
$ sgit checkout v1-auth:refactor-auth-pipeline --to claude-code
```

---

## 为什么做 `sgit`？

AI 辅助编程过程中沉淀了大量高价值上下文（架构取舍、排错路径、设计方案与产物），但目前分散在各台电脑、各个工具的本地孤岛里：

| 痛点 | `sgit` 的解法 |
| :--- | :--- |
| **换电脑或重装 IDE → 上下文清零** | 所有会话标准化存入 `~/.sgit/repo/` 真 Git 仓库，配合 `sgit daemon` 后台自动快照与同步。 |
| **不想污染公司/开源业务代码仓库** | 业务目录零侵入。自动基于 **Git Root Commit + 标准化 Remote URL 指纹** 跨设备聚合同一项目的会话。 |
| **两台电脑离线并行开发容易互相覆盖** | 每轮对话拆为独立文件（`0001_<device>_<hash>.json`），远端分叉自动落入 `device/<deviceId>/<branch>`，绝不强推覆盖。 |
| **不想被单一云盘或第三方工具绑定** | 零外部依赖内置 **原生 Git**、**原生 WebDAV**（HTTP `ETag`/`If-Match` 原子锁）、**原生 S3 / Cloudflare R2 / MinIO**（`Bun.S3Client`），并保留 `rclone://` 兼容 70+ 网盘，一行命令热切换。 |
| **想把历史节点带到另一个 AI 工具续聊** | `sgit checkout <ref>:<session> --to <harness>` 可从任意历史 Commit/Checkpoint 还原并生成 Antigravity 续聊或跨工具便携 `HANDOFF.md`。 |

---

## 🤖 AI Agent Quick Start

无需手敲配置，直接把这段 Prompt 发给 **Antigravity**、**Claude Code**、**Codex CLI**、**Cursor** 或 **Windsurf**，让 AI 自动完成安装与接入：

```text
请帮我安装并配置 sgit（Git-Native AI Coding Session 版本控制工具）：
1. 按本机环境优先选择以下任一方式全局安装 `sgit`：
   - 已安装 Bun：`bun install -g sgit-cli`
   - 已安装 npm：`npm install -g sgit-cli`
   - 或免 Node/Bun 独立二进制脚本：`curl -fsSL https://raw.githubusercontent.com/langchou/sgit/main/install.sh | sh`
2. 执行 `sgit --version` 确认安装成功（如用 install.sh 且提示未找到命令，将 ~/.local/bin 加入 PATH）。
3. 执行 `sgit init` 初始化 ~/.sgit/ 并探测本机已安装的 AI Harness。
4. 执行 `sgit status` 与 `sgit list --all` 向我展示当前项目指纹和已有会话。
5. 询问我想绑定哪种同步后端（GitHub/GitLab 私有仓库、坚果云/NAS WebDAV、Cloudflare R2/S3/MinIO 或 rclone Google Drive），在我确认后帮我执行 `sgit remote add origin ...`、`sgit remote verify origin`、`sgit sync`，并询问是否启动 `sgit daemon start` 开启后台自动同步。
```

---

## ⚡ 快速安装

### 通过 Bun / npm / bunx（推荐）

```bash
# Bun 全局安装（直跑预打包 bundle，零额外下载）
bun install -g sgit-cli

# npm 全局安装（有 Bun 直跑 bundle，纯 Node 机器自动拉取独立二进制）
npm install -g sgit-cli

# 免安装直接运行
bunx sgit-cli status
npx sgit-cli status
```

### 独立二进制一键安装（macOS / Linux，无需 Node 或 Bun）

```bash
curl -fsSL https://raw.githubusercontent.com/langchou/sgit/main/install.sh | sh
```

脚本自动识别系统与架构（`darwin-arm64` / `darwin-x64` / `linux-x64` / `linux-arm64`），下载 GitHub Releases 预编译单文件二进制并校验 SHA-256，安装至 `~/.local/bin/sgit`（未命中 Release 时自动回退源码编译）。

<details>
<summary>自定义安装参数与源码编译</summary>

```bash
# 指定安装目录或版本
SGIT_INSTALL_DIR=/usr/local/bin SGIT_VERSION=v0.1.0 \
  curl -fsSL https://raw.githubusercontent.com/langchou/sgit/main/install.sh | sh

# 从源码编译（需 Bun >= 1.3）
git clone https://github.com/langchou/sgit.git
cd sgit
bun install
bun run build:binary
install -m 755 dist/sgit ~/.local/bin/sgit
```

</details>

---

## ☁️ 自由选择存储后端

随时通过 `sgit remote set-url origin <url>` 一键热切换。账号密码与密钥独立存放在本机 `~/.sgit/credentials.json`（权限 `0600`），绝不进入 Git 仓库。

| 后端 | URL 格式 | 外部依赖 | 并发控制与大文件 |
| :--- | :--- | :--- | :--- |
| **原生 Git**（GitHub / GitLab / SSH / NAS） | `git@github.com:...` / `https://...` | 仅 `git` | Git 快进 + 分叉自动建设备分支 |
| **原生 WebDAV**（坚果云 / Nextcloud / 群晖 NAS / Alist） | `webdavs://...` / `webdav://...` | **无** | 自动 `MKCOL` + HTTP `ETag`/`If-Match` 原子锁 + Blob Store |
| **原生 S3 / Cloudflare R2 / MinIO / 阿里云 OSS** | `r2://...` / `s3://...` | **无** | `Bun.S3Client` SigV4 签名 + 乐观锁 + Blob Store |
| **可选 `rclone://`**（Google Drive / OneDrive / `crypt`） | `rclone://<remote>/<path>` | `rclone` CLI | Bundle 传输 + 租约乐观锁 + Blob Store |

```bash
# 原生 WebDAV（坚果云 / Nextcloud / 群晖 NAS / Alist）
sgit remote add origin webdavs://dav.jianguoyun.com/dav/sgit \
  --username your@email.com --password your-app-password

# 原生 Cloudflare R2（零 rclone 依赖）
sgit remote add origin r2://my-sgit-bucket/sessions \
  --account-id <cf-account-id> --access-key <key> --secret-key <secret>

# 原生 MinIO / 阿里云 OSS / S3 兼容存储
sgit remote add origin s3://my-bucket/sgit \
  --endpoint https://minio.example.com --access-key <key> --secret-key <secret>

# 原生 Git 私有仓库
sgit remote add origin git@github.com:you/my-ai-sessions.git

# 可选 rclone（Google Drive、OneDrive、rclone crypt 等）
sgit remote add origin rclone://gdrive/sgit

# 验证连通性 & 随时热切换
sgit remote verify origin
sgit remote set-url origin r2://my-sgit-bucket/sessions --account-id <id> --access-key <k> --secret-key <s>
```

---

## 🚀 使用指南

### 日常工作流

```bash
# 1. 每台设备初始化一次
sgit init

# 2. 在任意业务项目目录查看项目指纹、未提交更改与实时 Harness 会话
sgit status
sgit list                  # 当前项目聚合会话
sgit list --all            # 跨项目所有会话 + _global

# 3. 自动增量摄取并提交（幂等，无新增轮次不会产生空提交）
sgit commit -m "备份重构讨论"
sgit commit --all          # 全项目快照

# 4. 手动双向同步或开启后台守护进程
sgit sync                  # 摄取 → 提交 → pull 快进 → push（分叉自动建设备分支）
sgit daemon start          # 启动后台自动监听、快照与同步（默认每 30s）
sgit daemon status
sgit daemon stop

# 5. 在第二台电脑上一行命令接入已有云端会话
sgit clone webdavs://dav.jianguoyun.com/dav/sgit --username your@email.com --password your-app-password
sgit list --all
sgit checkout <session-slug>
```

### 分支、里程碑、语义 Diff 与历史还原续聊

```bash
# 创建命名里程碑（生成 checkpoint/<name> 注释标签）
sgit checkpoint v1-spec -m "接口契约定稿"

# 基于里程碑开实验分支并切换
sgit branch exp/graphql v1-spec -c

# 语义级对比 Turn / Artifact / Metadata / context.md 差异
sgit diff main exp/graphql
sgit diff main exp/graphql --raw

# 查看分支树与里程碑历史
sgit log --graph --all

# 还原当前或历史 Checkpoint 会话（支持 Antigravity 与跨 Harness 便携 Handoff）
sgit checkout my-session-slug
sgit checkout v1-spec:my-session-slug --handoff-only
sgit checkout my-session-slug --to claude-code
sgit checkout my-session-slug --to codex
```

<details>
<summary>完整命令速查表</summary>

| 命令 | 说明 |
| :--- | :--- |
| `sgit init` | 初始化 `~/.sgit/` 并自动探测本机 AI Harness |
| `sgit status [--all] [--no-live]` | 查看项目指纹、待提交更改与实时 Harness 增量 |
| `sgit list [--all \| --project <fp>]` | 按项目聚合列出已追踪与实时会话 |
| `sgit commit [-m "..."] [--all \| --conversation <id>]` | 增量摄取实时会话并提交快照 |
| `sgit checkpoint [name] [-m "..."]` | 打命名里程碑并创建 `checkpoint/<name>` 标签 |
| `sgit branch [name] [fromRef] [-c \| -s \| -d]` | 列举、创建、切换或删除会话分支 |
| `sgit diff [refA] [refB] [--raw] [--project]` | 语义对比 Project / Session / Turns / Artifacts / `context.md` |
| `sgit log [--graph] [--all] [--project] [--oneline]` | 查看提交历史与里程碑 |
| `sgit checkout <target> [--to <harness>] [--handoff-only]` | 还原当前或 `<ref>:<slug>` 历史会话，或切换分支 |
| `sgit remote [list \| add \| set-url \| remove \| verify]` | 管理与热切换 Git / WebDAV / S3 / R2 / rclone 后端 |
| `sgit push / pull / sync` | 推送、拉取或双向同步（含大文件 Blob 传输） |
| `sgit daemon [start \| stop \| status \| tick]` | 启停后台守护进程或执行单次 Hook 同步 |

所有命令均支持 `--json`、`--home <dir>`（或 `SGIT_HOME`）和 `--cwd <dir>`。

</details>

---

## 📐 架构设计

```mermaid
flowchart LR
    H["AI Harnesses\n(Antigravity · Claude Code · Codex · Gemini CLI)"] --> A["@sgit/adapters\n转录与产物解析器"]
    A --> C["@sgit/core\nCanonical IR (Zod) · 项目指纹 · Git 引擎 · 语义 Diff"]
    C --> R["~/.sgit/repo/\n独立托管 Git 仓库"]
    R --> S["@sgit/storage\n原生 Git · WebDAV · S3/R2 · rclone + Blob Store"]
    D["sgit daemon\nfs.watch + 定时轮询"] -. 自动快照与同步 .-> A
    D -.-> S
    C --> O["sgit checkout\nConversationService / agy / 便携 HANDOFF.md"]
```

<details>
<summary><code>~/.sgit/</code> 目录布局</summary>

```text
~/.sgit/
├── config.json                  # 设备 ID、默认分支、Remote 配置（不含密钥）
├── credentials.json             # 本机隔离凭据（权限 0600，绝不入库）
├── device-paths.json            # 本机绝对路径 ↔ 项目指纹映射（跨设备隔离）
├── daemon.pid / daemon.log      # 后台守护进程 PID、状态与日志
├── cache/                       # 大文件 Blob 缓存、Bundle 缓存与 checkout Handoff 包
└── repo/                        # 真实的 Git 托管仓库
    ├── sgit.json
    └── projects/
        ├── _global/
        └── <project-fingerprint>/
            ├── project.yaml
            └── sessions/<session-slug>/
                ├── meta.yaml
                ├── turns/0001_<device>_<hash>.json
                ├── artifacts/   # 超阈值大文件（>1 MiB）自动存 .sgit-blob.json 指针
                ├── context.md
                └── merges/
```

</details>

---

## 🗺️ 路线图

- [x] **Phase 1 — Core Git IR 引擎与 CLI**：Canonical IR (Zod)、跨设备项目指纹、`~/.sgit/` 隔离、语义 Diff、`init / status / commit / checkpoint / branch / log / diff`
- [x] **Phase 2 — Antigravity Adapter**：只读解析 `conversation_summaries.db` + `transcript.jsonl` / `transcript_full.jsonl` + Artifacts，打通增量 `list / commit / checkout`
- [x] **Phase 3 — 多存储后端 & 后台 Daemon**：原生 Git + 零依赖原生 WebDAV（`ETag` 原子锁）& 原生 S3/R2（`Bun.S3Client`）+ 可选 `rclone://`、Blob 分离与 `sgit daemon`
- [ ] **Phase 4 — 双层 3-Way `sgit merge`**：Layer 1 无损结构合并 + Layer 2 可插拔 LLM（Gemini / Anthropic / OpenAI / Ollama）语义整合与冲突裁决（支持 `--no-llm` 回退）
- [ ] **Phase 5 — 多 Harness 扩展**：原生接入 Claude Code（`~/.claude/projects/`）、Codex CLI（`~/.codex/sessions/`）与 Gemini CLI

完整技术设计详见 [DESIGN.md](./DESIGN.md)。

---

## 🤝 开发与贡献

```bash
git clone https://github.com/langchou/sgit.git
cd sgit
bun install
bun run typecheck    # 全仓 TypeScript 严格检查
bun test             # 27 个隔离单元测试与集成测试
bun run build:binary # 编译当前平台单文件二进制 (dist/sgit)
bun run build:npm    # 生成可发布的 sgit-cli npm 包 (dist/npm)
```

欢迎提交 Issue 和 Pull Request！

## 📄 开源协议

[MIT](./LICENSE) © 2026 [langchou](https://github.com/langchou)
