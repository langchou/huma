export type InlineToken =
  | { kind: "text"; text: string }
  | { kind: "code"; text: string }
  | { kind: "strong"; text: string; children?: InlineToken[] }
  | { kind: "em"; text: string; children?: InlineToken[] }
  | { kind: "del"; text: string; children?: InlineToken[] }
  | { kind: "link"; text: string; href: string; children?: InlineToken[] };

interface TokenizeOptions {
  depth: number;
  allowStrong: boolean;
  allowEm: boolean;
  allowDel: boolean;
  allowLinks: boolean;
}

const MAX_NESTING_DEPTH = 4;

function isWhitespace(ch: string | undefined): boolean {
  return ch === undefined || /\s/.test(ch);
}

function isAsciiWordChar(ch: string | undefined): boolean {
  return ch !== undefined && /[A-Za-z0-9_]/.test(ch);
}

/**
 * Advances past a complete inline code span (`...`) starting at `start`
 * (where `input[start] === "\`"`). Empty `` pairs advance by 2; unclosed
 * backticks advance by 1 so they never swallow following delimiters.
 */
function skipCodeSpan(input: string, start: number): number {
  const end = input.indexOf("`", start + 1);
  if (end > start + 1) {
    return end + 1;
  }
  if (end === start + 1) {
    return start + 2;
  }
  return start + 1;
}

function isDisallowedBeforeItalicOpen(ch: string | undefined): boolean {
  // Prevent intra-word (2*3*4, a*b*c), glob (text-*.hpak, foo/*.ts), and regex (a.*b*) collisions
  return ch !== undefined && /[A-Za-z0-9_./\\*-]/.test(ch);
}

function isDisallowedAfterItalicClose(input: string, afterIdx: number): boolean {
  const ch = input[afterIdx];
  if (ch === undefined) {
    return false;
  }
  if (/[A-Za-z0-9_*]/.test(ch)) {
    return true;
  }
  // Prevent glob suffix collisions like `foo*.local` or `dir*/file`
  if ((ch === "." || ch === "/" || ch === "\\") && isAsciiWordChar(input[afterIdx + 1])) {
    return true;
  }
  return false;
}

function canOpenItalic(input: string, pos: number, treatPrevAsStart = false): boolean {
  if (input[pos] !== "*") {
    return false;
  }
  const prev = treatPrevAsStart ? undefined : input[pos - 1];
  const next = input[pos + 1];
  if (isDisallowedBeforeItalicOpen(prev)) {
    return false;
  }
  if (isWhitespace(next) || next === "*" || next === "/" || next === "\\") {
    return false;
  }
  // Prevent file-extension globs like `*.local` or `*.hpak` from opening italic
  if (next === "." && isAsciiWordChar(input[pos + 2])) {
    return false;
  }
  return true;
}

function canCloseItalic(input: string, pos: number): boolean {
  if (input[pos] !== "*") {
    return false;
  }
  const prev = input[pos - 1];
  if (
    isWhitespace(prev) ||
    prev === "*" ||
    prev === "/" ||
    prev === "\\" ||
    prev === "(" ||
    prev === "[" ||
    prev === "{"
  ) {
    return false;
  }
  if (isDisallowedAfterItalicClose(input, pos + 1)) {
    return false;
  }
  return true;
}

function findClosingStrong(input: string, start: number): number {
  let i = start;
  let openSingleStars = 0;

  while (i < input.length) {
    const ch = input[i];

    // Skip complete inline code spans so `**` inside backticks never prematurely closes bold
    if (ch === "`") {
      i = skipCodeSpan(input, i);
      continue;
    }

    if (ch === "*") {
      let runEnd = i;
      while (runEnd < input.length && input[runEnd] === "*") {
        runEnd += 1;
      }
      const runLen = runEnd - i;

      if (runLen === 1) {
        if (openSingleStars > 0 && canCloseItalic(input, i)) {
          openSingleStars -= 1;
        } else if (canOpenItalic(input, i, i === start)) {
          openSingleStars += 1;
        }
        i = runEnd;
        continue;
      }

      if (i > start && !isWhitespace(input[i - 1])) {
        // For `***bold italic***` or `**bold *italic***`, keep the first `*` inside strong
        // so the inner italic span closes cleanly.
        if (runLen === 3 && openSingleStars > 0) {
          return i + 1;
        }
        return i;
      }

      i = runEnd;
      continue;
    }

    i += 1;
  }

  return -1;
}

