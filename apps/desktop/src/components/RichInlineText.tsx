import { Fragment } from "react";
import { tokenizeInlineMarkdown } from "../lib/inline-markdown.ts";

interface RichInlineTextProps {
  text: string;
}

/**
 * Safely renders inline markdown (`code` pills & **bold**) using pure React nodes.
 * Zero raw HTML or dangerouslySetInnerHTML.
 */
export function RichInlineText({ text }: RichInlineTextProps) {
  const tokens = tokenizeInlineMarkdown(text);
  return (
    <>
      {tokens.map((tok, idx) => {
        if (tok.kind === "code") {
          return (
            <code key={idx} className="inline-code-pill">
              {tok.text}
            </code>
          );
        }
        if (tok.kind === "strong") {
          return <strong key={idx}>{tok.text}</strong>;
        }
        return <Fragment key={idx}>{tok.text}</Fragment>;
      })}
    </>
  );
}
