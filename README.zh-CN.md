<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="./assets/logo.png">
  <img alt="Huma" src="./assets/logo.png" width="84">
</picture>

# Huma

**跨设备、跨工具同步你的 AI 编程会话。**

[![Release](https://github.com/langchou/huma/actions/workflows/release.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/release.yml)
[![CI](https://github.com/langchou/huma/actions/workflows/ci.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![LINUX DO](https://img.shields.io/badge/LINUX_DO-Community-1c1c1e?logo=linux&logoColor=white)](https://linux.do/)

[English](./README.md) · **简体中文**

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./docs/screenshots/overview-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="./docs/screenshots/overview-light.png">
  <img alt="Huma 桌面端总览" src="./docs/screenshots/overview-dark.png" width="100%" />
</picture>

</div>

---

## 安装

```bash
# macOS & Linux
curl -fsSL https://github.com/langchou/huma/releases/latest/download/install-desktop.sh | sh
```

也可直接从 [Releases](https://github.com/langchou/huma/releases/latest) 下载：`macOS (.dmg)` · `Windows (.exe)` · `Linux (.AppImage / .deb)`

## 功能预览

<table>
  <tr>
    <td width="50%" align="center">
      <img src="./docs/screenshots/agents-mirror.png" alt="同工具同步与跨 Agent 镜像" width="100%" /><br />
      <sub><b>同工具同步 & 跨 Agent 镜像</b></sub>
    </td>
    <td width="50%" align="center">
      <img src="./docs/screenshots/sessions-restore.png" alt="全文检索与一键还原" width="100%" /><br />
      <sub><b>全文检索 & 一键还原 / 跨工具接力</b></sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="./docs/screenshots/storage-remotes.png" alt="自带个人云存储" width="100%" /><br />
      <sub><b>自带 7 种个人云盘 · 零中心服务器</b></sub>
    </td>
    <td width="50%" align="center">
      <img src="./docs/screenshots/menubar-popover.png" alt="菜单栏快捷浮窗" width="52%" /><br />
      <sub><b>菜单栏快捷浮窗 · 深浅主题</b></sub>
    </td>
  </tr>
</table>

## 特性

- **34 款 AI 工具**：Antigravity、Claude Code、Codex、Cursor、OpenCode、Gemini CLI、Kimi、Pi 等，支持同工具同步与跨 Agent 接力
- **自带云盘**：Cloudflare R2、Google Drive、S3 / MinIO、阿里云 OSS、WebDAV / NAS、iCloud / 本地目录、`rclone`
- **端到端加密 & 脱敏**：上传前本地 `HUMAENC2`（AES-256-GCM）加密，自动脱敏 API Key / Token / 私钥
- **秒级全文检索**：内置 SQLite FTS5，跨设备、跨工具即时搜对话
- **原生轻量**：Rust + Tauri v2，支持 macOS / Windows / Linux

<details>
<summary>支持的 AI 工具与存储清单</summary>

- **跨 Agent 原生镜像（16 款）**：`claude-code`、`codex`、`cursor`、`opencode`、`gemini-cli`、`kimi`、`zcode`、`pi`、`pi-desktop`、`omp`、`stepcode`、`qoder`、`qoder-cn`、`workbuddy`、`workbuddy-ai`、`codebuddy`
- **同源原生二进制镜像（2 款）**：`antigravity`、`agy-cli`
- **采集、检索与 `HANDOFF.md` 交接（16 款）**：`claude-desktop`、`cline`、`t3code`、`droid`、`grok`、`dsh`、`hermes`、`devin`、`minimax-code`、`dim`、`liveagent`、`alma`、`openmausbot`、`catpaw`、`raft`、`cindy`
- **存储后端**：`r2://` · `gdrive://` · `s3://` · `oss://` · `webdavs://` · `file://` · `rclone://`

</details>

<details>
<summary>从源码构建 & 卸载</summary>

```bash
# 本地开发（Rust >= 1.82 & Bun >= 1.2）
git clone https://github.com/langchou/huma.git && cd huma
cd apps/desktop && bun install --frozen-lockfile && cd ../..
bun run desktop:dev

# 端到端测试 & 打包
bun run e2e
bun run build:desktop

# 卸载（默认保留 ~/.huma/，追加 --purge 一并删除）
curl -fsSL https://github.com/langchou/huma/releases/latest/download/uninstall.sh | sh -s -- --yes
```

</details>

---

感谢 [LINUX DO](https://linux.do/) 社区支持 · [MIT](./LICENSE) © 2026 [langchou](https://github.com/langchou)
