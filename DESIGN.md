# `sgit` — Git-Native Multi-Harness Session Version Control

> 用完整 Git 语义（`commit` / `branch` / `push` / `pull` / `merge` / `checkout` / `diff` / `log`）跨设备管理与合并多端 AI Coding Session。
>
> - **存储后端可随意切换**：原生 Git Remote（GitHub / GitLab / SSH / NAS）+ `rclone` 统一传输层（Google Drive / Cloudflare R2 / S3 / OneDrive / Dropbox / WebDAV + `rclone crypt` 端到端加密）。
> - **多 Harness 按项目指纹聚合**：MVP 优先打通 **Antigravity (Desktop / CLI)**，底层采用可插拔 `HarnessAdapter` 架构，后续扩展 **Claude Code**、**Codex CLI**、**Gemini CLI** 等。
> - **交互模型**：后台全自动快照与同步，无分叉静默快进，多端并发分叉自动落入设备分支并在冲突时做双层 3-Way 语义 Merge；同时保留完整 Git 命令行精控能力。

---

## 已敲定的核心技术决策

1. **技术栈**：**TypeScript (Bun / Node)** — 生态丰富、迭代快，后续做 Web/桌面可视化 UI 或 IDE 扩展可直接复用核心包（本机已安装 `bun 1.3.10`、`node v26.11.1`、`pnpm`、`git`、`agy`）。
2. **MVP 优先适配**：**Antigravity (Desktop / CLI)**，同时预留标准 `HarnessAdapter` 接口对接 Claude Code、Codex CLI、Gemini CLI。
3. **存储后端方案**：**原生 Git Remote + 内置 `rclone` Bundle Transport**（不依赖第三方 Python `git-remote-rclone`，仅依赖标准 `rclone` CLI；大文件通过类似 Git LFS 的 Blob 指针存到远端网盘）。
4. **Session 合并策略**：**双层 3-Way Merge** — Layer 1 用 Git 无损合并按轮次拆分的 `turns/` 与 `artifacts/`；Layer 2 以 `merge-base` 为基准调可插拔 LLM（Gemini / Claude / OpenAI / Ollama）做语义整合与冲突裁决（支持 `--no-llm` 回退纯结构合并）。
5. **交互方式**：默认通过 `sgit daemon` / Harness Hook 自动快照与自动推拉；手动 `commit / checkpoint / push / pull / branch / merge / checkout` 作为高级控制手段。
6. **工作目录隔离**：
   - `~/.sgit/`：`sgit` 自己的全局托管目录（`config.json`、`device-paths.json`、`repo/` 真 Git 仓库、`cache/`），**零污染业务代码仓库**；
   - 业务代码目录：在项目目录下运行 `sgit` 自动通过 **Git Root Commit / Remote 指纹** 识别当前项目并聚合该项目的全部 Harness 会话；无关联目录的纯对话归入 `_global/`。

---

## 1. 总体架构

```text
sgit daemon / Hooks (后台自动监听、快照与多端同步)
sgit CLI            (TypeScript / Bun 命令行)
        │
        ▼
packages/core       (Canonical IR Schema、Git 引擎、Project Fingerprint、双层 3-Way Merge 引擎)
   ├── packages/adapters  (HarnessAdapter: antigravity [MVP] -> claude-code / codex / gemini-cli)
   ├── packages/storage   (Native Git Remote + Built-in rclone Bundle Transport + Blob Store)
   └── packages/llm       (Pluggable Semantic Merge: Gemini / Anthropic / OpenAI / Ollama)
```

---

## 2. Canonical Session IR 目录结构（`~/.sgit/repo/`）

```text
~/.sgit/repo/
├── sgit.json                                # 仓库级配置（大文件阈值、Schema 版本）
└── projects/
    ├── _global/                             # 无关联代码目录的全局纯对话
    └── <project-fingerprint>/               # 按 Git Root Commit SHA + 标准化 Remote URL 生成
        ├── project.yaml                     # 项目名、Git Remote URL、已关联的 Harness 列表
        └── sessions/
            └── <session-slug>/
                ├── meta.yaml                # 标题、source_harness、来源设备、关联代码 Commit SHA、标签
                ├── turns/                   # 每轮拆成独立 JSON 文件（并发提交 0 文件冲突）
                │   ├── 0001_macA_a1b2c3.json
                │   └── 0002_macB_d4e5f6.json
                ├── artifacts/               # 计划书、Markdown 报告、截图（超阈值大文件存 Blob 指针）
                ├── context.md               # 滚动上下文摘要 & 语义 Merge 产物
                └── merges/                  # 历次 3-Way Semantic Merge 的冲突裁决记录
```