function findClosingItalic(input: string, start: number): number {
  let i = start;
  let openDoubleStars = 0;

  while (i < input.length) {
    const ch = input[i];

    if (ch === "`") {
      i = skipCodeSpan(input, i);
      continue;
    }

    if (ch === "*") {
      let runEnd = i;
      while (runEnd < input.length && input[runEnd] === "*") {
        runEnd += 1;
      }
      const runLen = runEnd - i;

      if (runLen === 1) {
        if (i > start && canCloseItalic(input, i)) {
          return i;
        }
        i = runEnd;
        continue;
      }

      if (runLen === 2) {
        if (openDoubleStars > 0 && i > start && !isWhitespace(input[i - 1])) {
          openDoubleStars -= 1;
        } else if (!isWhitespace(input[runEnd])) {
          openDoubleStars += 1;
        }
        i = runEnd;
        continue;
      }

      if (
        runLen === 3 &&
        openDoubleStars > 0 &&
        i > start &&
        !isWhitespace(input[i - 1]) &&
        !isDisallowedAfterItalicClose(input, runEnd)
      ) {
        return i + 2;
      }

      i = runEnd;
      continue;
    }

    i += 1;
  }

  return -1;
}

function findClosingDel(input: string, start: number): number {
  let i = start;
  while (i < input.length) {
    const ch = input[i];
    if (ch === "`") {
      i = skipCodeSpan(input, i);
      continue;
    }
    if (ch === "~" && input[i + 1] === "~") {
      let runEnd = i;
      while (runEnd < input.length && input[runEnd] === "~") {
        runEnd += 1;
      }
      if (runEnd - i === 2 && i > start && !isWhitespace(input[i - 1])) {
        return i;
      }
      i = runEnd;
      continue;
    }
    i += 1;
  }
  return -1;
}

