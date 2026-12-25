"use client";

import * as React from "react";
import { ArrowUp, Check, ChevronDown, Square } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Menu, MenuContent, MenuItem, MenuLabel, MenuTrigger } from "@/components/ui/menu";
import type { AiChoice, AiMode } from "@/lib/ai";

const MODES: { value: AiMode; label: string; description: string }[] = [
  { value: "ask", label: "Ask before changes", description: "Looks things up by itself. Each change waits for you." },
  { value: "read", label: "Read only", description: "Looks things up and explains. Changes nothing." },
];

export type Picked = { providerId: string; model: string; mode: AiMode };

export function Composer({
  choices,
  picked,
  setPicked,
  working,
  sending,
  onSend,
  onStop,
}: {
  choices: AiChoice[];
  picked: Picked;
  setPicked: (p: Picked) => void;
  working: boolean;
  sending: boolean;
  /** True when it was sent: the box empties. */
  onSend: (text: string) => Promise<boolean>;
  onStop: () => void;
}) {
  const [text, setText] = React.useState("");
  const box = React.useRef<HTMLTextAreaElement>(null);
  const label = choices.flatMap((c) => c.models.filter((m) => c.providerId === picked.providerId && m.id === picked.model))[0]?.label;
  const send = async () => {
    const t = text.trim();
    if (!t || working || sending || !label) return;
    setText("");
    if (!(await onSend(t))) setText(t);
    box.current?.focus();
  };
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void send();
      }}
      className="flex flex-col gap-1 rounded-2xl border border-input bg-background p-2 shadow-xs transition-[border-color,box-shadow] focus-within:border-ring focus-within:ring-3 focus-within:ring-ring/50 dark:bg-input/30"
    >
      <textarea
        ref={box}
        aria-label="Message"
        // biome-ignore lint/a11y/noAutofocus: the page is this box.
        autoFocus
        rows={1}
        value={text}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          // Enter also confirms a word in Japanese, Chinese and Korean keyboards: that one does not send.
          if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
            e.preventDefault();
            void send();
          } else if (e.key === "Escape" && working) onStop();
        }}
        placeholder="Ask, or say what to change"
        className="scrollbar-thin field-sizing-content max-h-[40vh] min-h-9 w-full resize-none bg-transparent px-2 py-1.5 text-base leading-relaxed outline-none placeholder:text-muted-foreground sm:text-sm"
      />
      <div className="flex min-w-0 items-center gap-1">
        <Menu>
          <MenuTrigger render={<Button size="sm" variant="ghost" className="min-w-0 shrink text-muted-foreground" aria-label={`Model: ${label ?? "none"}`} />}>
            <span className="truncate">{label ?? "Pick a model"}</span>
            <ChevronDown />
          </MenuTrigger>
          <MenuContent side="top" align="start" className="scrollbar-thin max-h-80 w-64 overflow-y-auto">
            {choices.map((c) => (
              <div key={c.providerId}>
                <MenuLabel>{c.providerName}</MenuLabel>
                {c.models.map((m) => (
                  <MenuItem key={m.id} onClick={() => setPicked({ ...picked, providerId: c.providerId, model: m.id })}>
                    <span className="min-w-0 flex-1 truncate">{m.label}</span>
                    {c.providerId === picked.providerId && m.id === picked.model && <Check />}
                  </MenuItem>
                ))}
              </div>
            ))}
          </MenuContent>
        </Menu>
        <Menu>
          <MenuTrigger render={<Button size="sm" variant="ghost" className="text-muted-foreground" />}>
            {MODES.find((m) => m.value === picked.mode)?.label}
            <ChevronDown />
          </MenuTrigger>
          <MenuContent side="top" align="start" className="w-72">
            {MODES.map((m) => (
              <MenuItem key={m.value} onClick={() => setPicked({ ...picked, mode: m.value })} className="items-start">
                <span className="flex min-w-0 flex-1 flex-col">
                  {m.label}
                  <span className="text-xs text-muted-foreground">{m.description}</span>
                </span>
                {picked.mode === m.value && <Check className="mt-0.5" />}
              </MenuItem>
            ))}
          </MenuContent>
        </Menu>
        {working ? (
          <Button size="icon" variant="primary" className="ml-auto rounded-full" onClick={onStop} aria-label="Stop" title="Stop (Esc)">
            <Square className="fill-current" />
          </Button>
        ) : (
          <Button
            type="submit"
            size="icon"
            variant="primary"
            className="ml-auto rounded-full"
            disabled={!text.trim() || !label}
            loading={sending}
            aria-label="Send"
            title="Send (Enter)"
          >
            <ArrowUp />
          </Button>
        )}
      </div>
    </form>
  );
}
