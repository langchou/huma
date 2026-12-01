#!/usr/bin/env bun
import pc from "picocolors";
import {
  normalizeLocale,
  readConfigLanguage,
  resolveLocale,
  setLocale,
  t,
} from "./i18n.ts";
import { createProgram } from "./program.ts";

export * from "./i18n.ts";
export { createProgram } from "./program.ts";

function extractCliPreParseLocaleHints(argv: string[]): { lang?: string; home?: string } {
  const args = argv.slice(2);
  let lang: string | undefined;
  let home: string | undefined;

  for (let i = 0; i < args.length; i += 1) {
    const arg = args[i]!;
    if (arg === "--") {
      break;
    }
    if (arg === "--lang" && i + 1 < args.length) {
      lang = args[i + 1];
      i += 1;
      continue;
    }
    if (arg.startsWith("--lang=")) {
      lang = arg.slice("--lang=".length);
      continue;
    }
    if (arg === "--home" && i + 1 < args.length) {
      home = args[i + 1];
      i += 1;
      continue;
    }
    if (arg.startsWith("--home=")) {
      home = arg.slice("--home=".length);
    }
  }

  return { lang, home };
}

export async function runCli(argv: string[] = process.argv): Promise<void> {
  const hints = extractCliPreParseLocaleHints(argv);
  const configLang = readConfigLanguage(hints.home);
  const validFlag = hints.lang !== undefined ? normalizeLocale(hints.lang) : null;
  setLocale(resolveLocale({ flag: validFlag, configLang }));

  const program = createProgram();
  try {
    await program.parseAsync(argv);
  } catch (error: unknown) {
    const message = error instanceof Error ? error.message : String(error);
    console.error(`${pc.red(t("common.errorPrefix"))} ${message}`);
    process.exit(1);
  }
}

if (import.meta.main) {
  await runCli(process.argv);
}
