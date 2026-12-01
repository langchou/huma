# `sgit` — Git-Native Multi-Harness AI Coding Session Version Control

> 用完整 Git 语义（`commit` / `checkpoint` / `branch` / `diff` / `log` / `push` / `pull` / `sync` / `checkout`）跨设备管理、版本化、同步并还原 AI Coding Session。

[![CI](https://github.com/langchou/sgit/actions/workflows/ci.yml/badge.svg)](https://github.com/langchou/sgit/actions/workflows/ci.yml)
[![Release](https://github.com/langchou/sgit/actions/workflows/release.yml/badge.svg)](https://github.com/langchou/sgit/actions/workflows/release.yml)
[![npm](https://img.shields.io/npm/v/@langchou/sgit)](https://www.npmjs.com/package/@langchou/sgit)

---

## 核心特性

- **零污染业务仓库**：所有会话数据独立托管在 `~/.sgit/repo/`，在业务代码目录下运行 `sgit` 会通过 **Git Root Commit + 标准化 Remote URL 指纹** 自动识别项目并聚合会话（无项目目录的纯对话归入 `_global/`）。
- **多存储后端热切换（零 `rclone` 依赖可用）**：
  - **原生 Git Remote**：GitHub / GitLab / SSH / HTTPS / NAS Bare 仓库
  - **原生 WebDAV**（`webdav://` / `webdavs://`）：坚果云、Nextcloud、群晖/飞牛 NAS、Alist，内置自动 `MKCOL` 与 HTTP `ETag` / `If-Match` 原子乐观锁
  - **原生 S3 / Cloudflare R2 / MinIO**（`s3://` / `r2://`）：基于 Bun 内置 `S3Client` + AWS SigV4 签名
  - **可选 `rclone://` 兜底**：兼容 Google Drive、OneDrive、Dropbox、`rclone crypt` 等 70+ 网盘
- **并发防覆盖 & 大文件分离**：多端无分叉静默快进；离线并发分叉时绝不强推覆盖，自动落入 `device/<deviceId>/<branch>`；超阈值产物自动转为 `.sgit-blob.json` 指针并内容寻址上传至远端 Blob Store。
- **语义级 IR Diff & 跨设备/跨 Harness 还原**：按每轮独立 JSON 文件存储（并发 0 冲突），`sgit diff` 直接对比 Turn、Artifact 与 `context.md` 差异；`sgit checkout` 可从任意历史分支/Checkpoint 还原并续聊（支持 Antigravity `ConversationService`、`agy` CLI 及便携 `HANDOFF.md` 跨 Harness 续聊）。
- **后台全自动守护进程**：`sgit daemon` 结合 `fs.watch` 与定时轮询，自动增量摄取会话、提交快照并双向同步远端。
- **凭据严格隔离**：WebDAV 密码与 S3/R2 密钥独立保存在本机 `~/.sgit/credentials.json`（权限 `0600`），绝不进入 `config.json` 或 Git 仓库。

---

## 🤖 AI Agent Quick Start（让 AI 自动帮你安装并配置）

把下面任意一段 Prompt 直接发给你的 AI Coding Agent（Antigravity / Claude Code / Codex / Cursor / Windsurf 等），它会自动完成安装、初始化、探测本机 Harness 并引导你接好同步后端：

### 中文 Prompt（直接复制发送给 AI）

```text
请帮我安装并配置 sgit（Git-Native AI Coding Session 版本控制工具）：
1. 优先用以下任意一种方式安装全局命令 `sgit`（按本机环境自动选择）：
   - 若已安装 Bun：`bun install -g @langchou/sgit`
   - 若已安装 npm：`npm install -g @langchou/sgit`
   - 或直接用无依赖一键脚本：`curl -fsSL https://raw.githubusercontent.com/langchou/sgit/main/install.sh | sh`
2. 执行 `sgit --version` 确认安装成功（如用 install.sh 且提示未找到命令，将 ~/.local/bin 加入 PATH）。
3. 执行 `sgit init` 初始化 ~/.sgit/ 仓库并扫描本机已安装的 AI Harness。
4. 执行 `sgit status` 和 `sgit list --all` 向我展示当前识别到的项目指纹与已有会话。
5. 询问我想绑定哪种同步后端（GitHub/GitLab 私有仓库、坚果云/NAS WebDAV、Cloudflare R2/S3 或 rclone Google Drive），在我确认后帮我执行 `sgit remote add origin ...`、`sgit remote verify origin`、`sgit sync`，并询问是否启动 `sgit daemon start` 开启后台自动同步。
```

### English Prompt (Copy & Paste to Your AI Agent)

```text
Please install and set up sgit (Git-native AI coding session version control) on my machine:
1. Install the `sgit` CLI globally using whichever method fits this machine best:
   - With Bun: `bun install -g @langchou/sgit`
   - With npm: `npm install -g @langchou/sgit`
   - Or standalone binary script: `curl -fsSL https://raw.githubusercontent.com/langchou/sgit/main/install.sh | sh`
2. Verify installation with `sgit --version` (and add ~/.local/bin to PATH if installed via install.sh).
3. Run `sgit init` to initialize ~/.sgit/ and detect installed AI harnesses.
4. Run `sgit status` and `sgit list --all` to show detected projects and sessions.
5. Ask me which storage backend I want to use (GitHub/GitLab Git remote, WebDAV, Cloudflare R2 / S3 / MinIO, or rclone), then configure it with `sgit remote add origin ...`, verify connectivity with `sgit remote verify origin`, run an initial `sgit sync`, and ask whether to enable background auto-sync via `sgit daemon start`.
```

---

## ⚡ 手动快速安装

### 方式一：通过 `bun` / `npm` / `bunx`（推荐）

```bash
# 全局安装（Bun，零额外下载）
bun install -g @langchou/sgit

# 或通过 npm 全局安装（有 Bun 直跑 bundle，纯 Node 环境自动下载独立二进制）
npm install -g @langchou/sgit

# 免安装直接试用
bunx @langchou/sgit init
bunx @langchou/sgit status
# 或
npx @langchou/sgit status
```

### 方式二：无依赖一键脚本（macOS / Linux，无需 Node 或 Bun）

```bash
curl -fsSL https://raw.githubusercontent.com/langchou/sgit/main/install.sh | sh
```

脚本会自动检测系统架构（macOS Apple Silicon / Intel、Linux x64 / arm64），优先从 GitHub Releases 下载单文件独立二进制并校验 SHA-256；若尚未发布对应版本，会自动回退到源码编译安装。

常用安装环境变量：

```bash
# 指定安装目录（默认 ~/.local/bin）
SGIT_INSTALL_DIR=/usr/local/bin curl -fsSL https://raw.githubusercontent.com/langchou/sgit/main/install.sh | sh

# 指定安装版本
SGIT_VERSION=v0.1.0 curl -fsSL https://raw.githubusercontent.com/langchou/sgit/main/install.sh | sh

# 强制从源码用 Bun 编译安装
SGIT_FROM_SOURCE=1 curl -fsSL https://raw.githubusercontent.com/langchou/sgit/main/install.sh | sh
```

### 方式三：从源码编译安装（需 [Bun](https://bun.sh) ≥ 1.3）

```bash
git clone https://github.com/langchou/sgit.git
cd sgit
bun install
bun run build:binary
install -m 755 dist/sgit ~/.local/bin/sgit
```

---

## 使用指南

### 1. 初始化与查看状态

```bash
# 初始化 ~/.sgit/ 并自动扫描本机已安装的 Harness
sgit init

# 在任意业务项目目录查看项目指纹、未提交增量与实时 Harness 会话
cd ~/code/my-project
sgit status

# 列出当前项目聚合后的全部会话（加 --all 查看跨项目所有会话）
sgit list
sgit list --all
```

### 2. 配置存储后端（随时一键热切换）

**原生 WebDAV（坚果云 / Nextcloud / 群晖 NAS / Alist，零额外依赖）**

```bash
sgit remote add origin webdavs://dav.jianguoyun.com/dav/sgit \
  --username your@email.com \
  --password your-app-password
sgit remote verify origin
```

**原生 Cloudflare R2 / AWS S3 / MinIO / 阿里云 OSS（零额外依赖）**

```bash
# Cloudflare R2
sgit remote add origin r2://my-sgit-bucket/sessions \
  --account-id <cloudflare-account-id> \
  --access-key <r2-access-key-id> \
  --secret-key <r2-secret-access-key>

# 自建 MinIO / 阿里云 OSS / 任意 S3 兼容服务
sgit remote add origin s3://my-bucket/sgit \
  --endpoint https://minio.example.com \
  --access-key <access-key> \
  --secret-key <secret-key>
```

**原生 Git Remote（GitHub / GitLab / SSH / 本地路径）**

```bash
sgit remote add origin git@github.com:yourname/my-ai-sessions-private.git
```

**可选 `rclone://`（Google Drive / OneDrive / Dropbox / `rclone crypt`）**

```bash
# 需预先 brew install rclone && rclone config
sgit remote add origin rclone://gdrive/sgit
```

**随时热切换存储后端：**

```bash
sgit remote set-url origin r2://my-sgit-bucket/sessions --account-id <id> --access-key <k> --secret-key <s>
sgit remote list
```

### 3. 快照、里程碑、分支与语义 Diff

```bash
# 自动增量摄取当前项目的实时 Harness 会话并提交快照（幂等，无新增轮次不会产生空提交）
sgit commit -m "完成架构评审"

# 摄取指定会话 ID（支持前缀）或全项目
sgit commit --conversation 46068662 -m "备份当前会话"
sgit commit --all -m "全量快照"

# 打命名里程碑（创建注释标签 checkpoint/<name>）
sgit checkpoint v1-design -m "核心设计定稿"

# 基于里程碑开实验分支并切换
sgit branch exp/alt-design v1-design -c

# 语义级对比两个分支或里程碑的 Turn / Artifact / context.md 差异
sgit diff main exp/alt-design
sgit diff main exp/alt-design --raw   # 查看底层 Git diff

# 查看提交树与 Checkpoint 历史
sgit log --graph --all
sgit log --project --oneline
```

### 4. 跨设备同步与后台 Daemon

```bash
# 手动双向同步（增量摄取 + 提交 + pull 快进 + push / 分叉自动落入设备分支）
sgit sync

# 单独拉取或推送
sgit pull
sgit push

# 启动后台自动监听、快照与同步守护进程（默认每 30s 轮询 + fs.watch 实时触发）
sgit daemon start --interval 30
sgit daemon status
sgit daemon stop

# 单次触发（适合接入 Git Hook / Harness Hook / cron）
sgit daemon tick
```

### 5. 还原历史会话续聊（跨设备 / 跨 Harness）

```bash
# 还原当前分支上的指定会话（在 Antigravity 内自动调用 ConversationService，独立终端输出 HANDOFF.md + agy 命令）
sgit checkout my-session-slug

# 直接从任意历史 Checkpoint / 分支还原旧快照（不修改当前工作分支）
sgit checkout v1-design:my-session-slug --handoff-only

# 跨 Harness 导出便携续聊包（支持 antigravity / claude-code / codex / gemini-cli / handoff）
sgit checkout my-session-slug --to claude-code
sgit checkout my-session-slug --to codex
```

---

## 核心命令速查

| 命令 | 说明 |
| :--- | :--- |
| `sgit init` | 初始化 `~/.sgit/` 并探测本机已安装的 AI Harness |
| `sgit status [--all]` | 查看当前项目指纹、待提交更改与实时 Harness 增量状态 |
| `sgit list [--all \| --project <fp>]` | 聚合列出已追踪与实时 Harness 会话 |
| `sgit commit [-m "..."] [--all \| --conversation <id>]` | 增量摄取实时会话并提交快照 |
| `sgit checkpoint [name] [-m "..."]` | 创建命名里程碑与 `checkpoint/<name>` 标签 |
| `sgit branch [name] [fromRef] [-c \| -s \| -d]` | 列举、创建、切换或删除会话分支 |
| `sgit diff [refA] [refB] [--raw]` | 语义对比 Turn、Artifact、Metadata 与 `context.md` |
| `sgit log [--graph] [--all] [--project]` | 查看会话提交历史与里程碑 |
| `sgit checkout <target> [--to <harness>]` | 还原当前或历史 Ref 的会话到目标 Harness（或切换分支） |
| `sgit remote [list \| add \| set-url \| remove \| verify]` | 管理与热切换存储后端（Git / WebDAV / S3 / R2 / rclone） |
| `sgit push / pull / sync` | 推送、拉取或双向同步（含分叉自动落入设备分支） |
| `sgit daemon [start \| stop \| status \| tick]` | 管理后台自动监听、快照与同步守护进程 |

> 所有命令均支持 `--json`（便于脚本、UI 或 AI Agent 调用）、`--home <dir>`（或 `SGIT_HOME`）与 `--cwd <dir>`。

---

## 目录结构（`~/.sgit/`）

```text
~/.sgit/
├── config.json              # 设备 ID、默认分支、Remote 配置（不含密钥）
├── credentials.json         # 本机隔离凭据（权限 0600，绝不入库）
├── device-paths.json        # 本机绝对路径 ↔ 项目指纹映射（跨设备隔离）
├── daemon.pid / daemon.log  # 守护进程 PID、状态与日志
├── cache/                   # 大文件 Blob 缓存、Bundle 缓存与 checkout Handoff 包
└── repo/                    # 真实的 Git 托管仓库
    ├── sgit.json
    └── projects/
        ├── _global/
        └── <project-fingerprint>/
            ├── project.yaml
            └── sessions/<session-slug>/
                ├── meta.yaml
                ├── turns/0001_<device>_<hash>.json
                ├── artifacts/          # 超阈值大文件存 .sgit-blob.json 指针
                ├── context.md
                └── merges/
```

---

## 实施路线图

- [x] **Phase 1 — Core Git IR 引擎与 CLI 骨架**：Canonical IR Schema (Zod)、项目指纹、`~/.sgit/` 隔离、语义 Diff、`init / status / commit / checkpoint / branch / log / diff`
- [x] **Phase 2 — Antigravity Adapter**：只读解析 `conversation_summaries.db` + `transcript.jsonl` / `transcript_full.jsonl` + Artifacts，打通增量 `list / commit / checkout`（`ConversationService` / `agy` / 便携 Handoff）
- [x] **Phase 3 — 多存储后端 & 后台 Daemon**：Native Git + 原生 WebDAV + 原生 S3 / Cloudflare R2 + 可选 `rclone` Bundle Transport、乐观锁、Blob 分离与 `sgit daemon`
- [ ] **Phase 4 — 双层 3-Way `sgit merge`**：Layer 1 结构合并 + Layer 2 可插拔 LLM（Gemini / Claude / OpenAI / Ollama）语义整合与冲突裁决
- [ ] **Phase 5 — 多 Harness 扩展**：完整接入 Claude Code、Codex CLI、Gemini CLI 的转录解析与跨 Harness 互导

更多架构细节见 [DESIGN.md](./DESIGN.md)。

---

## 开发与测试

```bash
bun install
bun run typecheck   # TypeScript 严格类型检查
bun test            # 运行全部单元与集成测试（隔离临时目录，零污染 ~/.sgit）
bun run build       # 打包 CLI bundle
bun run build:binary # 编译当前平台单文件可执行程序 dist/sgit
```
