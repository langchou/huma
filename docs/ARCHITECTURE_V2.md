# Huma v2 架构设计文档（RFC — Final）
## 面向 AGI 时代的纯 Rust Session 资产管理与高并发同步引擎

> **状态**：Accepted（经 `/grill-me` 全链路评审锁定 ADR-1 ~ ADR-12）  
> **产品形态**：彻底砍掉 CLI 与 Bun/TS 运行时，高度聚焦两大交付物 —— **Huma Desktop（Tauri 2 + React/Vite + 进程内纯 Rust 引擎与内置后台同步）** 与 **Huma Server（企业级自托管单二进制 Sync Catalog Server）**  
> **演进策略**：拉出全新 `v2` 分支直接替换旧 Git 存储引擎与 `packages/*` TS 代码树；内置无 `git` 依赖的 `v1 → v2` 迁移器与可视化导出 Git 仓库能力。

---

## 1. 已锁定的核心架构决策（ADR 总表）

| 编号 | 决策主题 | 锁定结论 |
| :--- | :--- | :--- |
| **ADR-1** | 仓库演进路径 | 拉出全新 `v2` 分支直接替换旧 Git 引擎与 `packages/*` TS 代码树，不在长期维护中背负双存储引擎包袱。 |
| **ADR-2** | 统一技术栈与 GUI 策略 | **后端全量 Rust 化 Cargo Workspace**（`huma-core` / `huma-storage` / `huma-adapters` / `huma-server` + `apps/desktop/src-tauri`），彻底移除 Bun/TS 后端运行时；**GUI 保留现有 Tauri 2 + React/Vite 前端**（零 UI 重写浪费，且组件可复用到未来企业 Web Console），`src-tauri` 进程内直调 Rust 核心库，零子进程开销。 |
| **ADR-3** | 产品形态边界（砍掉 CLI） | **彻底砍掉独立 CLI 与无头客户端二进制**，只聚焦 **Desktop + Enterprise Server**。原独立后台守护进程（PID/SIGUSR1/control-file）合并为 Desktop 进程内常驻 `tokio` 托盘同步服务，消除跨进程锁与环境路径问题。 |
| **ADR-4** | 领域模型 | **统一逻辑 Session + 多 Head（Fork-First DAG）**：每个 `Head` 记录 `(headId, ownerDeviceId, harness, sourceConversationId, forkedFrom)`，同时支持**跨设备并发分叉**与**跨 Agent 接力**（如 Antigravity → Claude Code → Codex）汇聚在同一棵 Session 血缘树内。 |
| **ADR-5** | 原生镜像与去重 | **FastCDC 内容分块去重 + Zstd 压缩 + 分层保留**：轻量 `TurnObject` 与用户 Artifact 每轮永久不可变留存；大体积原生二进制镜像（`.db` / `.pb`）仅随「最新 Head / 显式 Checkpoint / 分叉点」打包上传。 |
| **ADR-6** | 默认拉取策略 | 索引与文本 Turn 自动增量同步；大体积原生镜像默认 **按需懒加载（On-Demand Lazy Hydration）**，允许用户在 Desktop 设置中按远端切换为全量热备（`eager`）。 |
| **ADR-7** | 零服务端 Mode A 治理 | **Per-Writer Partitioned WAL + 日常严格纯追加（零后台自动删除）**：写路径 0 锁、0 条件写、0 重试；Epoch Compaction（不可变编号 Epoch 文件，兼容 GDrive/rclone）与孤儿 Chunk GC 仅由用户在 Desktop 存储设置中显式触发（含 Dry-Run 预览与安全宽限期）。 |
| **ADR-8** | 企业级 Mode B 形态 | 同仓独立 crate `crates/huma-server`：单二进制 Rust 自托管控制面，支持 **PostgreSQL（中大型企业）** 与 **SQLite（小团队单机）**，大对象始终通过预签名 URL 直传企业自有 S3/R2/MinIO/OSS。 |
| **ADR-9** | DLP 与二进制镜像冲突 | **分层门控策略**：Canonical Turn 与文本 Artifact 入库前强制执行确定性脱敏；原生二进制镜像上传前做只读扫描，命中 Secret 时企业模式自动剥离/拦截（恢复时从脱敏 Turn 重建安全会话），个人私有 E2EE 桶可配置为告警放行。 |
| **ADR-10** | 加密与检索边界 | **双档 `HUMAENC2` 信封加密**：个人与企业绝密项目走「零知识 E2EE」（客户端口令或 X25519 多人公钥解封 DEK，本地 FTS5 检索）；企业常规协作项目走「企业 KMS 托管 KEK」（对象存储仍强密文且支持离职撤权，同时允许内网 `huma-server` 建全局检索与合规审计）。 |
| **ADR-11** | 33+ Adapter 移植策略 | 分两梯队 Rust 原生移植：Phase 1 优先完成核心 10 款 + 通用声明式 JSONL/SQLite 驱动框架，Phase 1.5 基于通用驱动补齐剩余 23+ 款（以 v1 TS 测试样例作黄金 fixture），合回 `main` 前 100% 保持 33+ 零回退。 |
| **ADR-12** | 外部依赖与 v1 迁移 | 核心存储 **100% 纯 Rust 零外部依赖**（原生 S3/R2/OSS/WebDAV/GDrive REST + 本地目录），仅保留可选 `rclone://` 通道兼容冷门网盘；Desktop 内置无 `git` 依赖的 `v1 → v2` 一键无损迁移向导与「导出为 Git 仓库」逃生舱。 |

