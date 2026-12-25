"use client";

import * as React from "react";
import useSWR from "swr";
import { ArrowUp, Check, ChevronDown, ImagePlus, Square, X } from "lucide-react";
import { useCan } from "@/components/permissions";
import { Button } from "@/components/ui/button";
import { Menu, MenuContent, MenuItem, MenuLabel, MenuTrigger } from "@/components/ui/menu";
import type { AiChoice, AiMode } from "@/lib/ai";
import { cn } from "@/lib/utils";
import { showError } from "@/hooks/use-action";
import { type Action, commandIn, entriesFor } from "./commands";
import { MAX_CHARS, toJpeg } from "./pictures";

const MODES: { value: AiMode; label: string; description: string }[] = [
  { value: "ask", label: "Ask before changes", description: "Looks things up by itself. Each change waits for you." },
  { value: "read", label: "Read only", description: "Looks things up and explains. Changes nothing." },
];

export type Picked = { providerId: string; model: string; mode: AiMode };

/** The pictures of the next message, as data URLs. They can be dropped anywhere on the page. */
function usePictures() {
  const [pictures, setPictures] = React.useState<string[]>([]);
  const [dragging, setDragging] = React.useState(false);
  const add = React.useCallback(async (files: FileList | null) => {
    // The list empties when the event ends.
    const read = await Promise.allSettled([...(files ?? [])].map(toJpeg));
    const added = read.flatMap((r) => (r.status === "fulfilled" ? [r.value] : []));
    if (added.length < read.length) showError("Only pictures can be added. For other files, paste the text.");
    setPictures((had) => {
      const all = [...had, ...added];
      while (all.reduce((n, p) => n + p.length, 0) > MAX_CHARS) all.pop();
      if (all.length < had.length + added.length) queueMicrotask(() => showError("These pictures are too big for one message. Send the rest in the next one."));
      return all;
    });
  }, []);
  React.useEffect(() => {
    const files = (e: DragEvent) => !!e.dataTransfer?.types.includes("Files");
    const over = (e: DragEvent) => {
      if (!files(e)) return;
      e.preventDefault();
      setDragging(true);
    };
    const leave = (e: DragEvent) => !e.relatedTarget && setDragging(false);
    const drop = (e: DragEvent) => {
      setDragging(false);
      if (!files(e)) return;
      e.preventDefault();
      void add(e.dataTransfer!.files);
    };
    window.addEventListener("dragover", over);
    window.addEventListener("dragleave", leave);
    window.addEventListener("drop", drop);
    return () => {
      window.removeEventListener("dragover", over);
      window.removeEventListener("dragleave", leave);
      window.removeEventListener("drop", drop);
    };
  }, [add]);
  return { pictures, setPictures, add, dragging };
}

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
  onSend: (text: string, pictures: string[], service?: string) => Promise<boolean>;
  onNew: () => void;
  onCompact: () => void;
  onStop: () => void;
}) {
  const [text, setText] = React.useState("");
  const box = React.useRef<HTMLTextAreaElement>(null);
  const file = React.useRef<HTMLInputElement>(null);
  const model = choices.flatMap((c) => c.models.filter((m) => c.providerId === picked.providerId && m.id === picked.model))[0];
  const label = model?.label;
  const { pictures, setPictures, add, dragging } = usePictures();
  const blind = pictures.length > 0 && !!model && !model.images;
  const ready = !!label && !blind && (!!text.trim() || pictures.length > 0);
  const deliver = async (t: string, service?: string) => {
    const before = { text, pictures };
    setText("");
    setPictures([]);
    if (await onSend(t, pictures, service)) return;
    setText(before.text);
    setPictures(before.pictures);
  };
  const send = async () => {
    if (!ready || working || sending) return;
    await deliver(text.trim());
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
    if (does.type === "send") return blind ? undefined : deliver(does.text, does.service);
    type(does.type === "fill" ? does.text : "");
    box.current?.focus();
    if (does.type === "new") onNew();
    else if (does.type === "compact") onCompact();
    else if (does.type === "model") setPicked({ ...picked, providerId: does.providerId, model: does.model });
  };

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        // With the list open, Send does what Enter does.
        if (!found) void send();
        else if (current) void pick(current.does);
      }}
      className={cn(
        "relative flex flex-col gap-1 rounded-2xl border border-input bg-background p-2 shadow-xs transition-[border-color,box-shadow] focus-within:border-ring focus-within:ring-3 focus-within:ring-ring/50 dark:bg-input/30",
        dragging && "border-ring ring-3 ring-ring/50",
      )}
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
      {pictures.length > 0 && (
        <div className="flex flex-wrap items-center gap-2 px-1 pt-1">
          {pictures.map((src, i) => (
            <div key={src.slice(-40) + i} className="relative">
              {/* biome-ignore lint/performance/noImgElement: a data URL. */}
              <img src={src} alt={`Attachment ${i + 1}`} className="size-14 rounded-lg border object-cover" />
              <button
                type="button"
                aria-label={`Remove picture ${i + 1}`}
                onClick={() => setPictures(pictures.filter((_, n) => n !== i))}
                className="absolute -top-1.5 -right-1.5 grid size-5 place-items-center rounded-full border bg-popover text-popover-foreground transition-colors after:absolute after:-inset-1.5 hover:bg-muted"
              >
                <X className="size-3" />
              </button>
            </div>
          ))}
          {blind && <p className="px-1 text-[13px] text-muted-foreground">{label} cannot see pictures. Pick another model.</p>}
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
        onPaste={(e) => {
          // A copied table brings its text and a picture of it: the text counts.
          if (!e.clipboardData.files.length || e.clipboardData.getData("text/plain")) return;
          e.preventDefault();
          void add(e.clipboardData.files);
        }}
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
        {model?.images && (
          <>
            <input
              ref={file}
              type="file"
              accept="image/*"
              multiple
              hidden
              onChange={(e) => {
                void add(e.target.files);
                // The same file again counts as a change.
                e.target.value = "";
              }}
            />
            <Button size="icon-sm" variant="ghost" className="flex-none text-muted-foreground" onClick={() => file.current?.click()} aria-label="Add pictures" title="Add pictures">
              <ImagePlus />
            </Button>
          </>
        )}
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
          <Button type="submit" size="icon" variant="primary" className="ml-auto rounded-full" disabled={!ready} loading={sending} aria-label="Send" title="Send (Enter)">
            <ArrowUp />
          </Button>
        )}
      </div>
    </form>
  );
}
