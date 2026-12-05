import { Fragment, type ReactNode } from "react";
import { tokenizeInlineMarkdown, type InlineToken } from "../lib/inline-markdown.ts";
import { humaApi } from "../lib/ipc.ts";

interface RichInlineTextProps {
  text: string;
}

function openSafeExternalLink(href: string): void {
  if (!/^https?:\/\//i.test(href)) {
    return;
  }
  void humaApi.openExternalUrl(href).catch(() => {
    if (typeof window !== "undefined") {
      window.open(href, "_blank", "noopener,noreferrer");
    }
  });
}

function renderInlineTokens(tokens: InlineToken[]): ReactNode {
  return tokens.map((tok, idx) => {
    switch (tok.kind) {
      case "code":
        return (
          <code key={idx} className="inline-code-pill">
            {tok.text}
          </code>
        );
      case "strong":
        return (
          <strong key={idx}>
            {tok.children ? renderInlineTokens(tok.children) : tok.text}
          </strong>
        );
      case "em":
        return (
          <em key={idx}>
            {tok.children ? renderInlineTokens(tok.children) : tok.text}
          </em>
        );
      case "del":
        return (
          <del key={idx}>
            {tok.children ? renderInlineTokens(tok.children) : tok.text}
          </del>
        );
      case "link":
        return (
          <a
            key={idx}
            className="inline-md-link"
            href={tok.href}
            rel="noopener noreferrer"
            target="_blank"
            onClick={(e) => {
              e.preventDefault();
              openSafeExternalLink(tok.href);
            }}
          >
            {tok.children ? renderInlineTokens(tok.children) : tok.text}
          </a>
        );
      case "text":
      default:
        return <Fragment key={idx}>{tok.text}</Fragment>;
    }
  });
}

/**
 * Safely renders inline markdown (`code` pills, **bold**, *italic*, ~~del~~,
 * safe http(s) links, and nested combinations) using pure React nodes.
 * Zero raw HTML or dangerouslySetInnerHTML.
 */
export function RichInlineText({ text }: RichInlineTextProps) {
  const tokens = tokenizeInlineMarkdown(text);
  return <>{renderInlineTokens(tokens)}</>;
}