---

## 2. 第一性原理：为什么放弃 Git-Native 作为底层存储

Git 面向「最终收敛成唯一一份可执行源码」的场景，而 AGI 时代的 AI Session 是「**持续增长、天然多路并发分叉、包含大体积状态快照的不可变因果执行图**」。

| 维度 | v1（Git-Native + Bun CLI + 外部 Daemon） | v2（Pure Rust Core + SQLite + 分片 WAL/Catalog + Desktop 内嵌引擎） |
| :--- | :--- | :--- |
| **并发写入吞吐** | 所有设备争抢全局唯一 `manifest.json` 与 `main` 分支（单点热点 + 乐观锁风暴） | **Per-Writer 分区无锁追加**（Mode A）或 **行级 MVCC**（Mode B），写吞吐随节点线性扩展 |
| **多端/多 Agent 续写** | 强行合并进同一目录，导致轮次交错、`.db`/`.pb` 被 LWW 静默覆盖 | **Fork-First 多 Head DAG**：每端/每 Agent 推进各自 Head，历史与原生镜像 100% 无损并存 |
| **克隆与拉取粒度** | 整库 Monorepo 全量同步 | **元数据优先 + 按需懒加载（Lazy Hydration）**：秒级同步索引，查看/恢复时按需拉取原生镜像 |
| **本地性能与运维** | 几十万零散文件 + `.git/index.lock` + Bun 子进程 + 独立 PID 守护进程 | **纯 Rust 进程内调用 + SQLite（WAL + FTS5）+ FastCDC CAS**：零子进程、首屏 `< 5ms` |
| **主键与时钟安全** | 依赖 `title` 生成 slug（纯中文/同名并发碰撞）；依赖裸墙钟 | **UUIDv7 全局唯一 `sessionId`** + **内容哈希 `turnHash`** + **HLC 混合逻辑时钟** |
| **企业治理与安全** | 全桶单口令、无 RBAC、无前置 DLP、无法离职撤权 | **前置分层 DLP** + **双档 `HUMAENC2` 信封加密 / KMS** + **RBAC** + **可签名审计链** |

---

## 3. 总体分层架构与 Cargo Workspace 布局

### 3.1 Cargo Workspace 模块划分（干净聚焦，无 CLI 包袱）

```text
huma/
├── Cargo.toml                         # Rust Workspace Root
├── docs/
│   ├── ARCHITECTURE_V2.md             # 本架构 RFC
│   └── PHASE1_SPEC.md                 # Phase 1 详细 DDL / wire format / Trait 规格
├── crates/
│   ├── huma-core/                     # 领域模型、HLC、UUIDv7、SQLite WAL+FTS5、FastCDC CAS、Fork-First 多 Head、分层 DLP、HUMAENC2、v1 迁移器、Git 导出器
│   ├── huma-storage/                  # 纯 Rust 零外部依赖对象存储 (S3/R2/OSS/WebDAV/GDrive/Local + 可选 rclone)、Per-Writer WAL、SyncCatalog 客户端
│   ├── huma-adapters/                 # 33+ 款 AI Coding Harness 纯 Rust 原生适配器（Tier 1 头部 + 通用 JSONL/SQLite 声明式驱动）
│   └── huma-server/                   # 企业级自托管 Sync Catalog Server（单二进制，Postgres / SQLite + 预签名直传 + RBAC + SSE）
└── apps/
    └── desktop/
        ├── src/                       # React + Vite 前端（保留 Editorial Bento 视觉，升级多 Head 族谱树、DLP 审计、存储清理与迁移向导）
        └── src-tauri/                 # Tauri 2 宿主：进程内直调核心库 + 内置 tokio 后台托盘同步服务（取代旧 CLI 与 detached daemon）
```

