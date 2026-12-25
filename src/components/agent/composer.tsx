"use client";

import * as React from "react";
import useSWR from "swr";
import { ArrowUp, Check, ChevronDown, Square } from "lucide-react";
import { useCan } from "@/components/permissions";
import { Button } from "@/components/ui/button";
import { Menu, MenuContent, MenuItem, MenuLabel, MenuTrigger } from "@/components/ui/menu";
import type { AiChoice, AiMode } from "@/lib/ai";
import { cn } from "@/lib/utils";
import { type Action, commandIn, entriesFor } from "./commands";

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
  inChat,
  onSend,
  onNew,
  onCompact,
  onStop,
}: {
  choices: AiChoice[];
  picked: Picked;
  setPicked: (p: Picked) => void;
  working: boolean;
  sending: boolean;
  /** A chat that has begun: the start of a new one offers fewer commands. */
  inChat: boolean;
  /** True when it was sent: the box empties. `service`: the one picked from a command's list. */
  onSend: (text: string, service?: string) => Promise<boolean>;
  onNew: () => void;
  onCompact: () => void;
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

  // "/" at the start opens the commands, and then what they need: a service or a model.
  const can = useCan();
  const id = React.useId();
  const [closed, setClosed] = React.useState(false);
  const [at, setAt] = React.useState(0);
  const typed = commandIn(text);
  const { data, error } = useSWR<{ services: { id: string; name: string; projectName: string }[] }>(typed ? "/api/search" : null);
  const found = closed
    ? null
    : entriesFor(text, {
        inChat,
        working: working || sending,
        mode: picked.mode,
        can: { deploy: can("services.deploy"), logs: can("logs.view") },
        choices,
        services: data?.services ?? (error ? [] : undefined),
      });
  const entries = Array.isArray(found) ? found : [];
  const current = entries[Math.min(at, entries.length - 1)];
  const type = (value: string) => {
    setText(value);
    setClosed(false);
    setAt(0);
  };
  const pick = async (does: Action) => {
    const before = text;
    type(does.type === "fill" ? does.text : "");
    box.current?.focus();
    if (does.type === "new") onNew();
    else if (does.type === "compact") onCompact();
    else if (does.type === "model") setPicked({ ...picked, providerId: does.providerId, model: does.model });
    else if (does.type === "send" && !(await onSend(does.text, does.service))) setText(before);
  };

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        // With the list open, Send does what Enter does.
        if (!found) void send();
        else if (current) void pick(current.does);
      }}
      className="relative flex flex-col gap-1 rounded-2xl border border-input bg-background p-2 shadow-xs transition-[border-color,box-shadow] focus-within:border-ring focus-within:ring-3 focus-within:ring-ring/50 dark:bg-input/30"
    >
      {found && (
        <div
          id={id}
          role="listbox"
          aria-label="Commands"
          className="scrollbar-thin absolute inset-x-0 bottom-full z-20 mb-2 max-h-64 overflow-y-auto rounded-xl bg-popover p-1 text-sm text-popover-foreground shadow-md ring-1 ring-foreground/10"
        >
          {entries.map((e) => (
            <div
              key={e.key}
              id={`${id}-${e.key}`}
              role="option"
              tabIndex={-1}
              aria-selected={e === current}
              ref={(el) => {
                if (el && e === current) el.scrollIntoView({ block: "nearest" });
              }}
              onMouseMove={() => e !== current && setAt(entries.indexOf(e))}
              // The box keeps the focus.
              onMouseDown={(x) => x.preventDefault()}
              onClick={() => void pick(e.does)}
              onKeyDown={() => {}}
              className={cn("flex cursor-default items-center gap-3 rounded-lg px-2.5 py-1.5 pointer-coarse:py-2.5", e === current && "bg-accent text-accent-foreground")}
            >
              <span className="flex-none truncate font-medium max-sm:max-w-[60%]">{e.label}</span>
              <span className="min-w-0 truncate text-muted-foreground">{e.hint}</span>
            </div>
          ))}
          {!entries.length && (
            <p className="px-2.5 py-1.5 text-muted-foreground">
              {found === "loading"
                ? "Loading services…"
                : error
                  ? "Could not load the services."
                  : typed?.name === "model"
                    ? "No model with this name."
                    : "No service with this name."}
            </p>
          )}
        </div>
      )}
      <textarea
        ref={box}
        role="combobox"
        aria-expanded={!!found}
        aria-controls={id}
        aria-autocomplete="list"
        aria-activedescendant={found && current ? `${id}-${current.key}` : undefined}
        aria-label="Message"
        // biome-ignore lint/a11y/noAutofocus: the page is this box.
        autoFocus
        rows={1}
        value={text}
        onChange={(e) => type(e.target.value)}
        onKeyDown={(e) => {
          if (found && !e.nativeEvent.isComposing) {
            const step = e.key === "ArrowDown" ? 1 : e.key === "ArrowUp" ? -1 : 0;
            if (step && entries.length) setAt((Math.min(at, entries.length - 1) + step + entries.length) % entries.length);
            else if ((e.key === "Enter" && !e.shiftKey) || (e.key === "Tab" && !e.shiftKey && current)) {
              if (current) void pick(current.does);
            } else if (e.key === "Escape") setClosed(true);
            else return;
            e.preventDefault();
            return;
          }
          // Enter also confirms a word in Japanese, Chinese and Korean keyboards: that one does not send.
          if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
            e.preventDefault();
            void send();
          } else if (e.key === "Escape" && working) onStop();
        }}
        placeholder="Ask, or type / for commands"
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
