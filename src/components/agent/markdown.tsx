"use client";

import * as React from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { CopyButton } from "@/components/ui/misc";

/*
 * The AI's text. It may repeat what strangers wrote in a log, so nothing in it loads by itself:
 * no pictures, no HTML, and a link shows where it really goes.
 */
const plain = (node: React.ReactNode): string =>
  typeof node === "string" || typeof node === "number"
    ? String(node)
    : Array.isArray(node)
      ? node.map(plain).join("")
      : React.isValidElement<{ children?: React.ReactNode }>(node)
        ? plain(node.props.children)
        : "";

const components: Components = {
  img: ({ alt, src }) => (
    <span className="text-muted-foreground">
      [picture: {alt || "no description"}
      {typeof src === "string" ? `, ${src}` : ""}]
    </span>
  ),
  a: ({ href, children }) => {
    if (!href || !/^(https?:|mailto:)/i.test(href)) return <>{children}</>;
    const text = plain(children);
    return (
      <a href={href} target="_blank" rel="noreferrer noopener nofollow" className="break-words underline underline-offset-4 hover:text-primary">
        {children}
        {text !== href && text !== href.replace(/^https?:\/\//, "").replace(/\/$/, "") && <span className="text-muted-foreground"> ({href})</span>}
      </a>
    );
  },
  p: ({ children }) => <p className="leading-relaxed">{children}</p>,
  h1: ({ children }) => <h3 className="pt-1 text-base font-medium">{children}</h3>,
  h2: ({ children }) => <h3 className="pt-1 text-base font-medium">{children}</h3>,
  h3: ({ children }) => <h4 className="pt-1 font-medium">{children}</h4>,
  h4: ({ children }) => <h4 className="pt-1 font-medium">{children}</h4>,
  ul: ({ children }) => <ul className="flex list-disc flex-col gap-1 pl-5 marker:text-faint">{children}</ul>,
  ol: ({ children, start }) => (
    <ol start={start} className="flex list-decimal flex-col gap-1 pl-5 marker:text-muted-foreground">
      {children}
    </ol>
  ),
  li: ({ children }) => <li className="leading-relaxed [&>ol]:mt-1 [&>ul]:mt-1">{children}</li>,
  strong: ({ children }) => <strong className="font-medium">{children}</strong>,
  blockquote: ({ children }) => <blockquote className="flex flex-col gap-2 border-l-2 pl-3 text-muted-foreground">{children}</blockquote>,
  hr: () => <hr className="border-line" />,
  code: ({ children, className }) => <code className={`rounded bg-muted px-1 py-0.5 font-mono text-[0.85em] break-words ${className ?? ""}`}>{children}</code>,
  pre: ({ children }) => (
    <div className="group/code relative">
      <pre className="scrollbar-thin overflow-x-auto rounded-lg border bg-sunken p-3 text-[13px] leading-relaxed [&_code]:bg-transparent [&_code]:p-0 [&_code]:break-normal">
        {children}
      </pre>
      <CopyButton value={plain(children).replace(/\n$/, "")} className="absolute top-1.5 right-1.5 bg-sunken" />
    </div>
  ),
  table: ({ children }) => (
    <div className="scrollbar-thin overflow-x-auto rounded-lg border">
      <table className="w-full text-left text-[13px]">{children}</table>
    </div>
  ),
  th: ({ children }) => <th className="border-b bg-muted/50 px-3 py-1.5 font-medium whitespace-nowrap">{children}</th>,
  td: ({ children }) => <td className="border-b px-3 py-1.5 align-top [tr:last-child>&]:border-b-0">{children}</td>,
};

const plugins = [remarkGfm];

export const Markdown = React.memo(function Markdown({ text }: { text: string }) {
  return (
    <div className="flex min-w-0 flex-col gap-3 text-sm">
      <ReactMarkdown remarkPlugins={plugins} components={components} skipHtml>
        {text}
      </ReactMarkdown>
    </div>
  );
});
