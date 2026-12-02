export type InlineToken =
  | { kind: "text"; text: string }
  | { kind: "code"; text: string }
  | { kind: "strong"; text: string };

/**
 * Pure, XSS-safe tokenizer for inline changelog bullets (`code` and **strong**).
 * Never interprets HTML tags or emits raw markup — every character stays literal text
 * rendered via React text nodes.
 */
export function tokenizeInlineMarkdown(input: string): InlineToken[] {
  if (!input) {
    return [];
  }

  const tokens: InlineToken[] = [];
  let cursor = 0;
  let plainBuffer = "";

  const flushPlain = () => {
    if (plainBuffer.length > 0) {
      tokens.push({ kind: "text", text: plainBuffer });
      plainBuffer = "";
    }
  };

  while (cursor < input.length) {
    const ch = input[cursor];

    // Inline code span: `...`
    if (ch === "`") {
      const end = input.indexOf("`", cursor + 1);
      if (end > cursor + 1) {
        flushPlain();
        tokens.push({ kind: "code", text: input.slice(cursor + 1, end) });
        cursor = end + 1;
        continue;
      }
      plainBuffer += ch;
      cursor += 1;
      continue;
    }

    // Inline bold span: **...**
    if (ch === "*" && input[cursor + 1] === "*") {
      const end = input.indexOf("**", cursor + 2);
      if (end > cursor + 2) {
        const inner = input.slice(cursor + 2, end);
        // Avoid swallowing backticks inside bold; keep simple & predictable
        if (!inner.includes("`")) {
          flushPlain();
          tokens.push({ kind: "strong", text: inner });
          cursor = end + 2;
          continue;
        }
      }
      plainBuffer += "**";
      cursor += 2;
      continue;
    }

    plainBuffer += ch;
    cursor += 1;
  }

  flushPlain();
  return tokens;
}
