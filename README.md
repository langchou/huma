<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="./assets/logo.png">
  <img alt="Huma" src="./assets/logo.png" width="84">
</picture>

# Huma

**Sync and hand off your AI coding sessions across machines and agents.**

[![Release](https://github.com/langchou/huma/actions/workflows/release.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/release.yml)
[![CI](https://github.com/langchou/huma/actions/workflows/ci.yml/badge.svg)](https://github.com/langchou/huma/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![LINUX DO](https://img.shields.io/badge/LINUX_DO-Community-1c1c1e?logo=linux&logoColor=white)](https://linux.do/)

**English** · [简体中文](./README.zh-CN.md)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./docs/screenshots/overview-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="./docs/screenshots/overview-light.png">
  <img alt="Huma Overview" src="./docs/screenshots/overview-dark.png" width="100%" />
</picture>

</div>

---

## Install

```bash
# macOS & Linux
curl -fsSL https://github.com/langchou/huma/releases/latest/download/install-desktop.sh | sh
```

Or download directly from [Releases](https://github.com/langchou/huma/releases/latest): `macOS (.dmg)` · `Windows (.exe)` · `Linux (.AppImage / .deb)`

## Showcase

<table>
  <tr>
    <td width="50%" align="center">
      <img src="./docs/screenshots/agents-mirror.png" alt="Same-Tool Sync & Cross-Agent Mirroring" width="100%" /><br />
      <sub><b>Same-Tool Sync & Cross-Agent Mirroring</b></sub>
    </td>
    <td width="50%" align="center">
      <img src="./docs/screenshots/sessions-restore.png" alt="Full-Text Search & Cross-Agent Restore" width="100%" /><br />
      <sub><b>Full-Text Search & 1-Click Restore / Handoff</b></sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="./docs/screenshots/storage-remotes.png" alt="Bring Your Own Cloud Storage" width="100%" /><br />
      <sub><b>Bring Your Own Cloud · Zero Central Servers</b></sub>
    </td>
    <td width="50%" align="center">
      <img src="./docs/screenshots/menubar-popover.png" alt="Menubar Popover" width="52%" /><br />
      <sub><b>Menubar Popover · Light & Dark Themes</b></sub>
    </td>
  </tr>
</table>

## Features

- **34 AI Coding Agents**: Antigravity, Claude Code, Codex, Cursor, OpenCode, Gemini CLI, Kimi, Pi, and more — with native sync & cross-agent handoff
- **Bring Your Own Storage**: Cloudflare R2, Google Drive, S3 / MinIO, Aliyun OSS, WebDAV / NAS, iCloud / local folder, or any `rclone` remote
- **Local E2EE & Secret Redaction**: Client-side `HUMAENC2` (AES-256-GCM) encryption + pre-upload DLP for API keys, tokens, and private keys
- **Instant Full-Text Search**: Local SQLite FTS5 across all projects, devices, and agents
- **Fast & Native**: Built with Rust and Tauri v2 for macOS, Windows, and Linux

<details>
<summary>Supported Agents & Storage Backends</summary>

- **Cross-Agent Native Mirror (16)**: `claude-code`, `codex`, `cursor`, `opencode`, `gemini-cli`, `kimi`, `zcode`, `pi`, `pi-desktop`, `omp`, `stepcode`, `qoder`, `qoder-cn`, `workbuddy`, `workbuddy-ai`, `codebuddy`
- **Same-Family Binary Mirror (2)**: `antigravity`, `agy-cli`
- **Capture, Search & `HANDOFF.md` (16)**: `claude-desktop`, `cline`, `t3code`, `droid`, `grok`, `dsh`, `hermes`, `devin`, `minimax-code`, `dim`, `liveagent`, `alma`, `openmausbot`, `catpaw`, `raft`, `cindy`
- **Storage Schemes**: `r2://` · `gdrive://` · `s3://` · `oss://` · `webdavs://` · `file://` · `rclone://`

</details>

<details>
<summary>Build from Source & Uninstall</summary>

```bash
# Development (Rust >= 1.82 & Bun >= 1.2)
git clone https://github.com/langchou/huma.git && cd huma
cd apps/desktop && bun install --frozen-lockfile && cd ../..
bun run desktop:dev

# E2E & release bundle
bun run e2e
bun run build:desktop

# Uninstall (keeps ~/.huma/ by default; pass --purge to remove everything)
curl -fsSL https://github.com/langchou/huma/releases/latest/download/uninstall.sh | sh -s -- --yes
```

</details>

---

Thanks to the [LINUX DO](https://linux.do/) community · [MIT](./LICENSE) © 2026 [langchou](https://github.com/langchou)
