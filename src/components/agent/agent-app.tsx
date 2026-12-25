"use client";

import * as React from "react";
import Link from "next/link";
import { usePathname } from "next/navigation";
import { MessageSquare, MoreHorizontal, Pencil, Plus, Settings, Trash2 } from "lucide-react";
import useSWR from "swr";
import { TopBar } from "@/components/shell/page-header";
import { useSidebarView } from "@/components/shell/sidebar-view";
import { Button, buttonVariants } from "@/components/ui/button";
import { useConfirm } from "@/components/ui/confirm";
import { Dialog, DialogBody, DialogClose, DialogContent, DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { EmptyState, Skeleton } from "@/components/ui/misc";
import { showError, useAction } from "@/hooks/use-action";
import { useRouter } from "@/hooks/use-router";
import { type AiChoice, formatCost, formatTokens } from "@/lib/ai";
import { deleteAiChat, myAiChats, renameAiChat } from "@/server/actions/ai";
import { Composer, type Picked } from "./composer";
import { lastPage, takeQuestion } from "./handoff";
import { Markdown } from "./markdown";
import { Blocks, blocksOf, Note, UserMessage } from "./messages";
import { post, useChat } from "./use-chat";

/** What the person sends. `pictures`: data URLs. */
type Message = { text: string; pictures: string[] };
const NOTHING: Message = { text: "", pictures: [] };

type Props = { choices: AiChoice[]; first: { providerId: string; model: string } | null; isAdmin: boolean };

/** Lives in the layout of /agent: a new chat gets its address without the page starting over. */
export function AgentApp(props: Props) {
  const pathname = usePathname();
  const inPath = /^\/agent\/([^/]+)/.exec(pathname)?.[1] ?? null;
  // The new chat of this page. It stays the same component when it gets its id, a moment before its
  // address: drawing it again would flash. `sent`: its first message, shown until the chat arrives.
  const [draft, setDraft] = React.useState<{ n: number; chatId: string | null; sent: Message; arrived: boolean }>({ n: 0, chatId: null, sent: NOTHING, arrived: false });
  if (draft.chatId && inPath === draft.chatId && !draft.arrived) setDraft({ ...draft, arrived: true });
  // Left for another chat, or for a new one.
  else if (draft.chatId && inPath !== draft.chatId && (draft.arrived || inPath)) setDraft({ n: draft.n + 1, chatId: null, sent: NOTHING, arrived: false });
  const chatId = inPath ?? draft.chatId;
  const mine = !chatId || chatId === draft.chatId;
  const setSent = (s: { chatId: string; sent: Message }) => setDraft((d) => ({ ...d, ...s }));
  const { data: chats, mutate } = useSWR("ai-chats", async () => {
    const res = await myAiChats();
    if (!res.ok) throw new Error(res.error);
    return res.data;
  });
  const day = new Date().toDateString();
  const refresh = React.useCallback(() => void mutate(), [mutate]);
  const items = (chats ?? []).map((c) => ({
    today: new Date(c.updatedAt).toDateString() === day,
    item: { href: `/agent/${c.id}`, label: c.title, active: c.id === chatId, actions: <ChatMenu chatId={c.id} title={c.title} refresh={refresh} /> },
  }));
  const group = (title: string, today: boolean) => {
    const list = items.filter((i) => i.today === today).map((i) => i.item);
    return list.length ? [{ title, items: list }] : [];
  };
  useSidebarView({
    id: "/agent",
    depth: 1,
    root: "/agent",
    back: { href: "/", label: "Main menu" },
    title: "Chats",
    groups: [{ items: [{ href: "/agent", label: "New chat", icon: <Plus />, active: !chatId }] }, ...group("Today", true), ...group("Earlier", false)],
    // The page is for admins only.
    footer: props.isAdmin ? { href: "/integrations/ai", label: "Settings", icon: <Settings /> } : undefined,
  });
  return (
    <Chat
      key={mine ? `new-${draft.n}` : chatId}
      chatId={chatId}
      title={chats?.find((c) => c.id === chatId)?.title}
      sent={mine && draft.chatId ? draft.sent : null}
      setSent={setSent}
      refresh={refresh}
      {...props}
    />
  );
}

const IDEAS = ["Which of my services need attention?", "Why did my last deploy fail?", "Are my databases backed up?"];

function Chat({
  chatId,
  title,
  sent,
  setSent,
  refresh,
  choices,
  first,
  isAdmin,
}: Props & { chatId: string | null; title?: string; sent: Message | null; setSent: (s: { chatId: string; sent: Message }) => void; refresh: () => void }) {
  const { chat, live, missing } = useChat(chatId);
  const [own, setPicked] = React.useState<Picked | null>(null);
  const [sending, setSending] = React.useState<Message | null>(null);
  /** What the person asked of the run, for the line that says it works. */
  const [doing, setDoing] = React.useState<"stop" | "compact" | null>(null);
  const picked: Picked = own ?? { providerId: chat?.providerId ?? first?.providerId ?? "", model: chat?.model ?? first?.model ?? "", mode: chat?.mode ?? "ask" };
  const working = chat?.status === "running" || (!!sent && !chat);

  const router = useRouter();
  const send = async (text: string, pictures: string[] = [], service?: string) => {
    const message = { text, pictures };
    setSending(message);
    setDoing(null);
    const res = await post<{ chatId: string }>("/api/ai/chats", {
      chatId,
      text,
      ...picked,
      page: lastPage(),
      service,
      pictures: pictures.map((p) => p.slice(p.indexOf(",") + 1)),
    });
    setSending(null);
    if (res.error !== undefined) {
      showError(res.error);
      return false;
    }
    if (!chatId) {
      setSent({ chatId: res.data.chatId, sent: message });
      window.history.replaceState(null, "", `/agent/${res.data.chatId}`);
    }
    refresh();
    return true;
  };
  const act = async (action: "stop" | "continue" | "compact") => {
    setDoing(action === "continue" ? null : action);
    const res = await post(`/api/ai/chats/${chatId}`, { action });
    if (res.error) showError(res.error);
  };

  // A question from another page ("Ask agent") starts by itself.
  const asked = React.useRef(false);
  const sendRef = React.useRef(send);
  React.useEffect(() => {
    if (chatId || asked.current) return;
    asked.current = true;
    const q = takeQuestion();
    if (q && first) void sendRef.current(q);
  }, [chatId, first]);

  // The AI found a name, or it was renamed: the list in the sidebar follows.
  const name = chat?.title;
  React.useEffect(() => {
    if (name) refresh();
  }, [name, refresh]);

  const messages = chat?.messages;
  const blocks = React.useMemo(() => blocksOf(messages ?? []), [messages]);
  const newest = messages?.at(-1);
  // Its own copy arrives with the chat's events: never both.
  const arrived = newest?.role === "user" && newest.parts.map((p) => (p.type === "text" ? p.text : "")).join("") === sending?.text;
  const pending = arrived ? null : (sending ?? (chat ? null : sent));

  // Stays at the newest text, unless the person scrolled up to read.
  const scroller = React.useRef<HTMLDivElement>(null);
  const follow = React.useRef(true);
  React.useLayoutEffect(() => {
    if (sending) follow.current = true;
    const el = scroller.current;
    if (el && follow.current) el.scrollTop = el.scrollHeight;
  }, [blocks, live, sending, chat?.status, chat?.error]);

  const empty = !chatId && !pending;
  const spoken =
    chat && chat.status !== "running" ? (chat.error ?? (chat.status === "waiting" ? "The agent wants to change something and waits for you." : "The agent has finished.")) : "";

  return (
    <div className="flex h-dvh flex-col">
      <TopBar
        items={[{ label: chat?.title ?? title ?? (pending && (pending.text.replace(/\s+/g, " ").slice(0, 60).trim() || "Picture")) ?? (chatId ? "Chat" : "New chat") }]}
        actions={
          chat && (
            <>
              {chat.tokens > 0 && (
                <span className="text-xs text-muted-foreground tabular-nums max-sm:hidden">
                  {formatTokens(chat.tokens)} tokens{chat.cost !== null && ` · about ${formatCost(chat.cost)}`}
                </span>
              )}
              <ChatMenu chatId={chat.id} title={chat.title} refresh={refresh} />
            </>
          )
        }
      />
      {!first ? (
        <NoModel isAdmin={isAdmin} />
      ) : missing ? (
        <EmptyState
          className="flex-1"
          icon={<MessageSquare />}
          title="This chat is not here"
          description="It was deleted, or it belongs to another person or organization."
          action={
            <Link href="/agent" className={buttonVariants({ size: "sm" })}>
              New chat
            </Link>
          }
        />
      ) : (
        <div className={empty ? "flex min-h-0 flex-1 flex-col justify-center" : "contents"}>
          {!empty && (
            <div
              ref={scroller}
              onScroll={(e) => {
                const el = e.currentTarget;
                follow.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
              }}
              className="scrollbar-thin min-h-0 flex-1 overflow-y-auto"
            >
              <div className="mx-auto flex w-full max-w-3xl flex-col gap-5 px-4 py-6 sm:px-8">
                {chatId && !chat && !pending && <ChatSkeleton />}
                {chatId && <Blocks chatId={chatId} blocks={blocks} working={working} />}
                {pending && <UserMessage {...pending} />}
                {live.map((l, i) => (l.kind === "text" ? <Markdown key={i} text={l.text} /> : <Note key={i} text={l.text} />))}
                {(working || sending) && !live.length && (
                  <p className="animate-pulse text-[13px] text-muted-foreground">{doing === "stop" ? "Stopping…" : doing === "compact" ? "Summarizing the chat…" : "Working…"}</p>
                )}
                {chat && !working && !sending && (chat.error || chat.status === "interrupted") && (
                  <div className="flex flex-wrap items-center gap-3 rounded-xl border px-4 py-3 text-sm">
                    <span className="min-w-0 flex-1">{chat.error ?? "Serve restarted while the agent was working."}</span>
                    {/* A summary that failed leaves nothing to go on with. */}
                    {chat.status !== "idle" && (
                      <Button size="sm" onClick={() => void act("continue")}>
                        {chat.status === "interrupted" ? "Continue" : "Try again"}
                      </Button>
                    )}
                  </div>
                )}
              </div>
            </div>
          )}
          <div className="mx-auto w-full max-w-3xl flex-none px-4 pb-3 sm:px-8">
            {empty && <h2 className="pb-5 text-center text-xl font-medium">What do you want to know or change?</h2>}
            <Composer
              choices={choices}
              picked={picked}
              setPicked={setPicked}
              working={working}
              sending={!!sending}
              inChat={!empty}
              onSend={send}
              onNew={() => router.push("/agent")}
              onCompact={() => void act("compact")}
              onStop={() => void act("stop")}
            />
            {empty ? (
              <div className="flex flex-wrap justify-center gap-2 pt-4">
                {IDEAS.map((q) => (
                  <Button key={q} size="sm" onClick={() => void send(q)}>
                    {q}
                  </Button>
                ))}
              </div>
            ) : (
              <p className="pt-2 text-center text-xs text-muted-foreground">AI can be wrong. Read a change before you allow it.</p>
            )}
          </div>
        </div>
      )}
      <p className="sr-only" aria-live="polite">
        {spoken}
      </p>
    </div>
  );
}

function ChatSkeleton() {
  return (
    <>
      <Skeleton className="h-9 w-2/5 self-end rounded-2xl" />
      <Skeleton className="w-4/5" />
      <Skeleton className="w-3/5" />
    </>
  );
}

function NoModel({ isAdmin }: { isAdmin: boolean }) {
  return (
    <EmptyState
      className="flex-1"
      icon={<MessageSquare />}
      title="The agent needs an AI provider"
      description={
        isAdmin
          ? "Add your organization's own API key from Anthropic, OpenAI or DeepSeek, or connect your own Ollama. You pay the provider directly."
          : "Ask an admin of this organization to add an API key in Integrations → AI providers."
      }
      action={
        isAdmin && (
          <Link href="/integrations/ai" className={buttonVariants({ variant: "primary", size: "sm" })}>
            <Plus /> Add an API key
          </Link>
        )
      }
    />
  );
}

function ChatMenu({ chatId, title, refresh }: { chatId: string; title: string; refresh: () => void }) {
  const router = useRouter();
  const pathname = usePathname();
  const confirm = useConfirm();
  const [renaming, setRenaming] = React.useState<string | null>(null);
  const rename = useAction(renameAiChat, {
    refresh: false,
    onSuccess: () => {
      refresh();
      setRenaming(null);
    },
  });
  const remove = useAction(deleteAiChat, {
    refresh: false,
    onSuccess: () => {
      refresh();
      if (pathname === `/agent/${chatId}`) router.push("/agent");
    },
  });
  return (
    <>
      <Menu>
        <MenuTrigger render={<Button size="icon-sm" variant="ghost" aria-label={`Actions for ${title}`} />}>
          <MoreHorizontal />
        </MenuTrigger>
        <MenuContent>
          <MenuItem onClick={() => setRenaming(title)}>
            <Pencil /> Rename
          </MenuItem>
          <MenuSeparator />
          <MenuItem
            danger
            onClick={async () => {
              if (await confirm({ title: "Delete this chat?", description: "Its messages are gone for good. What the agent changed stays.", confirmLabel: "Delete", danger: true }))
                void remove.run(chatId);
            }}
          >
            <Trash2 /> Delete
          </MenuItem>
        </MenuContent>
      </Menu>
      <Dialog open={renaming !== null} onOpenChange={(o) => !o && setRenaming(null)}>
        <DialogContent size="sm">
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void rename.run(chatId, renaming ?? "");
            }}
          >
            <DialogHeader title="Rename chat" />
            <DialogBody>
              <Field label="Name">
                <Input value={renaming ?? ""} onChange={(e) => setRenaming(e.target.value)} maxLength={100} autoFocus />
              </Field>
            </DialogBody>
            <DialogFooter>
              <DialogClose render={<Button variant="ghost" size="sm" />}>Cancel</DialogClose>
              <Button type="submit" variant="primary" size="sm" loading={rename.pending} disabled={!renaming?.trim()}>
                Rename
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>
    </>
  );
}
