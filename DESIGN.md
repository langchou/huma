# `huma` — Git-Native Zero-Server Multi-Harness Session Version Control

> 用完整 Git 语义（`commit` / `branch` / `push` / `pull` / `merge` / `checkout` / `diff` / `log`）跨设备管理、同步与合并多端 AI Coding Session —— 零服务端依赖，支持浏览器一键挂载 Cloudflare R2 以及自由切换 Git / WebDAV / S3 / rclone 存储后端。

---

## 已敲定的核心技术决策

1. **技术栈**：**TypeScript (Bun)** — CLI、本地 Git 引擎与零外部依赖存储层均运行在 Bun 上，可编译为跨平台单文件可执行程序。
2. **多 Harness 原生双向适配**：标准 `HarnessAdapter` 接口对接 **Antigravity Desktop**（`antigravity`）、**Antigravity CLI**（`agy-cli`）、**Claude Code**（`claude-code`）、**Codex CLI**（`codex`）、**Kimi CLI**（`kimi`）、**ZCode**（`zcode`）、**Pi Coding Agent**（`pi`）、**Pi Desktop**（`pi-desktop`）、**WorkBuddy**（`workbuddy`）以及 **Gemini CLI**（`gemini-cli`），支持双向增量摄取与原生可回翻历史写回 + 便携 `HANDOFF.md` 兜底。
3. **零 Server 云端存储模型**：
   - **浏览器一键挂载 Cloudflare R2（默认推荐）**：`huma mount cloudflare` 自动弹开浏览器通过 Cloudflare OAuth（`wrangler login`）完成授权 → 自动创建/复用 `huma-storage` R2 桶 → 绑定 `cf-r2://huma-storage` → 若桶内已有历史会话则自动拉取（新电脑零密钥、零部署、零记 URL）；
   - **Bring Your Own Storage（自由切换存储后端）**：原生 Git Remote、零依赖原生 WebDAV（HTTP `ETag`/`If-Match` 原子 CAS）、原生 S3 / Cloudflare R2 / MinIO（`Bun.S3Client` SigV4）以及可选 `rclone://`，随时通过 `huma remote set-url` 热切换。
4. **并发与大文件安全**：
   - 对象存储后端通过 `manifest.json` 乐观代数检查、HTTP `ETag`/`If-Match` 条件写入或租约锁防止多机并发覆盖，分叉时自动保护到 `device/<deviceId>/<branch>`；
   - 超阈值大文件（默认 >1 MiB）自动拆分为 `.huma-blob.json` 指针与内容寻址 `blobs/sha256/*` 对象。
5. **Session 合并策略**：**双层 3-Way Merge** — Layer 1 用 Git 无损合并按轮次拆分的 `turns/` 与 `artifacts/`；Layer 2 以 `merge-base` 为基准调可插拔 LLM（Gemini / Claude / OpenAI / Ollama）做语义整合与冲突裁决（支持 `--no-llm` 回退纯结构合并）。
6. **工作目录隔离**：
   - `~/.huma/`：`huma` 自己的全局托管目录（`config.json`、`credentials.json` [0600]、`device-paths.json`、`repo/` 真 Git 仓库、`cache/`），**零污染业务代码仓库**；
   - 业务代码目录：在项目目录下运行 `huma` 自动通过 **Git Root Commit / 标准化 Remote URL 指纹** 识别当前项目并聚合全部 Harness 会话；无关联目录的纯对话归入 `_global/`。

---

## 1. 总体架构

```text
huma daemon / Hooks (后台自动监听、快照与多端同步)
huma CLI            (TypeScript / Bun 命令行，含浏览器 Cloudflare R2 一键挂载)
        │
        ▼
packages/core       (Canonical IR Schema、Git 引擎、Project Fingerprint、语义 Diff)
   ├── packages/adapters  (HarnessAdapter: antigravity / agy-cli / claude-code / codex / kimi / zcode / pi / pi-desktop / workbuddy / gemini-cli)
   ├── packages/storage   (Cloudflare R2 OAuth + Native Git + WebDAV + S3/R2 + rclone + Blob Store + E2E Crypto)
   └── packages/llm       (Pluggable Semantic Merge: Gemini / Anthropic / OpenAI / Ollama)
```

---

## 2. Canonical Session IR 目录结构（`~/.huma/repo/`）

