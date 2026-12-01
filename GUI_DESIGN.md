# `sgit` GUI — 设计方案与交互规范

> **定位**：面向 AI Coding Session 的 Git 原生一体化三栏工作台（Operate Mode）。
>
> **状态**：设计草案与可交互原型阶段（交付形态待定：所有 UI 与业务层通过本地 JSON/RPC 契约解耦，后续可零重构落地为内置 `sgit ui` 本地 Web 服务、Tauri 桌面应用 + 菜单栏托盘，或 IDE Webview 面板）。

---

## 1. 目标用户、使用场景与核心任务

- **目标用户**：在多台设备（如公司 Mac + 家用 Mac / Linux 开发机）上同时使用 Antigravity、Claude Code、Codex CLI 等 AI Coding Harness 的开发者。
- **典型使用心态**：处于工程任务流中（Operate Mode），需要**快速确认、对比、恢复或同步**，而非浏览装饰性仪表盘。工具本身应当安静、精准、高信息密度且一眼可信。
- **三大核心高频任务**：
  1. **巡检与捕获（Inspect & Capture）**：一眼看清当前项目下各 Harness 有多少未同步的实时增量，一键 `Commit` 或打 `Checkpoint` 里程碑。
  2. **对比与合并（Diff & Reconcile）**：在交互式 Git 拓扑图上直观看到跨设备分叉（如 `device/mac-b/main`），逐条对比 Turn / Artifact / `context.md` 的语义级差异，并在 Phase 4 中以双层 3-Way Merge 完成冲突裁决。
  3. **时空穿梭与跨工具续聊（Checkout & Handoff）**：定位任意历史分支/Checkpoint 的会话快照，一键还原到 Antigravity（`ConversationService` / `agy`）或导出便携 `HANDOFF.md` 无缝切到 Claude Code / Codex。

---

## 2. 信息架构与一体化三栏布局

工作台采用经典的 **Top Command Bar + 三栏分割工作台（Left Rail + Center Timeline/Graph + Right Inspector）**，无嵌套卡片堆叠，全界面使用 `1px` 细分割线建立清晰空间层次：

```text
┌──────────────────────────────────────────────────────────────────────────────────────────┐
│ [sgit]  Project: my-app ▾  │  Branch: main ▾ (1 diverged)  │  ⌘K Search...  │ ● Synced ↻ │
├──────────────────┬─────────────────────────────┬─────────────────────────────────────────┤
│ LEFT RAIL (248px)│ CENTER PANE (360-400px)     │ RIGHT INSPECTOR (flex-1)                │
│                  │ [ Sessions | Git Graph ]    │                                         │
│ PROJECTS         │                             │ Session Header + Primary Actions:       │
│  ● sgit     [3]  │  Session / Commit List:     │   [Checkout & Resume] [Branch] [Merge]  │
│  ○ rdp      [5]  │   • Refactor Auth (+3 live) │                                         │
│  ○ _global  [2]  │   • Storage Transport       │ Tabs:                                   │
│                  │   • Phase 1 Core Engine     │  [Turns] [Diff] [Artifacts] [3-Way]     │
│ BRANCHES         │                             │                                         │
│  * main          │  (or Interactive SVG DAG:   │  • Turns: Role/Model/Thinking/ToolCalls │
│    exp/r2        │   main / exp / device/* +   │  • Diff: RefA vs RefB Semantic IR Diff  │
│  ! device/mac-b  │   checkpoint/* badges)      │  • Artifacts: context.md + Blob Pointers│
│                  │                             │  • Merge: Layer 1 Turns + Layer 2 LLM   │
│ CHECKPOINTS      │                             │                                         │
│  ◆ v1-core       │ ─────────────────────────── │                                         │
│  ◆ v2-agy        │ [3 unsynced live turns]     │                                         │
│                  │ [Commit msg...] [Commit]    │                                         │
│ HARNESSES        │                             │                                         │
│  [All][Agy][CC]  │                             │                                         │
└──────────────────┴─────────────────────────────┴─────────────────────────────────────────┘
```

### 顶栏（Top Command & Sync Bar，固定高度 `44px`）
- **左区**：`sgit` 标识 + 当前分支快速切换下拉（若存在未合并的 `device/*` 分支，带琥珀色提示点）。
- **中区**：全局搜索框（`⌘K` 快捷键），支持跨项目按会话标题、Turn 内容、Commit SHA、Checkpoint 名称即时过滤。
- **右区**：
  - **Storage & Daemon 状态胶囊**：展示当前后端类型（`WebDAV` / `R2` / `Git` / `rclone`）、Daemon 状态（运行中 / 停止）及上次同步时间；点击展开右侧滑出式 **Storage & Daemon 配置抽屉**。
  - **`Sync` 主按钮**：一键触发 `ingest → commit → pull → push`，同步中展示轻量状态反馈，遇到并发分叉时直接给出“已自动落入 `device/<id>/<branch>` → 点击进入 3-Way Merge”的内联提示条。

