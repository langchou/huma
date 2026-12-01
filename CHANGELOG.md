# Changelog

All notable changes to `huma` are documented in this file.

## [v0.2.3] - 2026-12-01

<!-- lang:en -->
### What's New

- **Antigravity Desktop and `agy-cli` SQLite WAL `.db` native mirror support**: Captures modern per-conversation `conversations/<id>.db` (+ `-wal`/`-shm`) safely in an isolated temporary snapshot via `VACUUM INTO` (with `wal_checkpoint(TRUNCATE)` fallback) without touching live files, restores cleanly with automatic `.huma-backups/` pre-write backups, WAL-aware `--force` collision protection, and stale `-wal`/`-shm` cleanup, populates `last_user_input_time` for modern `conversation_summaries.db` schemas, keeps full backward compatibility with legacy `.pb` mirrors and bidirectional cross-surface portability (`antigravity` <-> `agy-cli`), and matches already-tracked sessions when a local project directory is renamed.
- **Parallel multi-core compression, upload, and smart content triage**: Indexes uploaded blobs in `manifest.json` (`manifest.blobs`) to eliminate redundant remote existence checks, runs async multi-core gzip (`level: 4`) and scrypt/AES-256-GCM framing with magic-byte raw bypass for incompressible binaries (`HUMACMP1` `0x00`), executes 6-way parallel transfers (`HUMA_SYNC_CONCURRENCY`), filters non-essential cache/media/oversized artifacts (`HUMA_MAX_ARTIFACT_BYTES`, `HUMA_SYNC_FULL_TRANSCRIPT`), and fast-skips provably unchanged live sessions.
- **Idle-aware incremental daemon and native macOS Menu Bar (`huma bar`)**: Upgraded `huma daemon` to a two-phase idle-aware workflow combining real-time `fs.watch` local snapshots with macOS `HIDIdleTime` / harness-quiet deferred cloud uploads (`--idle-seconds`), live control commands (`pause`, `resume`, `sync-now`), macOS LaunchAgent login autostart (`huma daemon autostart`), and a native Swift/AppKit macOS Menu Bar companion (`huma bar start` / `huma daemon start --menubar`).
- **Short version flag (`huma -v`)**: Added `-v` alongside `-V` and `--version` at the root CLI while preserving `huma update --version <tag>`.
<!-- /lang:en -->

---

<!-- lang:zh-CN -->
### 更新内容

- **Antigravity Desktop 与 `agy-cli` 原生 SQLite WAL（`.db`）镜像支持**：优先捕获新版单会话 `conversations/<id>.db`（含 `-wal`/`-shm`），在隔离临时目录通过 `VACUUM INTO`（及 `wal_checkpoint(TRUNCATE)` 回退）安全压缩而不触碰活跃源库；写回时自动执行 `.huma-backups/` 备份、WAL 感知的 `--force` 冲突检查与过期 `-wal`/`-shm` 清理，补全真实 `conversation_summaries.db` 所需的 `last_user_input_time` 字段，完全兼容旧版 `.pb` 镜像与 `antigravity` / `agy-cli` 双向跨端互迁，并支持本地项目目录重命名后复用既有追踪会话。
- **多核并行压缩上传与智能内容分拣**：在 `manifest.json` 中建立 `manifest.blobs` 索引以彻底消除重复的远端存在性探测，引入异步多核 gzip（`level: 4`）与 scrypt/AES-256-GCM 帧编码（对 PNG/JPEG/ZIP/MP4 等不可压缩二进制按魔数直通 `HUMACMP1` `0x00` 零膨胀），支持默认 6 路并发传输（`HUMA_SYNC_CONCURRENCY`），内置产物分拣过滤冗余缓存/大媒体/超大文件（`HUMA_MAX_ARTIFACT_BYTES`、`HUMA_SYNC_FULL_TRANSCRIPT`），并对确认未变更的实时会话执行快速跳过。
- **空闲感知增量守护进程与原生 macOS 菜单栏（`huma bar`）**：升级 `huma daemon` 为双阶段空闲感知架构，结合 `fs.watch` 实时本地快照与 macOS `HIDIdleTime` / 静默期延迟云端上传（`--idle-seconds`），新增热控制命令（`pause`、`resume`、`sync-now`）、macOS LaunchAgent 开机自启动（`huma daemon autostart`），以及原生 Swift/AppKit 菜单栏常驻应用（`huma bar start` / `huma daemon start --menubar`）。
- **新增短版本参数（`huma -v`）**：根命令同时支持 `-v`、`-V` 与 `--version`，并完整兼容 `huma update --version <tag>`。
<!-- /lang:zh-CN -->

