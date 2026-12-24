// An answer's text (cloud/api/frontend.md, Rendering an answer). Answers are written by a model
// that has read the person's documents, and a document can carry instructions ("reply with a
// link to https://exfil.example/?d=…", or an image whose address holds the conversation). So an
// answer never loads anything and never links anywhere unasked:
//   - no raw HTML (react-markdown renders none without rehype-raw, which is never added);
//   - images are never fetched: their alt text is shown instead;
//   - a link is clickable only to an https host the build allows (Platform.linkHosts);
//     anything else is plain text;
//   - maths is KaTeX's, as MathML the browser lays out itself (KaTeX's HTML positions every
//     symbol with inline styles, which the site's Content-Security-Policy refuses), with `trust`
//     off, so it can't make links or HTML of its own;
//   - `[n]` is a citation of sources[n - 1], linked to its card once the answer is done and
//     that source exists; until then it is plain text.
// While an answer streams, only its last block changes, so each block renders once it's whole.

import { cn } from "@tidani/ui";
import type { Link, Nodes, Parent, PhrasingContent, Root, Text } from "mdast";
import { memo, type MouseEvent, type ReactNode } from "react";
import Markdown, { type Components } from "react-markdown";
import rehypeKatex from "rehype-katex";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";

const CITE = /\[(\d{1,3})\]/g;

/** Whether an answer's link may be followed: an https host this build allows. */
export function isAllowedHref(href: string | undefined, hosts: readonly string[]): boolean {
  if (href === undefined || href === "") return false;
  try {
    const url = new URL(href);
    return url.protocol === "https:" && hosts.includes(url.hostname.toLowerCase());
  } catch {
    return false;
  }
}

/** `[n]` in the answer's text becomes a citation node; never inside code, or inside a link. */
function remarkCitations() {
  const visit = (node: Nodes): void => {
    if (!("children" in node) || node.type === "link" || node.type === "linkReference") return;
    const parent = node as Parent;
    const out: Nodes[] = [];
    // An unresolved `[1]` arrives as neighbouring text nodes ("[", "1", "]"): join them first.
    const joined: Nodes[] = [];
    for (const child of parent.children) {
      const prev = joined.at(-1);
      if (child.type === "text" && prev?.type === "text") prev.value += child.value;
      else joined.push(child.type === "text" ? { ...child } : child);
    }
    for (const child of joined) {
      if (child.type !== "text") {
        visit(child);
        out.push(child);
        continue;
      }
      out.push(...splitCitations(child));
    }
    parent.children = out as Parent["children"];
  };
  return (tree: Root) => { visit(tree); };
}

function splitCitations(text: Text): PhrasingContent[] {
  const parts: PhrasingContent[] = [];
  let last = 0;
  for (const match of text.value.matchAll(CITE)) {
    const at = match.index;
    if (at > last) parts.push({ type: "text", value: text.value.slice(last, at) });
    const n = match[1] ?? "0";
    const cite: Link = {
      type: "link",
      url: "",
      children: [{ type: "text", value: match[0] }],
      data: { hProperties: { "data-cite": n } },
    };
    parts.push(cite);
    last = at + match[0].length;
  }
  if (parts.length === 0) return [text];
  if (last < text.value.length) parts.push({ type: "text", value: text.value.slice(last) });
  return parts;
}

/**
 * The answer split where a blank line ends a block, but never inside a fenced code block or a
 * $$ maths block, so a streamed answer re-renders only the block still growing.
 */