### 3.2 分层系统架构图

```mermaid
flowchart TD
    subgraph DesktopApp["1. Huma Desktop (Tauri 2 + React/Vite, 单一原生进程)"]
        UI["React Frontend (多 Head 族谱树 / 菜单栏浮窗 / 迁移与 GC 面板)"]
        TAURI["src-tauri IPC & 内置 Tokio 托盘同步调度器 (fs notify + 空闲感知 + OS QoS)"]
        ADAPT["crates/huma-adapters (33+ 纯 Rust 只读摄取与多 Head 还原)"]
    end

    subgraph Core["2. 本地核心引擎 (crates/huma-core, ~/.huma/v2/)"]
        C1["SQLite Index (WAL + FTS5 + 多 Head 血缘图)"]
        C2["CAS Store (FastCDC 分块 + Zstd + 不可变 Pack / Chunk)"]
        C3["HLC Clock + Device Affinity 路由 + Outbox 离线队列"]
    end

    subgraph Security["3. 前置安全与治理管线"]
        S1["分层 DLP 引擎 (Canonical 强制脱敏 / 二进制镜像扫描门控)"]
        S2["HUMAENC2 双档信封加密 (零知识 E2EE / 企业 KMS)"]
        S3["Merkle 哈希链 + 可选 Ed25519 签名"]
    end

    subgraph Sync["4. 双模同步面 (crates/huma-storage, Data/Catalog 分离)"]
        subgraph DataPlane["数据面 (Immutable Object Storage)"]
            D1["纯 Rust 原生客户端: S3 / R2 / OSS / WebDAV / GDrive / Local (+ 可选 rclone)"]
            D2["不可变 packs/ 与 chunks/ (FastCDC 去重)"]
        end
        subgraph CatalogPlane["目录控制面 (SyncCatalog Trait)"]
            M1["Mode A 零服务端: Per-Writer WAL (日常纯追加) + UI 显式 Compact/GC"]
            M2["Mode B 企业服务: crates/huma-server (Postgres/SQLite 行级 MVCC + RBAC + SSE)"]
        end
    end

    UI <--> TAURI
    TAURI <--> ADAPT
    TAURI <--> C1
    ADAPT --> C1
    C1 <--> C2
    C1 --> C3
    C3 --> S1 --> S2 --> S3
    S3 --> D1
    S3 --> M1
    S3 --> M2
    D1 --- D2
    M1 -. "元数据指针" .-> D2
    M2 -. "预签名直传与元数据索引" .-> D2
```

---

## 4. 核心领域模型（Unified Session + Cross-Harness Multi-Head DAG）

### 4.1 不可变事实 vs. 轻量可变指针

```mermaid
erDiagram
    PROJECT ||--o{ SESSION : contains
    SESSION ||--o{ SESSION_HEAD : "has 1..N heads (per device / harness / branch)"
    SESSION_HEAD }o--|| SNAPSHOT : "points to headSnapshotHash"
    SNAPSHOT }o--|| TURN : "tipTurnHash"
    SNAPSHOT ||--o{ ARTIFACT_ENTRY : "tree (user files + native mirrors)"
    ARTIFACT_ENTRY }o--|{ CHUNK : "FastCDC chunk manifest"
    TURN }o--o{ TURN : "parentTurnIds (Causal DAG)"
```

1. **`Project`**：沿用 v1 标准化指纹（Git Root Commit + 标准化 Remote URL）与零系统调用 macOS TCC 词法防护；企业模式下归属 `orgId`。本机目录映射 `device-paths.json` 绝不入云。
2. **`Session`（逻辑任务根）**：
   - 主键 `sessionId`：**UUIDv7**（时间有序、全局唯一、彻底消除标题 slug 碰撞）。
   - `displaySlug` 仅为展示友好别名；`title` 与 `visibility` 采用基于 HLC 的 LWW-Register；`tags` 采用 OR-Set（并集无冲突）。
