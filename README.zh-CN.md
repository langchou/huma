<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="./assets/logo.png">
  <img alt="Huma logo" src="./assets/logo.png" width="96">
</picture>

# Huma

**跨设备、跨工具同步、镜像与检索你的 AI 编程会话。**

原生桌面应用（支持 macOS、Windows、Linux），自动采集 **34 款 AI 编程工具** 的对话记录，同步到你自己的云存储，并镜像回本地工具中无缝续聊。

[![CI](https://github.com/langchou/huma/actions/workflows/ci.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/ci.yml)
[![Release](https://github.com/langchou/huma/actions/workflows/release.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![LINUX DO](https://img.shields.io/badge/Community-LINUX_DO-1c1c1e?logo=linux&logoColor=white)](https://linux.do/)

[English](./README.md) · **简体中文**

[核心亮点](#核心亮点) · [安装](#安装) · [支持的 AI 工具](#支持的-ai-工具) · [存储后端](#存储后端) · [安全与隐私](#安全与隐私) · [开发与构建](#开发与构建)

</div>

---

## 核心亮点

- **快速增量与批量同步** — 基于 FastCDC 内容分块去重、Zstd 压缩与 `.hpak` 批量打包传输，节省流量与空间。文本对话在后台增量同步；大体积原生二进制镜像（`.db` / `.pb`）默认在查看或还原时按需拉取（也可按远端切换为全量热备）。
- **按 Agent 自动原生镜像** — 为每个工具独立开启 **自动镜像（Auto-Mirror）**，其他设备同步过来的会话会自动写回本地工具，直接原生恢复继续聊。支持 16 款文本型工具的跨 Agent 镜像，以及 Antigravity 同源原生二进制镜像，内置写入前备份、回环防护与本地编辑防覆盖保护。
- **支持 34 款 AI 编程工具** — 覆盖 Antigravity、Claude Code、Codex、Cursor、Pi、OpenCode、Gemini CLI、Kimi、Cline、T3 Code 等主流工具，同时支持导出便携 `HANDOFF.md` 跨工具接力上下文。
- **本地秒级全文检索** — 内置 SQLite FTS5 索引，跨项目、跨设备、跨工具即时检索中英文会话内容并高亮匹配片段。
- **多设备历史、分叉树与安全合并** — 在多台电脑间并行工作或中途切换 Agent 也不会互相覆盖。通过可视化分叉树查看各设备/工具的分支脉络，支持无损 3-way 合并，或显式将多条分支汇总（Synthesize）为新分支。
- **端到端加密与本地敏感信息过滤** — 可选 `HUMAENC2` 客户端加密（Zstd + AES-256-GCM），数据离开设备前完成加密。上传前自动扫描并本地脱敏 API Key、Token、私钥、数据库连接串等敏感信息。
- **桌面端与菜单栏浮窗** — 基于 Tauri、Rust 与 React 构建，macOS 支持 Liquid Glass 原生毛玻璃材质与深浅色主题同步；内置菜单栏/托盘快捷浮窗、活跃热力图、实时双向同步进度、容量配额监控、`节能 / 均衡 / 快速` 三档策略及应用内自动更新。
- **自带云存储** — 直接同步到你已有的云盘或对象存储：Cloudflare R2、Google Drive、Amazon S3 / MinIO、阿里云 OSS、WebDAV / NAS、本地同步目录，或任意 `rclone` 远端。

---

## 安装

### 一键安装（macOS & Linux）

```bash
curl -fsSL https://github.com/langchou/huma/releases/latest/download/install-desktop.sh | sh
```

脚本会校验 `SHA256SUMS`（macOS 同时校验 `codesign`）、自动清理 macOS 隔离属性，并安装 `Huma.app`（Apple Silicon 与 Intel）或 `Huma.AppImage`（Linux x64）。

### 直接下载

前往 [GitHub Releases](https://github.com/langchou/huma/releases/latest) 获取最新安装包：

- **macOS（Apple Silicon / Intel）**：`Huma-darwin-arm64.dmg` · `Huma-darwin-x64.dmg`
- **Windows（x64）**：`Huma-windows-x64-setup.exe`
- **Linux（x64）**：`Huma-linux-x64.AppImage` · `Huma-linux-x64.deb`

> **macOS 提示**：手动下载临时签名的社区构建时可能触发 Gatekeeper 提示，推荐使用上方 `install-desktop.sh` 完成校验并自动解除隔离。

### 快速上手

1. 打开 **Huma**，在 **Agent** 页面勾选需要追踪的 AI 编程工具。
2. 前往 **上游挂载（Remotes）** 添加云存储目的地（可按需设置端到端加密口令）。
3. 为需要直接续聊的工具开启 **自动镜像**，同步后的会话会自动出现在对应工具中。

<details>
<summary>卸载</summary>

可在 **设置 › 常规 › 危险区域** 中卸载，或运行下方独立脚本。默认保留 `~/.huma/` 下的本地数据与凭据，如需一并清理请追加 `--purge`：

```bash
curl -fsSL https://github.com/langchou/huma/releases/latest/download/uninstall.sh | sh -s -- --yes
```

</details>

---

## 支持的 AI 工具

Huma 支持采集 **34 款 AI 编程工具** 的会话记录（采用只读 SQLite 快照与 JSONL 解析），所有会话均可统一浏览、全文检索或导出为 `HANDOFF.md`；支持原生镜像的工具还可将远端会话直接还原到本地存储。

| 工具家族 | 工具标识 | 原生自动镜像 / 还原能力 |
| :--- | :--- | :--- |
| **Antigravity 与 Gemini** | `antigravity`、`agy-cli`、`gemini-cli` | 同源 `.db` / `.pb` 二进制镜像（`antigravity`、`agy-cli`）；跨 Agent 原生镜像（`gemini-cli`） |
| **Claude 家族** | `claude-code`、`claude-desktop`、`qoder`、`qoder-cn` | 跨 Agent 原生 JSONL 镜像（`claude-code` / `claude --resume`、`qoder`、`qoder-cn`）；`HANDOFF.md`（`claude-desktop`） |
| **Codex** | `codex` | 跨 Agent 原生 JSONL 镜像（`codex resume`） |
| **Cursor 与 OpenCode** | `cursor`、`opencode` | 跨 Agent 原生镜像 |
| **Kimi 与 ZCode** | `kimi`、`zcode` | 跨 Agent 原生镜像 |
| **Pi 家族** | `pi`、`pi-desktop`、`omp`、`stepcode`、`raft`、`cindy` | 跨 Agent 原生镜像（`pi`、`pi-desktop`、`omp`、`stepcode`）；`HANDOFF.md`（`raft`、`cindy`） |
| **WorkBuddy 与 CodeBuddy** | `workbuddy`、`workbuddy-ai`、`codebuddy` | 跨 Agent 原生镜像 |
| **更多工具** | `t3code`、`cline`、`droid`、`grok`、`dsh`、`hermes`、`devin`、`minimax-code`、`dim`、`liveagent`、`alma`、`openmausbot`、`catpaw` | 采集、检索与便携 `HANDOFF.md` 接力 |

---

## 存储后端

Huma 直接同步至你自己的存储空间，采用按设备分区的追加日志与批量打包格式，并在桌面端提供带演练预览（Dry-Run）的 **压缩整理（Compact）** 与 **垃圾回收（GC）** 工具。

| 存储后端 | URL 格式 | 连接方式 | 说明 |
| :--- | :--- | :--- | :--- |
| **Cloudflare R2** | `r2://...` / `s3://...` | 内置 Rust 客户端（S3 SigV4） | 支持免费额度监控 |
| **Google Drive** | `gdrive://...` / `rclone://huma-gdrive/...` | `rclone` OAuth 或内置 REST PKCE | 开箱支持通过本机 `rclone` 一键浏览器授权；配置 Google OAuth Client ID 后也可直连 `gdrive://` |
| **Amazon S3 / MinIO** | `s3://...` | 内置 Rust 客户端（S3 SigV4） | 支持自定义端点与 Path / Virtual-Host 寻址 |
| **阿里云 OSS** | `oss://...` | 内置 Rust 客户端（S3 SigV4） | 直连对象存储与分块去重上传 |
| **WebDAV / NAS** | `webdavs://...` / `webdav://...` | 内置 Rust 客户端（HTTP） | 兼容 Nextcloud、群晖 NAS、坚果云、Alist（支持 Basic / Bearer 认证） |
| **本地同步文件夹** | `file:///path/to/vault` | 内置 Rust 客户端（本地文件系统） | 可配合 iCloud Drive、Dropbox、Syncthing 或挂载的 NAS 使用 |
| **任意 `rclone` 远端** | `rclone://<remote>/<path>` | 本机 `rclone` | 兼容 70+ 云存储服务，支持 `rclone copy` 批量传输 |

> **关于 `rclone`**：Cloudflare R2、S3/MinIO、阿里云 OSS、WebDAV 与本地目录由内置 Rust 客户端直连；未配置自定义 Google OAuth Client ID 时的一键 Google Drive 授权，以及自定义 `rclone://` 远端，依赖本机安装的 `rclone`（自动从 `HUMA_RCLONE_BIN`、`PATH`、`~/.local/bin`、`/opt/homebrew/bin` 与 `/usr/local/bin` 查找）。

每个远端均可独立设置原生镜像拉取策略：默认 `on-demand`（按需懒加载），也可切换为 `eager`（同步时立即拉取全部原生镜像）。

---

## 安全与隐私

- **客户端端到端加密（`HUMAENC2`）**：可选 Zstd + AES-256-GCM 信封加密，支持主口令（Argon2id/scrypt）或 X25519 公钥。所有数据在上传前于本地完成加密，云端无法读取明文。
- **上传前敏感信息过滤（DLP）**：在哈希与上传前自动检测并脱敏常见凭据（云密钥、LLM API Key、SSH/TLS 私钥、JWT、数据库连接串及自定义规则）；二进制镜像扫描支持配置 `AllowWithWarning`、`StripMirror` 或 `BlockSession` 策略。
- **凭据仅留本地与 macOS 隐私保护**：远端凭据与加密密钥仅保存在本地 `~/.huma/credentials.json`（权限 `0600`），绝不上传。Huma 仅读取你主动启用的 Agent 目录，除非你手动选择，否则不会扫描受保护的 macOS 目录（桌面、文稿、下载、iCloud Drive）。

---

## 开发与构建

**环境要求**：Rust stable（`>= 1.82`）与 [Bun](https://bun.sh)（`>= 1.2`）。

**目录结构**：
- `crates/huma-core` — 领域模型、SQLite + FTS5 索引、FastCDC 分块存储、DLP 扫描器与 `HUMAENC2` 加密
- `crates/huma-storage` — 对象存储客户端（S3/R2/OSS、WebDAV、Google Drive、本地 FS、`rclone`）与同步引擎
- `crates/huma-adapters` — 34 款 AI 编程工具适配器
- `apps/desktop` — Tauri v2 后端（`src-tauri/`）与 React 19 前端（`src/`）

```bash
git clone https://github.com/langchou/huma.git
cd huma

# Rust 检查与测试
bun run rust:clippy
bun run rust:test

# 桌面端前端依赖、校验与开发模式
cd apps/desktop && bun install --frozen-lockfile && cd ../..
bun run desktop:typecheck
bun run desktop:test
bun run desktop:dev

# 端到端测试（无头 Chrome UI + Rust 后端）
bun run e2e

# 打包发布安装包
bun run build:desktop
```

欢迎提交 Issue 和 Pull Request。

## 社区与致谢

本项目首发分享于 **[LINUX DO](https://linux.do/)** 社区，感谢并认可 [LINUX DO](https://linux.do/)（真诚、友善、团结、专业）的开源与技术交流氛围。欢迎通过 GitHub Issues 或在 [LINUX DO](https://linux.do/) 社区交流使用体验与改进建议。

## 开源协议

[MIT](./LICENSE) © 2026 [langchou](https://github.com/langchou)
