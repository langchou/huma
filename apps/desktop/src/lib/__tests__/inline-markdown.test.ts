import { describe, expect, test } from "bun:test";
import { tokenizeInlineMarkdown } from "../inline-markdown.ts";

describe("tokenizeInlineMarkdown", () => {
  test("parses inline code spans and bold spans cleanly", () => {
    const tokens = tokenizeInlineMarkdown(
      "Updated `latest.json` with **multi-version** `recentReleases` support.",
    );
    expect(tokens).toEqual([
      { kind: "text", text: "Updated " },
      { kind: "code", text: "latest.json" },
      { kind: "text", text: " with " },
      { kind: "strong", text: "multi-version" },
      { kind: "text", text: " " },
      { kind: "code", text: "recentReleases" },
      { kind: "text", text: " support." },
    ]);
  });

  test("preserves XSS payloads as inert literal text tokens (no HTML interpretation)", () => {
    const malicious =
      '<img src=x onerror=alert(1)> `<script>alert("xss")</script>` <a href="javascript:void(0)">link</a>';
    const tokens = tokenizeInlineMarkdown(malicious);

    expect(tokens).toEqual([
      { kind: "text", text: "<img src=x onerror=alert(1)> " },
      { kind: "code", text: '<script>alert("xss")</script>' },
      { kind: "text", text: ' <a href="javascript:void(0)">link</a>' },
    ]);
    // Every emitted token has only a safe kind + literal string payload
    for (const tok of tokens) {
      expect(["text", "code", "strong"]).toContain(tok.kind);
      expect(typeof tok.text).toBe("string");
    }
  });

  test("handles unclosed backticks, empty backticks, and empty strings without hanging", () => {
    expect(tokenizeInlineMarkdown("")).toEqual([]);
    expect(tokenizeInlineMarkdown("unclosed `code here")).toEqual([
      { kind: "text", text: "unclosed `code here" },
    ]);
    expect(tokenizeInlineMarkdown("empty `` ticks")).toEqual([
      { kind: "text", text: "empty `` ticks" },
    ]);
    expect(tokenizeInlineMarkdown("unclosed **bold")).toEqual([
      { kind: "text", text: "unclosed **bold" },
    ]);
  });
});