### Antigravity 本机数据源（已实测确认）
- 对话结构化日志：`~/.gemini/antigravity/brain/<conversation-id>/.system_generated/logs/transcript.jsonl`（每行含 `step_index`, `source`, `type`, `status`, `created_at`, `model`, `content`, `thinking`, `input_tokens`, `output_tokens`）
- 会话 Artifacts 与产物：`~/.gemini/antigravity/brain/<conversation-id>/`
- 元信息只读索引：`~/.gemini/antigravity/conversation_summaries.db`（只读快照读取标题/项目/时间，不直接写入）
- 还原续聊通道：Antigravity 本地 `ConversationService/CreateConversation` HTTP+JSON API 或 `agy` CLI

---

## 3. 核心命令矩阵

| 命令 | 职责 |
| :--- | :--- |
| `sgit init` | 初始化 `~/.sgit/repo/`，扫描本机已安装的 Harness |
| `sgit daemon start / stop / status` | 启停后台自动监听、增量快照与多端同步守护进程 |
| `sgit remote add / set-url <name> <url>` | 切换存储后端（`rclone://gdrive/sgit`、`rclone://r2/sgit`、`git@github.com:...`、本地路径等） |
| `sgit list [--all \| --project <p>]` | 按项目一次性列出所有 Harness 聚合后的 Session 与分支状态 |
| `sgit status` | 查看当前项目各 Harness 未同步增量与分支状态 |
| `sgit checkpoint [-m "..."]` / `sgit commit` | 打命名里程碑或手动快照 |
| `sgit branch [name]` | 为当前 Session 开分叉分支 |
| `sgit push / pull / sync` | 手动推送、拉取或双向同步 |
| `sgit diff <refA> <refB>` | 对比两个节点/分支的 turns、决策与 Artifacts 差异 |
| `sgit merge <branch> [--no-llm]` | 双层 3-Way 合并（支持同 Harness 或跨 Harness 合并） |
| `sgit checkout <ref> [--to <harness>]` | 还原会话到目标 Harness 续聊（跨设备、跨 Harness 通用） |
| `sgit log` | 查看 Session 提交树、分叉与合并历史 |

---

## 4. 仓库目录规划 & 分阶段实施路线

```text
/Users/jonty/code/sgit/
├── DESIGN.md
├── package.json              # Bun workspace root
├── tsconfig.json
└── packages/
    ├── core/                 # Canonical IR (Zod)、Git 引擎、Project Fingerprint、3-Way Merge、Daemon
    ├── storage/              # Native Git Transport + rclone Bundle Transport + Blob Store
    ├── adapters/             # HarnessAdapter 接口 + antigravity (MVP) + claude-code / codex (Phase 2)
    ├── llm/                  # Pluggable LLM providers (Gemini / Anthropic / OpenAI / Ollama)
    └── cli/                  # `sgit` CLI 入口
```

### 实施阶段
- **Phase 1 — 项目骨架与 Core Git IR 引擎**：搭建 Bun TypeScript workspace，实现 Canonical IR Schema、Project Fingerprinting、`~/.sgit/` 与 Git 引擎封装，跑通 `init / status / commit / checkpoint / log / diff / branch` + 单元测试。
- **Phase 2 — Antigravity Adapter 实测打通**：解析本机真实 `transcript.jsonl` + Artifacts + 只读摘要索引，打通 `list / commit / checkout`（通过 `ConversationService` / Handoff 还原续聊）。
- **Phase 3 — 可切换存储后端 & 后台 Daemon**：实现 Native Git + `rclone` Bundle Transport（含乐观锁与大文件 Blob 分离）及 `sgit daemon` 自动监听、快照与同步，实测对接 Google Drive。
- **Phase 4 — 双层 3-Way `sgit merge`**：实现结构合并 + 共同祖先增量提取 + 可插拔 LLM 语义整合与交互式冲突裁决。
- **Phase 5 — 多 Harness 扩展**：接入 Claude Code（`~/.claude/projects/`）、Codex CLI（`~/.codex/sessions/`）、Gemini CLI，实现单项目多 Harness 一次同步与跨 Harness 合并/迁出。
