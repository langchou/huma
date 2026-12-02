<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="./assets/logo.png">
  <img alt="huma logo" src="./assets/logo.png" width="96">
</picture>

# `huma`

**面向多端 AI Coding Session 的 Git 原生、零服务端版本控制工具。**

像用 Git 管理代码一样跨设备管理你的 AI 编程会话：浏览器一键挂载云存储、多电脑自动克隆、分支与里程碑、语义对比、跨工具原生续聊——零服务端维护成本、零污染业务代码仓库。

[![CI](https://github.com/langchou/huma/actions/workflows/ci.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/ci.yml)
[![Release](https://github.com/langchou/huma/actions/workflows/release.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)

[English](./README.md) · **简体中文**

[快速安装](#快速安装) · [浏览器一键挂载 R2](#零服务端一键挂载-cloudflare-r2) · [支持的 AI Harness](#支持的-ai-harness) · [第二台电脑一键接入](#第二台电脑一键克隆接入) · [自由选择存储后端](#自由选择存储后端) · [使用指南](#使用指南) · [架构设计](#架构设计)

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

---

## 为什么做 `huma`？

AI 辅助开发过程中沉淀了最宝贵的工程上下文（架构取舍、排错轨迹、计划文档与产物），但今天它们被困在各台电脑的本地孤岛里：

| 痛点 | `huma` 的解法 |
| :--- | :--- |
| **多台电脑同步会话还要自己搭服务或抄一堆密钥太折腾** | `huma mount cloudflare` 自动弹开浏览器完成 Cloudflare OAuth（`wrangler login`），零服务端、零手动 API Key，自动创建/复用 R2 存储桶并在新电脑自动克隆全部会话。 |
| **不想污染公司或开源项目的业务代码仓库** | 业务目录零侵入。自动通过 **Git Root Commit + 标准化 Remote URL 指纹** 将会话归档到隔离的 `~/.huma/repo/` 真 Git 仓库。 |
| **两台电脑离线并行开发容易覆盖或产生冲突** | 每轮对话拆为独立文件（`0001_<device>_<hash>.json`）；`huma pull` / `huma sync` / `huma daemon` 内置客户端无损结构化三方自动合并（零冲突标记）、自动合拢远端 `device/*` 分支并写入结构化 `MergeRecord`，绝不强推覆盖另一台设备的工作。 |
| **不想被单一云厂商或网盘锁定** | 随时用 `huma remote set-url` 热切换至 **Cloudflare R2（浏览器直连）**、**原生 Git**、**原生 WebDAV**（坚果云/Nextcloud/群晖 NAS/Alist）、**原生 S3 / R2 / MinIO** 或 **rclone://**（70+ 云盘）。 |
| **想把历史节点带到另一个 AI 工具原生续聊** | `huma checkout <ref>:<session> --to <harness>` 可从任意历史 Commit/Checkpoint 还原原生可回翻会话文件或跨工具便携 `HANDOFF.md`。 |

---

## 快速安装

### 独立二进制一键安装（macOS / Linux — CLI 推荐，无需 Node 或 Bun）

```bash
curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh
```

脚本自动识别系统与架构（`darwin-arm64` / `darwin-x64` / `linux-x64` / `linux-arm64`），下载 GitHub Releases 预编译单文件二进制并校验 SHA-256，安装至 `~/.local/bin/huma`（未命中 Release 时自动回退源码编译）。

### macOS 独立菜单栏应用（`Huma.app`）

前往 [GitHub Releases](https://github.com/langchou/huma/releases/latest) 下载 **`Huma-darwin-arm64.dmg`**（Apple Silicon）或 **`Huma-darwin-x64.dmg`**（Intel）（亦提供 `.zip` 压缩包），打开 `.dmg` 后将 **`Huma.app`** 拖入 `/Applications` 即可使用。

- **零依赖原生 Swift/AppKit 桌面伴侣**：`Huma.app` 内置独立 `huma` CLI 二进制（菜单内支持一键原子安装至 `~/.local/bin/huma`），无需先配置终端环境即可开箱即用。
- **应用内原生一键自更新**：配备独立更新窗口，支持双语更新说明、实时下载进度与速率、后台静默暂存、退出时无感安装、3 天稍后提醒与跳过版本、自动检查/下载与镜像偏好设置、CLI 与守护进程同步交接，以及强制 SHA-256 与 `codesign` 校验。
- **自动拉起同步与开机自启**：启动即自动拉起空闲感知后台守护进程，提供一键挂载 Cloudflare R2（`huma mount cloudflare`）、实时同步状态、最近会话快捷还原以及独立的开机自启管理（`~/Library/LaunchAgents/dev.huma.menubar.plist`）。

<details>
<summary>其他安装方式（Bun / npm / 源码编译）</summary>

```bash
# 通过 Bun 或 npm 全局安装
bun install -g huma-git
npm install -g huma-git

# 自定义安装目录或版本
HUMA_INSTALL_DIR=/usr/local/bin HUMA_VERSION=v0.2.7 \
  curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh

# 从源码编译（需 Bun >= 1.3）
git clone https://github.com/langchou/huma.git
cd huma
bun install
bun run build:binary
install -m 755 dist/huma ~/.local/bin/huma

# 从源码打包独立 macOS Huma.app 与 DMG/ZIP（需 macOS >= 13）
bun run build:macos-app -- --arch=arm64
```

</details>

---

## 零服务端一键挂载 Cloudflare R2

无需部署任何服务端，也不用去控制台手动申请 Access Key —— 直接在终端执行：

```bash
huma mount cloudflare
```

CLI 会自动：
1. 弹开浏览器完成 Cloudflare OAuth 登录授权（`wrangler login`）；
2. 自动创建或复用 R2 存储桶（默认 `huma-storage`，免费额度 10 GB/月）；
3. 自动绑定本机 `origin` 远端（`cf-r2://huma-storage`），并在存储桶已有数据时自动拉取全部历史会话。

<details>
<summary>自定义存储桶名称、前缀或端到端加密（AES-256-GCM）</summary>

```bash
huma mount cloudflare \
  --bucket my-huma-storage \
  --prefix work \
  --remote origin \
  --passphrase "your-secret-passphrase"
```

</details>

---

## 第二台电脑一键克隆接入

在新电脑或办公电脑上，只需两步：

```bash
# 1. 安装 huma
curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh

# 2. 浏览器点一下授权 Cloudflare R2，自动拉取全部会话
huma mount cloudflare

# 3. 查看会话、一键续聊、开启后台自动同步
huma list --all
huma checkout <session-slug>
huma daemon start
```

> **使用原生 Git / WebDAV / S3 / rclone？** 在新电脑直接克隆存储地址即可：
> ```bash
> huma clone git@github.com:you/my-ai-sessions.git
> # 或：huma clone webdavs://dav.jianguoyun.com/dav/huma --username your@email.com --password your-app-password
> ```

---

## 自由选择存储后端

所有存储后端均为零服务端架构，直接基于 Git Bundle + 内容寻址大文件 Blob 同步；随时通过 `huma remote set-url origin <url>` 无缝切换。凭据严格保存在本机 `~/.huma/credentials.json`（权限 `0600`），绝不入库。

- **多核并行无损压缩与智能内容分拣**：上传前对 Git Bundle 与大文件 Blob（`>1 MiB`，如 `.db` / `.pb` 状态镜像或长 JSON 日志）使用多核异步 gzip（`HUMACMP1` level 4，对 PNG/JPEG/ZIP/MP4 等已压缩二进制按魔数直通 `0x00` 零膨胀），通过 `manifest.blobs` 索引消除重复远端探测，默认 6 路并行传输（`HUMA_SYNC_CONCURRENCY`）；内置内容分拣保留核心状态镜像，自动跳过缓存/构建垃圾目录、大体积音视频与压缩包、超过 `10 MiB` 的非核心产物（`HUMA_MAX_ARTIFACT_BYTES`）及超过 `512 KiB` 的冗余 `transcript_full.jsonl`（可通过 `HUMA_SYNC_FULL_TRANSCRIPT=1` 开启保留）。
- **可选客户端端到端加密（`AES-256-GCM`）**：在 `mount`、`clone`、`remote add/set-url` 或单次 `push`/`pull`/`sync` 时传入 `--passphrase <secret>`（或设置环境变量 `HUMA_PASSPHRASE` / `HUMA_ENCRYPTION_KEY`），即可在本机完成 `scrypt` 密钥派生与 `HUMAENC1` 认证加密后再上传云端。

| 后端 | URL 格式 | 外部依赖 | 特性与并发控制 |
| :--- | :--- | :--- | :--- |
| **Cloudflare R2（浏览器 OAuth 直连，零 Server）** | `cf-r2://huma-storage` | `wrangler`（`huma mount cloudflare` 自动调用） | **浏览器点一下授权即挂载**，零密钥、零服务端，新电脑自动拉取全部会话 |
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

## 支持的 AI Harness

`huma` 原生支持 9 款主流 AI 编程工具的双向增量摄取与原生可回翻会话写回（内置 SQLite 写入前自动备份 `.huma-backups/`、`--force` 覆盖保护以及跨工具便携 `HANDOFF.md` 兜底），并支持 Gemini CLI 自动探测：

| AI 工具 | `--harness` / `--to` 标识 | 本机存储目录 | 原生写回与续聊（`huma checkout --to <id>`） |
| :--- | :--- | :--- | :--- |
| **Antigravity Desktop** | `antigravity` | `~/.gemini/antigravity/` | `ConversationService` 侧边栏直通恢复（`huma setup antigravity`）或 `--mode native` `.db` / `.pb` + SQLite 镜像 |
| **Antigravity CLI** | `agy-cli` | `~/.gemini/antigravity-cli/` | 独立隔离 CLI `.db` / `.pb` + `brain/` + SQLite 镜像写回（`agy --resume <id>`，与 Desktop 双向互迁） |
| **Claude Code** | `claude-code` | `~/.claude/projects/` | 原生项目 JSONL 写回（`claude --resume <id>` 直接往回翻） |
| **Codex CLI** | `codex` | `~/.codex/sessions/` | 原生 rollout JSONL 写回（`codex resume <id>` 直接往回翻） |
| **Kimi CLI** | `kimi` | `~/.kimi/sessions/` | 原生 `context.jsonl` + `wire.jsonl` + `state.json` 写回（`kimi --work-dir <cwd> --session <id>`） |
| **ZCode** | `zcode` | `~/.zcode/cli/db/db.sqlite` | 事务级 SQLite `session`/`message`/`part` + v2 索引同步（`zcode --resume <id>`） |
| **Pi Coding Agent** | `pi` | `~/.pi/agent/sessions/` | 原生 v3 树状 JSONL 会话写回（`pi --session <path>`） |
| **Pi Desktop** | `pi-desktop` | `~/.pi-desktop/pi.sqlite` | 原生 `sessions/<id>.jsonl` + `pi.sqlite` 项目/会话/轮次同步 |
| **WorkBuddy** | `workbuddy` | `~/.workbuddy/` | 原生 `projects/<cwd>/<id>.jsonl` + `workbuddy.db` 工作区与会话写回 |
| **Gemini CLI** | `gemini-cli` | `~/.gemini/` | 自动探测 + 便携 `HANDOFF.md` 一键续聊（`gemini -i ...`） |

---

## AI Agent Quick Start

直接把下面这段 Prompt 发给 **Antigravity**、**Claude Code**、**Codex CLI**、**Kimi CLI**、**ZCode**、**Pi** 或 **WorkBuddy**，让 AI 自动帮你安装并接入：

```text
请帮我安装并配置 huma（零服务端 Git-Native AI Coding Session 版本控制工具）：
1. 执行 `curl -fsSL https://raw.githubusercontent.com/langchou/huma/main/install.sh | sh` 安装 `huma` CLI。
2. 执行 `huma --version` 确认安装成功（如提示未找到命令，将 ~/.local/bin 加入 PATH）。
3. 执行 `huma init` 初始化 ~/.huma/ 并探测本机已安装的 AI Harness。
4. 执行 `huma status` 与 `huma list --all` 向我展示当前项目指纹和已有会话。
5. 询问我是想通过浏览器一键挂载 Cloudflare R2（`huma mount cloudflare`），还是直接连接 Git / WebDAV / R2 / S3 / rclone，然后协助我完成首次 `huma sync` 并询问是否开启 `huma daemon start`。
```

---

## 使用指南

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

# 手动双向同步（自动三方合并冲突并合拢远端 device/* 分支）或开启空闲感知后台守护进程
huma sync                           # 摄取 → 提交 → pull 自动三方合并 → 并行 push
huma sync --no-auto-merge           # 仅严格快进拉取；分叉时自动备份至 device/<id>/<branch>
huma daemon start --idle-seconds 60 # 双阶段 fs.watch 本地快照 + 空闲静默期自动云端上传
huma daemon pause                   # 暂停自动同步（不停止后台进程）
huma daemon resume                  # 恢复自动同步
huma daemon sync-now                # 跳过空闲等待，立即触发本地摄取与云端同步
huma daemon autostart install       # 安装 macOS LaunchAgent 守护进程开机自启动
huma daemon status
huma daemon stop
```

> 在 macOS 上，你也可以直接运行 `/Applications/Huma.app` 使用独立原生菜单栏应用（内置 CLI、自动拉起守护进程与独立开机自启开关）。

### 分支、合并、里程碑、语义 Diff 与历史还原续聊

```bash
# 创建命名里程碑（生成 checkpoint/<name> 注释标签）
huma checkpoint v1-spec -m "接口契约定稿"

# 基于里程碑开实验分支并切换
huma branch exp/graphql v1-spec -c

# 无损结构化三方合并（pull / sync / daemon 默认也会自动执行）
huma merge exp/graphql                       # 合并其他分支、远端追踪分支、提交或里程碑
huma merge device/laptop-b/main --dry-run    # 演练预览结构化冲突解析结果，不修改仓库
huma merge origin/main -m "合并多端会话历史"

# 语义级对比 Turn / Artifact / Metadata / context.md 差异
huma diff main exp/graphql
huma diff main exp/graphql --raw

# 查看分支树与里程碑历史
huma log --graph --all

# 还原当前或历史 Checkpoint 会话到任意 AI Harness（支持原生可回翻历史记录）
huma checkout my-session-slug --to claude-code   # 原生写回 ~/.claude/projects/ JSONL（claude --resume 直接往回翻）
huma checkout my-session-slug --to codex         # 原生写回 ~/.codex/sessions/ rollout（codex resume 直接往回翻）
huma checkout my-session-slug --to agy-cli       # 原生写回 ~/.gemini/antigravity-cli/（agy --resume）
huma checkout my-session-slug --to kimi          # 原生写回 ~/.kimi/sessions/（kimi --session）
huma checkout my-session-slug --to zcode         # 原生写回 ~/.zcode/ SQLite（zcode --resume）
huma checkout my-session-slug --to pi            # 原生写回 ~/.pi/agent/sessions/ v3 树状 JSONL
huma checkout my-session-slug --to pi-desktop    # 原生写回 ~/.pi-desktop/ JSONL + SQLite
huma checkout my-session-slug --to workbuddy     # 原生写回 ~/.workbuddy/ JSONL + SQLite
huma checkout my-session-slug --mode native      # Antigravity Desktop `.db` / `.pb` + SQLite 镜像恢复（自动清理过期 WAL 并备份）
huma checkout v1-spec:my-session-slug --handoff-only
```

### 自更新、更新说明与多语言切换

```bash
# 检查新版本并直接查看当前语言的更新内容（不安装）
huma update --check

# 一键原地升级（强制校验 SHA256SUMS 的 SHA-256 哈希并原子替换）
huma -v                        # 查看当前版本（同时支持 -V 与 --version）
huma update
huma update --version v0.2.7   # 查看或安装指定发布版本
huma update --dry-run          # 仅下载并校验 SHA-256，不替换本地文件
huma update --force            # 已是最新版本时强制重新安装

# 切换 CLI 显示语言（en / zh-CN）
huma --lang zh-CN status       # 单次命令指定语言
HUMA_LANG=zh-CN huma list      # 通过环境变量指定语言
huma lang zh-CN                # 持久化保存语言偏好至 ~/.huma/config.json
huma lang auto                 # 恢复跟随系统区域自动检测
```

`huma update` 优先拉取免 API 限流的 `latest.json` 发布清单（无缝回退 GitHub Releases API），自动通过 `scutil --proxy` 发现 macOS 系统代理（支持 HTTP、HTTPS 及基于 `curl` 回退的 SOCKS5 代理），支持 HTTP `Range` 断点续传与实时下载进度显示，并可通过 `~/.huma/config.json`（`update.mirror`、`update.proxy`）或环境变量 `HUMA_UPDATE_MIRROR` / `HUMA_UPDATE_PROXY` 配置下载镜像与代理（同时始终直连 GitHub 获取 `latest.json` 与 `SHA256SUMS` 以保证校验安全）。日常交互式命令还会读取 24 小时本地缓存（`~/.huma/update-check.json`），在检测到新版本时向 `stderr` 输出简洁的新版本提醒与核心变更摘要；设置 `HUMA_NO_UPDATE_CHECK=1` 可关闭提醒（在 `--json`、`CI` 及非 TTY 环境下自动静默）。

<details>
<summary>完整命令速查表</summary>

| 命令 | 说明 |
| :--- | :--- |
| `huma mount cloudflare [--bucket <name>] [--passphrase <secret>]` | **零 Server**：弹开浏览器 Cloudflare OAuth 一键挂载 R2（支持端到端加密）并自动拉取已有会话 |
| `huma clone [url] [--passphrase <secret>]` | 新电脑初始化 `~/.huma/` 并从存储远端拉取云端会话 |
| `huma logout [remote]` | 清除指定远端保存的本机凭据与加密口令 |
| `huma init` | 初始化 `~/.huma/` 并自动探测本机 AI Harness |
| `huma status [--all] [--no-live]` | 查看项目指纹、待提交更改与实时 Harness 增量 |
| `huma list [--all \| --project <fp>]` | 按项目聚合列出已追踪与实时会话 |
| `huma commit [-m "..."] [--all \| --conversation <id>] [--force-reingest]` | 增量摄取实时会话并提交快照（内置智能分拣，支持 `--include-full-transcript` / `--include-large-artifacts`） |
| `huma checkpoint [name] [-m "..."]` | 打命名里程碑并创建 `checkpoint/<name>` 标签 |
| `huma branch [name] [fromRef] [-c \| -s \| -d]` | 列举、创建、切换或删除会话分支 |
| `huma merge <ref> [-m "..."] [--dry-run]` | 对分支、远端追踪分支、提交或里程碑执行无损结构化三方合并（零冲突标记） |
| `huma diff [refA] [refB] [--raw] [--project]` | 语义对比 Project / Session / Turns / Artifacts / `context.md` |
| `huma log [--graph] [--all] [--project] [--oneline]` | 查看提交历史与里程碑 |
| `huma setup antigravity` | 安装内置 Antigravity Skill（`~/.gemini/config/skills/huma/`），在 Antigravity 内一句话直接把会话恢复到左侧栏 |
| `huma checkout <target> [--to <harness>] [--mode native] [--exec]` | 还原会话（`.db`/`.pb` 镜像、原生 Harness 写回或便携交接）或切换分支 |
| `huma remote [list \| add \| set-url \| remove \| verify]` | 管理与热切换 Cloudflare R2 / Git / WebDAV / S3 / R2 / rclone 后端（支持 `--passphrase`） |
| `huma push / pull / sync [--no-auto-merge] [--passphrase <secret>]` | 并行推送、拉取或双向同步（内置多核压缩、可选端到端加密、自动三方合并与 `device/*` 分支自动合拢） |
| `huma daemon [start \| stop \| status \| tick \| pause \| resume \| sync-now \| autostart]` | 管理空闲感知增量后台守护进程、热控制与 macOS LaunchAgent 开机自启 |
| `huma update [--check \| --version <tag> \| --dry-run \| --force]` | 自更新 `huma`（别名 `upgrade`），强制 SHA-256 校验并展示双语更新说明 |
| `huma lang [en \| zh-CN \| auto]` | 查看或保存 CLI 显示语言（别名 `huma config lang`） |

所有命令均支持 `-v` / `-V` / `--version`、`--lang <en|zh-CN>`（或 `HUMA_LANG`）、`--json`、`--home <dir>`（或 `HUMA_HOME`）和 `--cwd <dir>`。同步与分拣调优环境变量：`HUMA_SYNC_CONCURRENCY`（默认 `6`）、`HUMA_MAX_ARTIFACT_BYTES`（默认 `10485760`）以及 `HUMA_SYNC_FULL_TRANSCRIPT=1`。

</details>

---

## 架构设计

```mermaid
flowchart LR
    H["AI Harnesses\n(Antigravity · agy-cli · Claude Code · Codex · Kimi · ZCode · Pi · Pi Desktop · WorkBuddy)"] --> A["@huma/adapters\n双向转录与原生状态适配器"]
    A --> C["@huma/core\nCanonical IR (Zod) · 项目指纹 · Git 引擎 · 语义 Diff"]
    C --> R["~/.huma/repo/\n独立托管 Git 仓库"]
    R --> S["@huma/storage\nCloudflare R2 OAuth · 原生 Git · WebDAV · S3/R2 · rclone · 端到端加密"]
    S --> B["零服务端云存储\nR2 存储桶 · Git 远端 · WebDAV · S3 · rclone"]
    D["huma daemon\nfs.watch + 定时轮询"] -. 自动快照与同步 .-> A
    D -.-> S
    C --> O["huma checkout\n原生写回 / ConversationService / 便携 HANDOFF.md"]
```

<details>
<summary><code>~/.huma/</code> 目录布局</summary>

```text
~/.huma/
├── config.json                  # 设备 ID、默认分支、Remote 配置（不含密钥）
├── credentials.json             # 本机隔离存储凭据（权限 0600，绝不入库）
├── device-paths.json            # 本机绝对路径 ↔ 项目指纹映射（跨设备隔离）
├── daemon.pid / daemon.log      # 后台守护进程 PID、状态与日志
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

完整技术设计详见 [DESIGN.md](./DESIGN.md)。

---

## 开发与贡献

```bash
git clone https://github.com/langchou/huma.git
cd huma
bun install
bun run typecheck    # 全仓 TypeScript 严格检查
bun test             # 完整隔离单元测试与集成测试
bun run build:binary             # 编译当前平台单文件二进制 (dist/huma)
bun run build:macos-app -- --arch=arm64 # 打包独立 macOS Huma.app 与 DMG/ZIP
bun run build:npm                # 生成可发布的 huma-git npm 包 (dist/npm)
```

欢迎提交 Issue 和 Pull Request！

## 开源协议

[MIT](./LICENSE) © 2026 [langchou](https://github.com/langchou)