### 左栏（Navigation Rail，`248px`，小屏可折叠）
1. **Projects（按项目指纹聚合）**：显示项目名、标准化 Git Remote 简写（或 `_global`）、会话数及未同步增量红/蓝点；点击立即切换全局项目上下文。
2. **Branches**：区分当前分支（`*` 高亮）、普通实验分支、以及**跨设备并发分叉分支**（`device/<deviceId>/<branch>` 显式标注 `diverged` 状态，支持一键发起 Diff 或 Merge）。
3. **Checkpoints**：列出 `checkpoint/*` 注释标签，点击直接在右栏展示该里程碑快照或设为 Diff 基准。
4. **Harnesses 过滤器**：单行紧凑切换条（`All` / `Antigravity` / `Claude Code` / `Codex` / `Gemini CLI`），快速筛选同一项目下不同 AI 工具的会话。

### 中栏（Timeline & Topology，`360px–400px`）
双视图分段切换：
- **`Sessions` 视图**：
  - 聚合展示**已入库会话**与**本机实时 Harness 会话**，清晰区分 `[Synced]`、`[+N live]`、`[New]` 状态。
  - 每条目仅保留最高信号字段：标题、Harness 图标、来源设备（`mac-a` / `mac-b`）、Turn/Artifact 数量、相对时间。
  - **底部常驻快捷捕获条（Quick Commit Bar）**：当当前项目存在未提交的实时增量或脏文件时自动浮现，支持直接输入提交信息一键 `Commit` 或 `Checkpoint`，无需弹窗。
- **`Git Graph` 视图**：
  - 渲染真正的 SVG 多分支拓扑图（`main`、实验分支、`device/*` 分叉与合并连线），每行展示 Commit SHA（等宽 `tabular-nums`）、分支/Checkpoint 胶囊、摘要、来源设备与变更统计。
  - 点击任意节点后，右栏直接切换到该 Commit 的 **语义 IR Diff**（对比其父提交），并支持一键 `Checkout at this Commit`。

### 右栏（Inspector Workbench，`flex-1`）
- **会话/提交上下文头**：标题、slug、`sourceHarness`、`sourceDevice`、快照对应的代码分支与 Commit SHA（如 `main @ 802c6c9`），以及三个核心操作：
  - **`Checkout & Resume`**（内联展开抽屉，而非阻断式模态框）：选择还原 Ref（`HEAD` 或任意 Checkpoint/Commit）、目标 Harness（`Antigravity ConversationService` / `agy CLI` / `Claude Code` / `Codex` / `Portable HANDOFF.md`），即时预览 `HANDOFF.md` 与一键复制 CLI 命令。
  - **`New Branch`**：基于当前会话/里程碑创建分叉分支。
  - **`3-Way Merge`**：当存在分叉分支时高亮提示，一键进入双层语义合并面板。
- **四大工作区标签页**：
  1. **`Turns`（对话时间线）**：清晰呈现每轮 `USER` / `ASSISTANT` / `CHECKPOINT` / `ERROR`；`Thinking` 思考链默认折叠（点击展开）、`Tool Calls` 紧凑胶囊显示工具名与参数摘要、每轮右侧以等宽字体展示模型与 Token 消耗。支持按角色/关键词筛选。
  2. **`Diff`（语义 IR Diff）**：顶部提供 `Base Ref` → `Compare Ref` 下拉器（支持分支、Commit 与 Checkpoint 短名）与 `Semantic IR` / `Raw Git Diff` 切换；按 Project → Session → Metadata 变更 → 新增/删除 Turns → Artifacts（含 Blob 指针大小变化）→ `context.md` 分块展示差异。
  3. **`Artifacts & Context`（产物与摘要）**：左/上展示滚动维护的 `context.md`，下方列出所有 Artifacts，支持 Markdown/文本内联预览；对于超过阈值转为 `.sgit-blob.json` 指针的大文件，明确显示 SHA-256、体积及缓存状态（`Cached Locally` / `Cloud Only — Download`）。
  4. **`Merge`（Phase 4 双层 3-Way Merge 预览）**：
     - 顶部三栏对齐展示 `Base (merge-base)`、`Ours (main)`、`Theirs (device/mac-b/main)`；
     - **Layer 1（结构无损合并）**：自动列出两侧互不冲突的新增 Turns 与 Artifacts（绿色自动勾选）；
     - **Layer 2（语义冲突裁决）**：列出 LLM 识别出的决策分歧卡片，支持逐条一键选择 `Keep Ours` / `Keep Theirs` / `Use LLM Synthesis`（或切换 `--no-llm` 纯结构合并），预览合成后的 `context.md` 并一键提交合并记录至 `merges/`。