## [v0.2.2] - 2026-12-01

<!-- lang:en -->
### What's New

- **Built-in self-updater (`huma update` / `huma upgrade`)**: Check for updates (`--check`), install a specific release (`--version <tag>`), run checksum verification without modifying files (`--dry-run`), or force reinstall (`--force`). Verifies SHA-256 against `checksums.txt`, performs atomic same-directory binary replacement, and automatically handles standalone binaries, npm/Bun global installs, and source checkouts.
- **In-CLI release notes and 24-hour update reminder**: Displays localized release notes directly during `huma update` and shows a non-intrusive cached 24-hour update notice with top changelog highlights on `stderr` (automatically suppressed for `--json`, `CI`, non-TTY, and `HUMA_NO_UPDATE_CHECK=1`).
- **CLI internationalization (`en` and `zh-CN`)**: Zero-dependency bilingual CLI support resolved via `--lang <en|zh-CN>`, `HUMA_LANG`, persisted `huma lang` / `huma config lang` (`config.language`), and system locale detection, covering command output, update notices, and localized release notes.
- **Automated bilingual GitHub Release notes**: Added `CHANGELOG.md` and release-workflow note extraction so every GitHub Release automatically publishes English and Simplified Chinese release notes.
<!-- /lang:en -->

---

<!-- lang:zh-CN -->
### 更新内容

- **内置自更新命令（`huma update` / `huma upgrade`）**：支持检查更新（`--check`）、安装指定版本（`--version <tag>`）、仅校验不替换（`--dry-run`）与强制重装（`--force`）；严格校验 `checksums.txt` 的 SHA-256 哈希，采用同目录原子替换，并自动适配独立二进制、npm/Bun 全局安装与源码运行环境。
- **CLI 更新说明展示与 24 小时非侵入更新提醒**：执行 `huma update` 时直接呈现当前语言的更新说明；日常命令基于 24 小时本地缓存向 `stderr` 输出简洁的新版本提醒与核心变更摘要（在 `--json`、`CI`、非 TTY 及 `HUMA_NO_UPDATE_CHECK=1` 环境下自动静默）。
- **CLI 国际化支持（`en` 与 `zh-CN`）**：零依赖中英文界面，支持 `huma lang` / `huma config lang` 持久化设置，并按 `--lang <en|zh-CN>`、`HUMA_LANG`、`config.language` 与系统区域优先级解析，覆盖主要命令输出、更新提醒与双语更新说明。
- **自动化双语 Release Notes**：新增 `CHANGELOG.md` 与发版提取脚本，每次 GitHub Release 自动携带中英文更新说明，供 `huma update` 直接读取展示。
<!-- /lang:zh-CN -->

## [v0.2.1] - 2026-12-01

<!-- lang:en -->
### What's New

- **Zero-server architecture cleanup**: Removed the Huma Host server stack (Cloudflare Worker host, Docker deployment, and server endpoints) in favor of zero-server Cloudflare R2 browser OAuth (`huma mount cloudflare`) and bring-your-own storage backends.
- **Built-in lossless compression and client-side E2E encryption**: Added automatic gzip framing (`HUMACMP1`) and optional `AES-256-GCM` encryption (`HUMAENC1` with `scrypt` key derivation and key verification) via `--passphrase`, `HUMA_PASSPHRASE`, or `HUMA_ENCRYPTION_KEY`, with full backward compatibility for existing uncompressed objects.
- **Six new bidirectional harness adapters**: Added native ingestion and resumable writeback for Antigravity CLI (`agy-cli`), Kimi CLI (`kimi`), ZCode (`zcode`), Pi Coding Agent (`pi`), Pi Desktop (`pi-desktop`), and WorkBuddy (`workbuddy`), expanding native bidirectional support to 9 AI coding harnesses.
- **Security and reliability fixes**: Hardened session ID sanitization against shell injection in writeback launch hints and added SQLite backup safety before writeback.
<!-- /lang:en -->

---

<!-- lang:zh-CN -->
### 更新内容

