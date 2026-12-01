# `huma` — Git-Native Multi-Harness Session Version Control & Self-Hostable Hub

> 用完整 Git 语义（`commit` / `branch` / `push` / `pull` / `merge` / `checkout` / `diff` / `log`）跨设备管理与合并多端 AI Coding Session，并提供可一键部署到 **Cloudflare Workers + R2** 或 **Docker / 本机单进程** 的 **Huma Host** 个人云端 Hub 与 Web 门户。

---

## 已敲定的核心技术决策

1. **技术栈**：**TypeScript (Bun / Hono / Web Standards)** — CLI 与本地 Git 引擎运行在 Bun 上；服务端 `@huma/server` 基于纯 Web Standards + Hono 构建，同一套代码同时部署到 **Cloudflare Workers + R2** 和 **Docker / `huma serve` (Bun + Disk)**。
2. **MVP 优先适配**：**Antigravity (Desktop / CLI)**，同时预留标准 `HarnessAdapter` 接口对接 Claude Code、Codex CLI、Gemini CLI。
3. **双层托管与存储模型**：
   - **Huma Host（推荐）**：GitHub 风格的个人 Session Hub（Web 门户 + 设备 Token 管理 + 浏览器一键授权 + `/api/v1/objects/*` 原子 CAS 对象同步 + `/api/v1/catalog` 门户只读索引），服务端零 `git` 二进制依赖，完美跑在 Cloudflare Workers 边缘节点。
   - **Bring Your Own Storage**：原生 Git Remote、零依赖原生 WebDAV（HTTP `ETag`/`If-Match` CAS）、原生 S3 / Cloudflare R2 / MinIO（`Bun.S3Client`）以及可选 `rclone://`，随时 `huma remote set-url` 热切换。
4. **浏览器优先授权体验**：
   - `huma mount cloudflare`（**零 Server 默认推荐**）：弹开浏览器通过 Cloudflare OAuth（`wrangler login`）点一下授权 → 自动建/复用 `huma-storage` R2 桶 → 绑定 `cf-r2://huma-storage` → 若桶内已有历史会话自动拉取（新电脑零密钥、零记 URL）；
   - `huma host deploy`（**可选 Web 门户升级**）：在同一个 R2 桶之上零迁移套一层 135KB Cloudflare Worker 门户，支持浏览器随时查看会话与 `huma login <host-url> --clone` 单设备可吊销 Token 授权。
5. **Session 合并策略**：**双层 3-Way Merge** — Layer 1 用 Git 无损合并按轮次拆分的 `turns/` 与 `artifacts/`；Layer 2 以 `merge-base` 为基准调可插拔 LLM（Gemini / Claude / OpenAI / Ollama）做语义整合与冲突裁决（支持 `--no-llm` 回退纯结构合并）。
6. **工作目录隔离**：
   - `~/.huma/`：`huma` 自己的全局托管目录（`config.json`、`credentials.json` [0600]、`device-paths.json`、`repo/` 真 Git 仓库、`cache/`、`server-data/`），**零污染业务代码仓库**；
   - 业务代码目录：在项目目录下运行 `huma` 自动通过 **Git Root Commit / 标准化 Remote URL 指纹** 识别当前项目并聚合全部 Harness 会话；无关联目录的纯对话归入 `_global/`。

---

## 1. 总体架构

```text
huma daemon / Hooks (后台自动监听、快照与多端同步)
huma CLI            (TypeScript / Bun 命令行，含浏览器 OAuth 部署与设备登录)
        │
        ▼
packages/core       (Canonical IR Schema、Git 引擎、Project Fingerprint、语义 Diff)
   ├── packages/adapters  (HarnessAdapter: antigravity [MVP] -> claude-code / codex / gemini-cli)
   ├── packages/storage   (Huma HTTP Transport + Native Git + WebDAV + S3/R2 + rclone + Blob Store)
   ├── packages/server    (Hono Dual-Runtime Huma Host: Cloudflare Workers+R2 & Bun/Docker+Disk + Web Portal)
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

## 3. Huma Host 协议与安全边界（`packages/server`）

- **认证机制**：
  - Web 门户：`HUMA_ADMIN_TOKEN` 恒定时间比对（Web Crypto）→ 签发 HMAC-SHA256 `HttpOnly` Cookie (`huma_session`)；
  - CLI 设备：`huma_tok_*` 随机令牌经 SHA-256 哈希存入 `auth/tokens.json`，支持按设备独立吊销；
  - 浏览器设备批准流（Device Auth Flow）：`POST /api/v1/auth/device-flow/start` 生成 5 分钟 TTL 临时请求 → 浏览器访问 `/approve?id=...` 确认 8 位验证码并批准 → CLI 轮询一次性取回 minted device token（取完即销毁明文）。
- **存储隔离**：
  - `/api/v1/objects/*` 实施严格路径前缀白名单（仅允许 `manifest.json`、`bundles/*`、`blobs/*`、`locks/*`），阻断一切对 `auth/*` 与 `index/*` 的直接访问以及路径穿越；
  - 支持原生 `ETag` / `If-Match` / `If-None-Match` 原子条件写入（R2 原生 `onlyIf` + Disk 原子临时文件替换），冲突返回 HTTP `412 Precondition Failed`。
- **零 `git` 门户索引**：
  - `HumaHttpStorageTransport.push()` 在推送完 Git Bundle 与大文件 Blob 后，自动同步轻量 JSON 读索引至 `PUT /api/v1/catalog` 和 `PUT /api/v1/sessions/:projectFp/:slug`，确保 Cloudflare Workers 无 `git` 二进制也可秒级渲染完整 Web 门户。

---

## 4. 实施阶段

- [x] **Phase 1 — Core Git IR 引擎与 CLI**：Canonical IR Schema、Project Fingerprinting、`~/.huma/` 隔离与 Git 引擎封装、`init / status / commit / checkpoint / log / diff / branch`。
- [x] **Phase 2 — Antigravity Adapter**：只读解析 `conversation_summaries.db` + `transcript.jsonl` / `transcript_full.jsonl` + Artifacts，打通增量 `list / commit / checkout`。
- [x] **Phase 3 — 可切换存储后端 & 后台 Daemon**：Native Git + 零依赖 Native WebDAV & S3/R2 + 可选 `rclone://` Bundle Transport + 大文件 Blob Store + `huma daemon`。
- [x] **Phase 3.5 — Huma Host 与浏览器一键授权**：双运行时 Hono 服务端（Cloudflare Workers + R2 & Docker / `huma serve`）、Web 门户、`huma host deploy`（Cloudflare OAuth）与 `huma login --clone`（浏览器设备批准）。
- [ ] **Phase 4 — 双层 3-Way `huma merge`**：结构合并 + 共同祖先增量提取 + 可插拔 LLM 语义整合与冲突裁决。
- [ ] **Phase 5 — 多 Harness 扩展**：原生接入 Claude Code（`~/.claude/projects/`）、Codex CLI（`~/.codex/sessions/`）、Gemini CLI。