```text
~/.huma/repo/
├── huma.json                                # 仓库级配置（大文件阈值、Schema 版本）
└── projects/
    ├── _global/                             # 无关联代码目录的全局纯对话
    └── <project-fingerprint>/               # 按 Git Root Commit SHA + 标准化 Remote URL 生成
        ├── project.yaml                     # 项目名、Git Remote URL、已关联的 Harness 列表
        └── sessions/
            └── <session-slug>/
                ├── meta.yaml                # 标题、sourceHarness、来源设备、关联代码 Commit SHA、标签
                ├── turns/                   # 每轮拆成独立 JSON 文件（并发提交 0 文件冲突）
                │   ├── 0001_macA_a1b2c3.json
                │   └── 0002_macB_d4e5f6.json
                ├── artifacts/               # 计划书、Markdown 报告、截图（超阈值大文件存 .huma-blob.json 指针）
                ├── context.md               # 滚动上下文摘要 & 语义 Merge 产物
                └── merges/                  # 历次 3-Way Semantic Merge 的冲突裁决记录
```

---

## 3. 零服务端对象同步协议与端到端加密（`packages/storage`）

- **统一 Bundle + Blob 布局**（适用于 `cf-r2://`、`webdav://` / `webdavs://`、`s3://` / `r2://`、`rclone://`）：
  - `manifest.json`：记录各分支最新 Commit SHA、代数（`generation`）、最近更新设备、对应 Git Bundle 路径以及加密标志（`encrypted` + 加盐 `keyHint` 指纹）；
  - `bundles/<branch>/<sha>.bundle`：增量/全量 Git Bundle，完整保留 Commit 历史与 `checkpoint/*` 注释标签；
  - `blobs/sha256/<prefix>/<sha256>`：内容寻址大文件对象池，按需去重上传与拉取。
- **内置无损压缩与可选端到端加密（`crypto-codec.ts`）**：
  - **自动无损压缩（`HUMACMP1`）**：上传前默认对 Git Bundle 与大文件 Blob（`>1 MiB`）执行 gzip 压缩帧封装；读取时若不带魔数头则透明回退原始字节，100% 向后兼容存量桶；
  - **客户端端到端加密（`HUMAENC1`）**：通过 `--passphrase <secret>`、`HUMA_PASSPHRASE` 或 `HUMA_ENCRYPTION_KEY` 启用 `AES-256-GCM`（`scrypt` KDF 派生 256-bit 密钥 + 每帧独立随机 16B Salt & 12B IV + 16B GCM Tag），并在上传前校验 `manifest.keyHint`，防止误推明文或口令错配。
- **凭据与安全边界**：
  - `cf-r2://` 复用官方 Wrangler CLI 的浏览器 OAuth 会话，`huma` 无需托管任何云端服务端；
  - WebDAV / S3 密钥与远端加密口令仅保存在本机 `~/.huma/credentials.json`（`0600` 权限），绝不写入 `config.json` 或 Git 历史。

---

## 4. 实施阶段

- [x] **Phase 1 — Core Git IR 引擎与 CLI**：Canonical IR Schema、Project Fingerprinting、`~/.huma/` 隔离与 Git 引擎封装、`init / status / commit / checkpoint / log / diff / branch`。
- [x] **Phase 2 — Antigravity Adapter**：只读解析 `conversation_summaries.db` + `transcript.jsonl` / `transcript_full.jsonl` + Artifacts，打通增量 `list / commit / checkout`。
- [x] **Phase 3 — 零服务端多存储后端 & 后台 Daemon**：`huma mount cloudflare` 浏览器 OAuth 直连 R2、Native Git、零依赖 Native WebDAV & S3/R2、可选 `rclone://` Bundle Transport、大文件 Blob Store 与 `huma daemon`。
- [ ] **Phase 4 — 双层 3-Way `huma merge`**：结构合并 + 共同祖先增量提取 + 可插拔 LLM 语义整合与冲突裁决。
- [x] **Phase 5 — 多 Harness 扩展**：原生双向接入 Antigravity Desktop、Antigravity CLI（`~/.gemini/antigravity-cli`）、Claude Code（`~/.claude/projects/`）、Codex CLI（`~/.codex/sessions/`）、Kimi CLI（`~/.kimi`）、ZCode（`~/.zcode`）、Pi Coding Agent（`~/.pi/agent/sessions`）、Pi Desktop（`~/.pi-desktop`）与 WorkBuddy（`~/.workbuddy`）。