3. **`TurnObject`（不可变内容寻址节点）**：
   - `turnHash = sha256(canonical_json)`。
   - `parentTurnIds: Vec<String>`：支持根（0 父）、线性/分叉（1 父）、显式多 Head 汇总 Synthesize（≥2 父）。
   - 携带 `hlc`、`actor`（human / agent / subagent / model / device / harness）、`codeProvenance`（repo commit / branch / worktree / PR）、`content`、`thinking`、`toolCalls`、`usage`、`dlpReport`。
4. **`SnapshotObject`（不可变状态快照）**：
   - 绑定某条 Head 在某一时刻的 `tipTurnHash`、`parentSnapshotHash`、`contextChunkList`、`artifactEntries`（每项指向 FastCDC Chunk 清单与原始 SHA-256）以及 `snapshotKind`（`auto` | `checkpoint` | `fork` | `head_latest`）。
   - **分层保留规则（ADR-5）**：`auto` 高频中间快照仅记录轻量 Turn 与变更的用户文本 Artifact，**不打包原生二进制镜像**；仅 `head_latest`、`checkpoint` 与 `fork` 快照携带原生 `.db`/`.pb` 的 FastCDC 清单。
5. **`SessionHead`（并发分叉与跨 Agent 接力指针）**：
   - 主键 `(sessionId, headId)`。
   - 记录 `ownerDeviceId`、`harness`、`sourceConversationId`、`headSnapshotHash`、`tipTurnHash`、`forkedFrom`（`{ headId, turnHash, snapshotHash, reason }`）、`status`（`active` | `archived` | `synthesized`）。
   - **设备与 Agent 亲和路由**：
     - 本地 `head_bindings(harness, source_conversation_id) -> (session_id, head_id)` 登记表由摄取和 Desktop 恢复（Restore）维护；
     - PC 1 用 Antigravity 跑长任务的同时，PC 2 将该会话恢复到 Antigravity 或 Claude Code 续写，PC 1 持续推进 `head/pc-1/antigravity`，PC 2 持续推进 `head/pc-2/<harness>`，二者汇聚在同一 `sessionId` 的 DAG 下，**写路径完全正交、0 冲突**。

### 4.2 多端并发与跨 Agent 接力示意图

```mermaid
flowchart LR
    T1["Turn 1..5 (PC 1 · Antigravity)"] --> T6A["Turn 6A..40A (PC 1 长任务 · Antigravity)"]
    T6A --> SA["Snapshot A (最新 .db A via FastCDC)"]
    T1 --> T6B["Turn 6B..12B (PC 2 接力 · Claude Code)"]
    T6B --> SB["Snapshot B (最新 JSONL via FastCDC)"]
    SA -. "Desktop 显式 Synthesize" .-> T99["Turn 99 (汇总新起点 · Head C)"]
    SB -. "Desktop 显式 Synthesize" .-> T99
```

---

## 5. 高并发同步协议（Mode A 零服务端 & Mode B 企业服务）

### 5.1 混合逻辑时钟（HLC）
- 统一采用 `HLC { physical_ms: u64, logical: u16, node_id: [u8; 8] }`，编码为定长字典序字符串，保证跨节点因果偏序与确定性 tie-break，并设置物理时钟超前漂移护栏（默认 ±5 分钟）。

### 5.2 Mode A：零服务端高并发协议（Per-Writer WAL + 纯追加）

```text
<bucket>/<prefix>/v2/
├── vault.json                                     # 仓库协议版本、加密档位、KMS/KeyHint
├── objects/
│   ├── packs/<sha256[0..2]>/<packSha256>.hpack    # 不可变 Turn + Snapshot 批处理包 (Zstd + HUMAENC2)
│   └── chunks/<sha256[0..2]>/<chunkSha256>.hchk   # 不可变 FastCDC 数据块 (Zstd + HUMAENC2)
├── writers/
│   ├── <deviceId-A>/
│   │   ├── wal/<hlc_hex>-<ulid>.hwal              # PC 1 独占追加事件段（仅追加，永不修改）
│   │   └── cursor.json                            # PC 1 自己维护的最新 WAL 指针
│   └── <deviceId-B>/
│       ├── wal/<hlc_hex>-<ulid>.hwal              # PC 2 独占追加，与 PC 1 0 锁竞争
│       └── cursor.json
└── epochs/
    └── <epochSeq_u64_hex>-<hlc_hex>-<sha8>.hepoch # 仅由显式 Compact 生成的不可变基线
```