---

## 3. 关键状态与边缘场景覆盖

| 状态 | 设计处理 |
| :--- | :--- |
| **首次运行（未初始化 `~/.sgit/`）** | 中栏/右栏展示引导态：自动显示探测到的本机 Harness 列表 + 一键 `Initialize ~/.sgit/` 主按钮，完成后直接进入工作台。 |
| **空项目（当前目录无会话）** | 给出可操作空态：提示“未发现当前项目会话”，提供 `Scan Live Harnesses` 与 `Create Manual Session` 快捷入口。 |
| **未配置远端存储** | 顶栏显示 `Local Only · Add Remote`，点击滑出配置抽屉，按 WebDAV / R2 / S3 / Git / rclone 标签页引导填写，密码写入 `credentials.json (0600)` 且永不回显明文。 |
| **并发分叉 / 离线冲突** | 左栏 `device/*` 分支与顶栏显示非阻塞琥珀色提醒，点击直接进入 `Diff` 或 `3-Way Merge` 视图，绝不弹窗打断阅读。 |
| **大文件 Blob 未在本地缓存** | Artifact 列表中标记 `Cloud Blob · 4.2 MiB`，提供单文件 `Fetch Blob` 按钮，避免阻塞整个会话加载。 |
| **长会话（500+ Turns）** | 采用虚拟滚动 + 顶部角色筛选（`All` / `User + Replies` / `Checkpoints`）+ 快速跳转至最新 Checkpoint。 |

---

## 4. 视觉系统与交互克制原则（Operate Mode）

- **明暗双主题自适应**：完全基于语义化 Surface/Border/Foreground Token（主背景、侧栏二级中性层、内容面板层、1px 细边框），确保长时间编码阅读对比度 ≥ 4.5:1。
- **克制的色彩语义**：
  - 品牌强调色仅用于主操作按钮、当前选中态与聚焦环；
  - 语义色严格绑定状态：`Success`（已同步 / 新增 Turn / 合并通过）、`Warning`（未同步增量 / 设备分叉分支）、`Error`（同步失败 / 删除 Turn / 错误事件）、多分支拓扑使用 3–4 种低饱和高辨识度线条色。
- **字体层级**：
  - 正文与控件采用系统无衬线字体（单一字体家族，紧凑比例 12px–16px，避免夸张大号标题）；
  - 等宽字体 + `tabular-nums` **严格限定**用于 Commit SHA、分支/标签名、文件路径、Turn 编号、Token 数与代码片段。
- **图标与动效**：
  - 统一 `1.5px` 描边线性 SVG 图标，禁用 Emoji 充当 UI 图标；
  - 仅在状态反馈与抽屉/折叠展开时使用 `150–200ms` 指数缓出动效，禁止装饰性入场动画。

---

## 5. 与现有代码的架构解耦方案（待形态确认后落地）

无论后续最终选择 **本地 Web UI (`sgit ui`)** 还是 **Tauri 桌面应用 + 托盘**，底层复用同一套契约：

```text
packages/ui-server (轻薄本地 HTTP+SSE 服务，直接调用 @sgit/core + @sgit/adapters + @sgit/storage)
  ├── GET  /api/bootstrap           # 项目列表、分支、Checkpoints、Remote 配置、Daemon 状态
  ├── GET  /api/sessions            # 聚合 tracked + live sessions
  ├── GET  /api/sessions/:fp/:slug  # Turns + Artifacts + context.md + Merges
  ├── GET  /api/log                 # 结构化 Git DAG 节点与父子关系
  ├── GET  /api/diff?a=...&b=...    # SemanticDiffResult（直接复用 computeSemanticDiff）
  ├── POST /api/commit              # ingestLiveSessions + repo.commit
  ├── POST /api/checkpoint          # repo.checkpoint
  ├── POST /api/sync                # syncWithRemote
  ├── POST /api/checkout            # checkoutRefOrSession
  ├── POST /api/remotes             # addRemote / setRemoteUrl / verify
  └── GET  /api/events (SSE)        # Daemon 状态、实时 Turn 增量与同步进度推送
```

这套前后端边界保证 **零重复业务逻辑**：CLI 与 GUI 共享 100% 相同的 `@sgit/core`、`@sgit/adapters`、`@sgit/storage` 与 `@sgit/llm`。