function parseSafeHttpUrl(raw: string): string | null {
  if (!raw || /[\u0000-\u0020\u007f<>"]/.test(raw)) {
    return null;
  }
  if (!/^https?:\/\//i.test(raw)) {
    return null;
  }
  try {
    const parsed = new URL(raw);
    if ((parsed.protocol !== "https:" && parsed.protocol !== "http:") || !parsed.hostname) {
      return null;
    }
    return raw;
  } catch {
    return null;
  }
}

function tryParseLink(
  input: string,
  cursor: number,
): { label: string; href: string; nextCursor: number } | null {
  if (input[cursor] !== "[") {
    return null;
  }

  let i = cursor + 1;
  let closeBracket = -1;
  while (i < input.length) {
    const ch = input[i];
    if (ch === "`") {
      i = skipCodeSpan(input, i);
      continue;
    }
    if (ch === "[") {
      return null;
    }
    if (ch === "]") {
      closeBracket = i;
      break;
    }
    i += 1;
  }

  if (closeBracket <= cursor + 1 || input[closeBracket + 1] !== "(") {
    return null;
  }

  const label = input.slice(cursor + 1, closeBracket);
  if (label.trim().length === 0) {
    return null;
  }

  let parenDepth = 1;
  let j = closeBracket + 2;
  let closeParen = -1;
  while (j < input.length) {
    const ch = input[j];
    if (/[\u0000-\u0020\u007f]/.test(ch)) {
      return null;
    }
    if (ch === "(") {
      parenDepth += 1;
    } else if (ch === ")") {
      parenDepth -= 1;
      if (parenDepth === 0) {
        closeParen = j;
        break;
      }
    }
    j += 1;
  }

  if (closeParen === -1) {
    return null;
  }

  const rawHref = input.slice(closeBracket + 2, closeParen);
  const href = parseSafeHttpUrl(rawHref);
  if (!href) {
    return null;
  }

  return { label, href, nextCursor: closeParen + 1 };
}

function buildWrappedToken(
  kind: "strong" | "em" | "del",
  inner: string,
  opts: TokenizeOptions,
): Extract<InlineToken, { kind: "strong" | "em" | "del" }> {
  if (opts.depth >= MAX_NESTING_DEPTH) {
    return { kind, text: inner };
  }

  const children = tokenizeRecursive(inner, {
    depth: opts.depth + 1,
    allowStrong: opts.allowStrong && kind !== "strong",
    allowEm: opts.allowEm && kind !== "em",
    allowDel: opts.allowDel && kind !== "del",
    allowLinks: opts.allowLinks,
  });

  if (children.length === 1 && children[0].kind === "text" && children[0].text === inner) {
    return { kind, text: inner };
  }
  return { kind, text: inner, children };
}

function buildLinkToken(
  label: string,
  href: string,
  opts: TokenizeOptions,
): Extract<InlineToken, { kind: "link" }> {
  if (opts.depth >= MAX_NESTING_DEPTH) {
    return { kind: "link", text: label, href };
  }

  const children = tokenizeRecursive(label, {
    depth: opts.depth + 1,
    allowStrong: opts.allowStrong,
    allowEm: opts.allowEm,
    allowDel: opts.allowDel,
    allowLinks: false,
  });

  if (children.length === 1 && children[0].kind === "text" && children[0].text === label) {
    return { kind: "link", text: label, href };
  }
  return { kind: "link", text: label, href, children };
}

function tokenizeRecursive(input: string, opts: TokenizeOptions): InlineToken[] {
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
      if (end === cursor + 1) {
        plainBuffer += "``";
        cursor += 2;
        continue;
      }
      plainBuffer += ch;
      cursor += 1;
      continue;
    }

    // Inline link: [label](https://...) or [label](http://...)
    if (ch === "[" && opts.allowLinks) {
      const link = tryParseLink(input, cursor);
      if (link) {
        flushPlain();
        tokens.push(buildLinkToken(link.label, link.href, opts));
        cursor = link.nextCursor;
        continue;
      }
    }

    // Inline bold span: **...** (supports nested `code`, *italic*, ~~del~~, and links)
    if (ch === "*" && input[cursor + 1] === "*") {
      // Runs of 4+ asterisks are literal text
      if (input[cursor + 2] === "*" && input[cursor + 3] === "*") {
        let runEnd = cursor;
        while (runEnd < input.length && input[runEnd] === "*") {
          runEnd += 1;
        }
        plainBuffer += input.slice(cursor, runEnd);
        cursor = runEnd;
        continue;
      }

      if (opts.allowStrong && !isWhitespace(input[cursor + 2])) {
        const end = findClosingStrong(input, cursor + 2);
        if (end > cursor + 2) {
          flushPlain();
          tokens.push(buildWrappedToken("strong", input.slice(cursor + 2, end), opts));
          cursor = end + 2;
          continue;
        }
      }

      plainBuffer += "**";
      cursor += 2;
      continue;
    }

    // Inline italic span: *...* (guarded against math, globs, and intra-word `*`)
    if (ch === "*" && opts.allowEm && canOpenItalic(input, cursor)) {
      const end = findClosingItalic(input, cursor + 1);
      if (end > cursor + 1) {
        flushPlain();
        tokens.push(buildWrappedToken("em", input.slice(cursor + 1, end), opts));
        cursor = end + 1;
        continue;
      }
    }

    // Inline strikethrough span: ~~...~~
    if (ch === "~" && input[cursor + 1] === "~") {
      if (input[cursor + 2] === "~") {
        let runEnd = cursor;
        while (runEnd < input.length && input[runEnd] === "~") {
          runEnd += 1;
        }
        plainBuffer += input.slice(cursor, runEnd);
        cursor = runEnd;
        continue;
      }

      if (opts.allowDel && !isWhitespace(input[cursor + 2])) {
        const end = findClosingDel(input, cursor + 2);
        if (end > cursor + 2) {
          flushPlain();
          tokens.push(buildWrappedToken("del", input.slice(cursor + 2, end), opts));
          cursor = end + 2;
          continue;
        }
      }

      plainBuffer += "~~";
      cursor += 2;
      continue;
    }

    plainBuffer += ch;
    cursor += 1;
  }

  flushPlain();
  return tokens;
}

/**
 * Pure, XSS-safe tokenizer for inline changelog bullets (`code`, **strong**,
 * *italic*, ~~strikethrough~~, and safe http(s) links — including nested spans).
 * Never interprets HTML tags or emits raw markup — every character stays literal text
 * rendered via React text nodes.
 */
export function tokenizeInlineMarkdown(input: string): InlineToken[] {
  return tokenizeRecursive(input, {
    depth: 0,
    allowStrong: true,
    allowEm: true,
    allowDel: true,
    allowLinks: true,
  });
}