- **写路径（日常自动同步）**：严格 **Append-Only**，绝不删除云端任何对象，绝不写入共享全局文件。PC 1 与 PC 2 同时推送时，Chunk/Pack 按内容寻址幂等上传，WAL 写入各自 `writers/<deviceId>/`，实现 **0 锁、0 条件写、0 重试风暴**。
- **读路径与懒加载**：
  1. 首次接入先 `LIST epochs/` 取序号最大的合法不可变 Epoch 基线（兼容 Google Drive / rclone 等无 CAS 后端），再补读各 `writers/*/wal/` 中更新的事件段；
  2. 日常同步只拉取其他设备的 `cursor.json` 与新增 `.hwal` 段，幂等写入本地 SQLite，并实时向 Desktop UI 发送事件刷新视图；
  3. 文本 Turn Pack 自动拉取以支持本地全文检索；大体积原生镜像 Chunk 默认按需懒加载（`on-demand`），在 Desktop 预览 Artifact 或点击恢复（Restore）时并发拉取重组。
- **显式压缩与垃圾回收（Desktop 存储管理面板）**：
  - **Compact**：将已落盘的历史 WAL 压实成新的不可变 `.hepoch` 基线文件（支持 Dry-Run 预览）。
  - **GC（默认 7 天安全宽限期）**：仅删除早于最新 Epoch 水位且超过宽限期的旧 WAL，以及确认不被任何存活 Epoch/WAL/宽限期内对象引用的孤儿 Chunk。

### 5.3 Mode B：企业级 Sync Catalog Server（`crates/huma-server`）
- **控制面与数据面分离**：大体积 `.hpack` / `.hchk` 永远通过服务端签发的短期预签名 URL 直传企业自有 S3/R2/MinIO/OSS，服务端不经手大流量。
- **存储引擎**：内置双驱动——**PostgreSQL**（企业高并发生产推荐，行级 MVCC + 分区表 + 全文/向量扩展）与 **SQLite**（小团队单二进制零运维开箱即用）。
- **核心 API**：
  - `POST /v2/objects/presign`：批量哈希判重（企业级秒传去重）+ 签发对象存储直传/直下预签名 URL；
  - `POST /v2/sync/push`：按 `(org_id, project_id, session_id, head_id)` 做行级 MVCC 事务提交并分配单调 `server_seq`；
  - `GET /v2/sync/pull?projectId=...&cursor=...`：游标增量拉取 + RBAC 权限过滤；
  - `GET /v2/sync/stream`：SSE 实时变更推送，直达 Desktop 前端；
  - 企业级审计日志、合规保留策略与加密擦除（Crypto-Shredding）。

---

## 6. 安全、DLP 与企业治理架构

1. **前置分层 DLP 引擎（`crates/huma-core/src/dlp`）**：
   - 在计算 `turnHash` 与加密打包**之前**执行；
   - **Canonical Turn 与文本 Artifact**：命中高置信度规则（云厂商 Key、LLM API Key、SSH/TLS 私钥、JWT、数据库连接串、企业自定义正则）时，按策略确定性脱敏为 `[REDACTED:<RULE>:<sha8>]` 或阻断；
   - **原生二进制镜像（`.db` / `.pb`）**：只读字节/UTF-8 扫描；若命中 Secret，**企业模式默认自动剥离该镜像**（仅同步已脱敏 Canonical Turns，元数据标记 `nativeMirrorRedacted: true`，恢复时从脱敏 Turn 安全重建本地会话或 `HANDOFF.md`）；个人私有 E2EE 桶支持配置 `warn` 放行。