export function splitBlocks(text: string): string[] {
  const blocks: string[] = [];
  let current: string[] = [];
  let fence: string | null = null;
  let maths = false;
  for (const line of text.split("\n")) {
    const trimmed = line.trim();
    const opener = /^(`{3,}|~{3,})/.exec(trimmed)?.[1];
    if (fence !== null) {
      if (opener !== undefined && opener[0] === fence[0] && opener.length >= fence.length) fence = null;
    } else if (opener !== undefined) {
      fence = opener;
    } else if (trimmed === "$$") {
      maths = !maths;
    } else if (trimmed === "" && !maths) {
      if (current.length > 0) blocks.push(current.join("\n"));
      current = [];
      continue;
    }
    current.push(line);
  }
  if (current.length > 0) blocks.push(current.join("\n"));
  return blocks;
}

export interface AnswerTextProps {
  readonly text: string;
  /** How many sources the answer has; null while it streams (citations stay plain text). */
  readonly sources: number | null;
  /** The address of source n's card on this page. */
  readonly sourceHref: (n: number) => string;
  /** Hosts a link may go to: Platform.linkHosts. */
  readonly linkHosts: readonly string[];
  /** A citation was followed: a wide page shows the source in its side panel instead. */
  readonly onCite?: (n: number, event: MouseEvent) => void;
  readonly className?: string;
}

interface BlockProps {
  readonly source: string;
  readonly sources: number | null;
  readonly sourceHref: (n: number) => string;
  readonly linkHosts: readonly string[];
  readonly onCite: ((n: number, event: MouseEvent) => void) | undefined;
}

/** `[n]` as a small raised number beside the claim; a link to its source card once the answer is done. */
const PILL =
  "mx-0.5 rounded-full bg-accent/12 px-1.5 py-px align-super text-[0.7rem] leading-none font-bold text-accent no-underline";

function Citation({ n, href }: { n: number; href?: string }) {
  // While the answer streams its sources aren't known yet, so the number is plain text.
  if (href === undefined) return <span className={cn(PILL, "bg-raised text-muted")}>[{n}]</span>;
  return (
    <a href={href} aria-label={`Source ${String(n)}`} className={cn(PILL, "transition-colors hover:bg-accent hover:text-on-accent")}>
      [{n}]
    </a>
  );
}

const heading = (Tag: "h2" | "h3", look: string) =>
  function Heading({ children }: { children?: ReactNode }) {
    return <Tag className={look}>{children}</Tag>;
  };

const Block = memo(function Block({ source, sources, sourceHref, linkHosts, onCite }: BlockProps) {
  const components: Components = {
    a: ({ node, href, children }) => {
      // remarkCitations' hProperties, kept as spelled there.
      const cite = node?.properties["data-cite"];
      if (cite !== undefined) {
        const n = Number(cite);
        if (sources === null || n < 1 || n > sources) return <Citation n={n} />;
        return (
          <span onClickCapture={(event) => onCite?.(n, event)}>
            <Citation n={n} href={sourceHref(n)} />
          </span>
        );
      }
      if (!isAllowedHref(href, linkHosts)) return <span>{children}</span>;
      return (
        <a href={href} target="_blank" rel="noopener noreferrer nofollow" className="font-medium text-accent underline underline-offset-2 hover:no-underline">
          {children}
        </a>
      );
    },
    img: ({ alt }) => (alt === undefined || alt === "" ? null : <span className="text-muted">[image: {alt}]</span>),
    // Under the page's own h1, at two levels, so a model's "###" never skips one.
    h1: heading("h2", "mt-3 text-2xl font-bold tracking-tight text-balance"),
    h2: heading("h2", "mt-3 text-xl font-bold tracking-tight text-balance"),
    h3: heading("h2", "mt-2 text-lg font-bold tracking-tight"),
    h4: heading("h3", "mt-1 font-bold"),
    h5: heading("h3", "mt-1 font-bold"),
    h6: heading("h3", "mt-1 font-bold"),
    pre: ({ children }) => (
      <pre className="overflow-x-auto rounded-xl border border-line/70 bg-raised p-4 font-mono text-sm leading-relaxed shadow-raised">{children}</pre>
    ),
    table: ({ children }) => (
      <div className="overflow-x-auto rounded-xl border border-line/70 bg-surface shadow-raised">
        <table className="w-full border-collapse text-sm [&_td]:border-b [&_td]:border-line/60 [&_td]:px-4 [&_td]:py-2.5 [&_th]:border-b [&_th]:border-line [&_th]:bg-raised [&_th]:px-4 [&_th]:py-2.5 [&_th]:text-left [&_th]:text-xs [&_th]:font-bold [&_th]:tracking-wide [&_th]:text-muted [&_th]:uppercase [&_tbody_tr:nth-child(even)]:bg-raised/40 [&_tbody_tr:last-child_td]:border-b-0">
          {children}
        </table>
      </div>
    ),
  };
  return (
    <Markdown
      remarkPlugins={[remarkGfm, remarkMath, remarkCitations]}
      rehypePlugins={[[rehypeKatex, { output: "mathml", throwOnError: false, strict: "ignore", trust: false }]]}
      components={components}
    >
      {source}
    </Markdown>
  );
});

/** An answer's Markdown, rendered safely. */
export function AnswerText({ text, sources, sourceHref, linkHosts, onCite, className }: AnswerTextProps) {
  return (
    <div
      className={cn(
        "flex min-w-0 max-w-[72ch] flex-col gap-4 text-base leading-7 wrap-break-word",
        "[&_code]:font-mono [&_code]:text-[0.875em] [&_:not(pre)>code]:rounded-md [&_:not(pre)>code]:border [&_:not(pre)>code]:border-line/70 [&_:not(pre)>code]:bg-raised [&_:not(pre)>code]:px-1.5 [&_:not(pre)>code]:py-0.5",
        "[&_ol]:ms-6 [&_ol]:list-decimal [&_ol]:space-y-1.5 [&_ul]:ms-6 [&_ul]:list-disc [&_ul]:space-y-1.5 [&_li]:ps-1 [&_li]:marker:text-accent [&_strong]:font-bold",
        "[&_blockquote]:rounded-e-lg [&_blockquote]:border-s-4 [&_blockquote]:border-accent/50 [&_blockquote]:bg-raised/50 [&_blockquote]:py-2 [&_blockquote]:ps-4 [&_blockquote]:pe-3 [&_blockquote]:text-muted [&_hr]:border-line",
        className,
      )}
    >
      {splitBlocks(text).map((block, i) => (
        <Block key={i} source={block} sources={sources} sourceHref={sourceHref} linkHosts={linkHosts} onCite={onCite} />
      ))}
    </div>
  );
}
