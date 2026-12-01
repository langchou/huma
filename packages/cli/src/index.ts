#!/usr/bin/env bun
import pc from "picocolors";
import { createProgram } from "./program.ts";

export { createProgram } from "./program.ts";

export async function runCli(argv: string[] = process.argv): Promise<void> {
  const program = createProgram();
  try {
    await program.parseAsync(argv);
  } catch (error: unknown) {
    const message = error instanceof Error ? error.message : String(error);
    console.error(`${pc.red("error:")} ${message}`);
    process.exit(1);
  }
}

if (import.meta.main) {
  await runCli(process.argv);
}