2. **双档 `HUMAENC2` 信封加密（`crates/huma-core/src/crypto`）**：
   - 所有 `.hpack` / `.hchk` / `.hwal` 均使用统一 `HUMAENC2` 帧格式（内部包裹 `Zstd` 压缩载荷，每个 `Project` 或高敏 `Session` 拥有独立 256-bit DEK，支持密钥版本号 `keyId` 轮换）。
   - **档位 1 — Zero-Knowledge E2EE**：KEK 仅存于客户端（Argon2id/scrypt 主口令 或 X25519 多接收者公钥信封），云存储与 `huma-server` 均无权解密，搜索全在授权客户端本地 SQLite FTS5 执行。
   - **档位 2 — Enterprise KMS**：KEK 托管在企业 AWS KMS / GCP KMS / HashiCorp Vault；对象存储中仍为强密文，成员离职时吊销 KEK 授权并轮换新 DEK 即可即时撤权，同时允许受控内网 `huma-server` 建立全局全文/语义搜索、合规审计与轨迹数据集导出。
   - 保留 `HUMACMP1` / `HUMAENC1` 只读解码器以兼容 v1 历史迁移读取。

---

## 7. 全量 Rust 分阶段路线图与 v1 迁移方案

### 7.1 四阶段交付计划

| 阶段 | 交付范围 | 核心验收指标 |
| :--- | :--- | :--- |
| **Phase 1：Rust 核心底座 + 核心 Adapters + 迁移器** | 建立 Cargo Workspace；实现 `huma-core`（UUIDv7、HLC、SQLite WAL+FTS5、FastCDC+Zstd CAS、Fork-First 多 Head、分层 DLP、`HUMAENC2`、v1 无 `git` 迁移器、`export_git`）；实现 `huma-adapters` Tier 1 核心 10 款 + 通用 JSONL/SQLite 声明式驱动框架 | 10 万 Session 本地列表 `< 10ms`；双 PC 并发续写/跨 Agent 接力/中文标题零冲突零覆盖；v1 仓库 100% 无损导入验证通过 |
| **Phase 1.5：33+ Adapter 全量补齐** | 基于通用声明式驱动补齐剩余 23+ 款长尾 Rust Adapters，以 v1 TS 测试集作为黄金回归用例 | 33+ 款 Agent 探测、摄取、还原 100% 对齐 v1 且零回归 |
| **Phase 2：零服务端高并发同步（Mode A）** | 实现 `huma-storage` 纯 Rust 原生客户端（S3/R2/OSS/WebDAV/GDrive REST/Local + 可选 `rclone://`）、Per-Writer WAL（日常纯追加）、按需懒加载、显式 Compact/GC | 10 节点并发高频压测 0 锁冲突、0 数据丢失；长任务 FastCDC 流量降幅 `> 70%` |
| **Phase 3：Desktop 进程内集成与多 Head UI** | `apps/desktop/src-tauri` 直接进程内链接 `huma-core/storage/adapters` 并内置 `tokio` 后台托盘同步服务（彻底删除全部旧 CLI 与 detached daemon 代码）；React 前端升级 **Session 多 Head 族谱树**、显式 Synthesize、懒加载进度、DLP 提示与迁移/GC 面板 | Desktop 首屏 `< 20ms`；零 Bun/Node/CLI 运行时依赖；多 Head 可视化切换与任意 Harness 并存还原 |
| **Phase 4：企业级平台与 AGI 资产层（Mode B）** | 实现 `crates/huma-server`（Postgres / SQLite、行级 MVCC、预签名直传、RBAC、SSE 实时推送、KMS 集成、全局检索）；支持 PR↔Session 血缘、企业 Web Console 复用 React 组件与轨迹数据集导出 | 1000 并发写入 P99 `< 100ms`；通过 RBAC、KMS 离职撤权与审计链路验证 |

### 7.2 v1 → v2 无损迁移（零 `git` 二进制依赖）
- 本地数据隔离于 `~/.huma/v2/`，云端隔离于 `v2/` 前缀，绝不覆盖旧 `~/.huma/repo/` 与旧 `manifest.json`。
- Desktop 首次启动检测到 `~/.huma/repo/` 时弹出可视化迁移向导（底层调用 `huma_core::migrate::migrate_v1_repo()`），在纯 Rust 中直接扫描 `~/.huma/repo/projects/*/sessions/*` 与 `~/.huma/cache/blobs/`（不依赖 `git` 可执行文件），将存量数据无损导入 `index.db` + FastCDC CAS，校验通过后切换为 v2。
- Desktop 保留「导出为 Git 仓库」功能（`huma_core::export::export_to_git_layout()`），随时可导出人类可读的纯文本结构。
