import { existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";

export interface SetupAntigravityResult {
  action: "installed" | "uninstalled" | "not_installed";
  skillPath: string;
  harnessHome: string;
}

export function getAntigravitySkillPath(harnessHome?: string): string {
  const baseHome =
    harnessHome && harnessHome.trim().length > 0 ? resolve(harnessHome) : homedir();
  return join(baseHome, ".gemini", "config", "skills", "huma", "SKILL.md");
}

export function renderHumaAntigravitySkill(): string {
  return `---
name: huma
description: >-
  Sync, list, inspect, checkpoint, and restore cross-device AI coding sessions
  with the huma CLI. Use when the user asks to pull sessions from another
  computer, list huma sessions, checkout/resume a synced session into the
  Antigravity sidebar, create a huma checkpoint, or sync sessions to Cloudflare
  R2 / Huma Host / WebDAV / Git.
---

# Huma Session Sync & Sidebar Restore Skill

Use the \`huma\` CLI to synchronize AI coding sessions across devices and restore
any historical or cross-machine session **directly into the Antigravity sidebar**
via Antigravity's native \`ConversationService\`.

## Why Run \`huma checkout\` Inside Antigravity?

When you execute \`huma checkout <slug>\` from an Antigravity agent shell, the
environment automatically provides \`ANTIGRAVITY_LS_ADDRESS\` and
\`ANTIGRAVITY_CSRF_TOKEN\`. \`huma\` detects those credentials and calls
\`ConversationService/CreateConversation\`, creating a real \`[huma] <title>\`
conversation directly in the user's Antigravity sidebar with full context and
artifact pointers.

## Workflows

### 1. List & Pull Synced Sessions
\`\`\`bash
huma pull --json          # Pull latest sessions from the configured remote (if any)
huma list --json          # Sessions matching the current project fingerprint
huma list --all --json    # Sessions across all projects
\`\`\`

### 2. Restore a Session Directly Into the Antigravity Sidebar
\`\`\`bash
huma checkout <slug-or-id> --json
\`\`\`

- Inspect the JSON result:
  - \`restore.mode === "conversation-service"\` and \`restore.conversationId\`
    confirms the conversation was created in the Antigravity sidebar.
  - Always present a clickable link to the user using:
    \`[<title>](conversation://<conversationId>)\`
- If the local terminal sandbox blocks loopback HTTP to
  \`ANTIGRAVITY_LS_ADDRESS\`, rerun only the \`huma checkout\` command outside the
  sandbox (or ask the user to approve).
- To restore from a specific milestone or branch, pass \`<ref>:<slug>\` (for
  example: \`huma checkout v1-auth:my-session --json\`).

### 3. Snapshot & Sync Current Machine Sessions
\`\`\`bash
huma sync
\`\`\`
`;
}

export function installAntigravitySkill(harnessHome?: string): SetupAntigravityResult {
  const baseHome =
    harnessHome && harnessHome.trim().length > 0 ? resolve(harnessHome) : homedir();
  const skillPath = getAntigravitySkillPath(baseHome);
  mkdirSync(dirname(skillPath), { recursive: true });
  writeFileSync(skillPath, renderHumaAntigravitySkill(), "utf-8");
  return {
    action: "installed",
    skillPath,
    harnessHome: baseHome,
  };
}

export function uninstallAntigravitySkill(harnessHome?: string): SetupAntigravityResult {
  const baseHome =
    harnessHome && harnessHome.trim().length > 0 ? resolve(harnessHome) : homedir();
  const skillPath = getAntigravitySkillPath(baseHome);
  const skillDir = dirname(skillPath);
  if (!existsSync(skillPath)) {
    return {
      action: "not_installed",
      skillPath,
      harnessHome: baseHome,
    };
  }
  rmSync(skillDir, { recursive: true, force: true });
  return {
    action: "uninstalled",
    skillPath,
    harnessHome: baseHome,
  };
}