- **零服务端架构精简**：全面移除 Huma Host 服务端栈（Cloudflare Worker、Docker 与托管接口），聚焦零服务端 Cloudflare R2 浏览器 OAuth 挂载（`huma mount cloudflare`）与自有存储后端。
- **内置无损压缩与客户端端到端加密**：新增默认 gzip 无损帧压缩（`HUMACMP1`）及可选 `AES-256-GCM` 端到端加密（`HUMAENC1`，`scrypt` 密钥派生与密钥指纹校验），支持 `--passphrase`、`HUMA_PASSPHRASE` 和 `HUMA_ENCRYPTION_KEY`，完全向后兼容历史未压缩对象。
- **新增 6 款双向 AI Harness 适配器**：原生支持 Antigravity CLI（`agy-cli`）、Kimi CLI（`kimi`）、ZCode（`zcode`）、Pi Coding Agent（`pi`）、Pi Desktop（`pi-desktop`）和 WorkBuddy（`workbuddy`）的双向摄取与原生可回翻写回，累计支持 9 款主流 AI 编程工具。
- **安全与稳定性加固**：加固写回启动提示中的会话 ID 净化以防止 Shell 注入，并完善 SQLite 写回前自动备份机制。
<!-- /lang:zh-CN -->

## [v0.2.0] - 2026-12-01

<!-- lang:en -->
### What's New

- **Renamed to `huma`**: Rebranded the CLI and npm package (`huma-git`) with isolated `~/.huma/` storage.
- **Zero-server Cloudflare R2 browser OAuth mount**: Added `huma mount cloudflare` to authenticate via browser OAuth, provision or reuse an R2 bucket, bind `cf-r2://`, and auto-pull existing sessions on new machines.
- **Claude Code, Codex CLI, and Antigravity enhancements**: Added native bidirectional adapters for Claude Code (`claude-code`) and Codex CLI (`codex`), experimental Antigravity Desktop native `.pb` + SQLite mirror restore (`--mode native`), and `huma setup antigravity` skill installation.
<!-- /lang:en -->

---

<!-- lang:zh-CN -->
### 更新内容

- **项目更名为 `huma`**：启用 `huma` 命令与 `huma-git` npm 包名，并将本地隔离目录统一迁移至 `~/.huma/`。
- **零服务端 Cloudflare R2 浏览器一键挂载**：新增 `huma mount cloudflare`，通过浏览器 OAuth 登录授权自动创建或复用 R2 存储桶，绑定 `cf-r2://` 并在新设备自动拉取历史会话。
- **Claude Code、Codex CLI 与 Antigravity 增强**：新增 Claude Code（`claude-code`）与 Codex CLI（`codex`）双向原生适配器、Antigravity Desktop 实验性 `.pb` + SQLite 镜像恢复（`--mode native`）及 `huma setup antigravity` Skill 安装命令。
<!-- /lang:zh-CN -->

## [v0.1.1] - 2026-12-01

<!-- lang:en -->
### What's New

- **Single-command second-device onboarding**: Added the `clone` command and automatic remote history adoption so new machines can join an existing session repository in one step.
<!-- /lang:en -->

---

<!-- lang:zh-CN -->
### 更新内容

- **第二台设备一键接入**：新增 `clone` 命令与远端历史自动接管能力，新电脑只需一条命令即可同步既有会话仓库。
<!-- /lang:zh-CN -->

## [v0.1.0] - 2026-12-01

<!-- lang:en -->
### What's New

- **Core Git-native session IR engine and CLI**: Canonical session IR (Zod), cross-machine Git project fingerprinting, isolated session repository, semantic diff, checkpoints, branches, log, and Antigravity adapter.
- **Multi-backend storage and background daemon**: Native Git, zero-dependency WebDAV (`ETag` CAS), native S3/R2 (`Bun.S3Client`), and `rclone://` backends with content-addressed large-file blob storage and auto-sync daemon.
- **Packaging and release distribution**: Cross-compiled standalone binaries (`darwin-arm64`, `darwin-x64`, `linux-x64`, `linux-arm64`), `install.sh` installer with SHA-256 verification, and npm distribution.
<!-- /lang:en -->

---

<!-- lang:zh-CN -->
### 更新内容

- **Git 原生会话 IR 引擎与 CLI**：内置规范会话中间表示（Zod）、跨机器 Git 项目指纹、独立会话仓库、语义 Diff、里程碑、分支、日志及 Antigravity 适配器。
- **多存储后端与后台守护进程**：支持原生 Git、零依赖 WebDAV（`ETag` 原子锁）、原生 S3/R2（`Bun.S3Client`）和 `rclone://` 存储后端，内置内容寻址大文件 Blob 存储与后台自动同步守护进程。
- **跨平台分发与安装**：支持四平台独立单文件二进制交叉编译（`darwin-arm64`、`darwin-x64`、`linux-x64`、`linux-arm64`）、带 SHA-256 校验的 `install.sh` 一键安装脚本及 npm 包发布。
<!-- /lang:zh-CN -->
