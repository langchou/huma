import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { RichInlineText } from "../../components/RichInlineText.tsx";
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

  test("renders nested inline code inside bold for real v2.1.5 Chinese and v2.1.3 English bullets", () => {
    const zhBullet =
      "**OAuth、`rclone` 与云端存储全链路自动继承系统代理**：新增共享代理探测与注入模块（`huma_storage::proxy`）";
    expect(tokenizeInlineMarkdown(zhBullet)).toEqual([
      {
        kind: "strong",
        text: "OAuth、`rclone` 与云端存储全链路自动继承系统代理",
        children: [
          { kind: "text", text: "OAuth、" },
          { kind: "code", text: "rclone" },
          { kind: "text", text: " 与云端存储全链路自动继承系统代理" },
        ],
      },
      { kind: "text", text: "：新增共享代理探测与注入模块（" },
      { kind: "code", text: "huma_storage::proxy" },
      { kind: "text", text: "）" },
    ]);

    const enBullet = "**Scoped `rclone lsjson --fast-list` Prefix Listing**";
    expect(tokenizeInlineMarkdown(enBullet)).toEqual([
      {
        kind: "strong",
        text: "Scoped `rclone lsjson --fast-list` Prefix Listing",
        children: [
          { kind: "text", text: "Scoped " },
          { kind: "code", text: "rclone lsjson --fast-list" },
          { kind: "text", text: " Prefix Listing" },
        ],
      },
    ]);

    // Bold wrapping only a single code span still preserves nested code token
    expect(tokenizeInlineMarkdown("**`rclone`**")).toEqual([
      {
        kind: "strong",
        text: "`rclone`",
        children: [{ kind: "code", text: "rclone" }],
      },
    ]);
  });

  test("skips delimiters inside inline code spans when matching outer formatting", () => {
    expect(tokenizeInlineMarkdown("**foo `a**b` bar**")).toEqual([
      {
        kind: "strong",
        text: "foo `a**b` bar",
        children: [
          { kind: "text", text: "foo " },
          { kind: "code", text: "a**b" },
          { kind: "text", text: " bar" },
        ],
      },
    ]);

    expect(tokenizeInlineMarkdown("*foo `a*b` bar*")).toEqual([
      {
        kind: "em",
        text: "foo `a*b` bar",
        children: [
          { kind: "text", text: "foo " },
          { kind: "code", text: "a*b" },
          { kind: "text", text: " bar" },
        ],
      },
    ]);

    expect(tokenizeInlineMarkdown("~~old `a~~b` value~~")).toEqual([
      {
        kind: "del",
        text: "old `a~~b` value",
        children: [
          { kind: "text", text: "old " },
          { kind: "code", text: "a~~b" },
          { kind: "text", text: " value" },
        ],
      },
    ]);
  });

  test("handles unclosed bold, italic, and strikethrough delimiters without swallowing inner code", () => {
    expect(tokenizeInlineMarkdown("**unclosed `code` here")).toEqual([
      { kind: "text", text: "**unclosed " },
      { kind: "code", text: "code" },
      { kind: "text", text: " here" },
    ]);

    expect(tokenizeInlineMarkdown("*unclosed `code` here")).toEqual([
      { kind: "text", text: "*unclosed " },
      { kind: "code", text: "code" },
      { kind: "text", text: " here" },
    ]);

    expect(tokenizeInlineMarkdown("~~unclosed `code` here")).toEqual([
      { kind: "text", text: "~~unclosed " },
      { kind: "code", text: "code" },
      { kind: "text", text: " here" },
    ]);

    expect(tokenizeInlineMarkdown("****")).toEqual([{ kind: "text", text: "****" }]);
    expect(tokenizeInlineMarkdown("~~~fence~~~")).toEqual([{ kind: "text", text: "~~~fence~~~" }]);
  });

  test("supports italic, strikethrough, and nested combinations while guarding math and glob false positives", () => {
    expect(tokenizeInlineMarkdown("Use *italic* and ~~legacy~~ modes.")).toEqual([
      { kind: "text", text: "Use " },
      { kind: "em", text: "italic" },
      { kind: "text", text: " and " },
      { kind: "del", text: "legacy" },
      { kind: "text", text: " modes." },
    ]);

    expect(tokenizeInlineMarkdown("**bold *italic*** and ***both***")).toEqual([
      {
        kind: "strong",
        text: "bold *italic*",
        children: [
          { kind: "text", text: "bold " },
          { kind: "em", text: "italic" },
        ],
      },
      { kind: "text", text: " and " },
      {
        kind: "strong",
        text: "*both*",
        children: [{ kind: "em", text: "both" }],
      },
    ]);

    expect(tokenizeInlineMarkdown("*foo **bar** baz*")).toEqual([
      {
        kind: "em",
        text: "foo **bar** baz",
        children: [
          { kind: "text", text: "foo " },
          { kind: "strong", text: "bar" },
          { kind: "text", text: " baz" },
        ],
      },
    ]);

    // Non-false-positive math, intra-word, and glob patterns must remain literal text
    expect(tokenizeInlineMarkdown("2 * 3 * 4")).toEqual([{ kind: "text", text: "2 * 3 * 4" }]);
    expect(tokenizeInlineMarkdown("2*3*4 and foo*bar*baz")).toEqual([
      { kind: "text", text: "2*3*4 and foo*bar*baz" },
    ]);
    expect(tokenizeInlineMarkdown("*.local")).toEqual([{ kind: "text", text: "*.local" }]);
    expect(tokenizeInlineMarkdown("*.local and *.dev")).toEqual([
      { kind: "text", text: "*.local and *.dev" },
    ]);
    expect(tokenizeInlineMarkdown("text-*.hpak and snap-*.hpak")).toEqual([
      { kind: "text", text: "text-*.hpak and snap-*.hpak" },
    ]);
    expect(tokenizeInlineMarkdown("Use *.local for *dev* builds")).toEqual([
      { kind: "text", text: "Use *.local for " },
      { kind: "em", text: "dev" },
      { kind: "text", text: " builds" },
    ]);
  });

  test("parses safe http(s) links and rejects unsafe URL schemes as inert literal text", () => {
    expect(
      tokenizeInlineMarkdown(
        "See [Release Notes](https://github.com/langchou/huma/releases) and [local](http://localhost:1420/docs).",
      ),
    ).toEqual([
      { kind: "text", text: "See " },
      {
        kind: "link",
        text: "Release Notes",
        href: "https://github.com/langchou/huma/releases",
      },
      { kind: "text", text: " and " },
      {
        kind: "link",
        text: "local",
        href: "http://localhost:1420/docs",
      },
      { kind: "text", text: "." },
    ]);

    // Balanced parentheses in URLs & nested inline formatting in link labels
    expect(
      tokenizeInlineMarkdown(
        "Read [`Proxy`](https://en.wikipedia.org/wiki/Proxy_(computer_networking))",
      ),
    ).toEqual([
      { kind: "text", text: "Read " },
      {
        kind: "link",
        text: "`Proxy`",
        href: "https://en.wikipedia.org/wiki/Proxy_(computer_networking)",
        children: [{ kind: "code", text: "Proxy" }],
      },
    ]);

    // Strictly reject javascript:, data:, file:, vbscript:, and protocol-relative URLs
    const unsafePayloads = [
      "[click](javascript:alert(1))",
      "[click](JAVASCRIPT:alert(1))",
      "[click](data:text/html,<script>alert(1)</script>)",
      "[click](file:///etc/passwd)",
      "[click](vbscript:msgbox(1))",
      "[click](//evil.example.com/phish)",
      "[click](https://)",
    ];
    for (const payload of unsafePayloads) {
      const tokens = tokenizeInlineMarkdown(payload);
      expect(tokens).toEqual([{ kind: "text", text: payload }]);
    }
  });
});

describe("RichInlineText", () => {
  test("renders nested inline code inside strong, italic, del, and safe links without raw HTML", () => {
    const html = renderToStaticMarkup(
      createElement(RichInlineText, {
        text: "**OAuth、`rclone` 与云端存储**：*italic*, ~~old~~, [docs](https://github.com/langchou/huma), [xss](javascript:alert(1)), <img src=x onerror=alert(1)>",
      }),
    );

    expect(html).toBe(
      '<strong>OAuth、<code class="inline-code-pill">rclone</code> 与云端存储</strong>：<em>italic</em>, <del>old</del>, <a class="inline-md-link" href="https://github.com/langchou/huma" rel="noopener noreferrer" target="_blank">docs</a>, [xss](javascript:alert(1)), &lt;img src=x onerror=alert(1)&gt;',
    );
  });
});
