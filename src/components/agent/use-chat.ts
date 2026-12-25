"use client";

import * as React from "react";
import type { AiChatView, AiMessageView } from "@/lib/ai";
import type { AgentEvent } from "@/server/agent/hub";

type Live = { kind: "text" | "note"; text: string }[];
type State = { chat: AiChatView | null; live: Live; missing: boolean };
type Event = AgentEvent | { type: "chat"; chat: AiChatView } | { type: "missing" };

const upsert = (list: AiMessageView[], m: AiMessageView) => (list.some((x) => x.id === m.id) ? list.map((x) => (x.id === m.id ? m : x)) : [...list, m]);

export function reduce(s: State, e: Event): State {
  switch (e.type) {
    case "chat":
      return { chat: e.chat, live: [], missing: false };
    case "missing":
      return s.chat ? s : { ...s, missing: true };
    case "live": {
      const last = s.live.at(-1);
      return { ...s, live: last?.kind === e.kind ? [...s.live.slice(0, -1), { ...last, text: last.text + e.text }] : [...s.live, { kind: e.kind, text: e.text }] };
    }
    case "message":
      return s.chat ? { ...s, live: s.chat.messages.some((m) => m.id === e.message.id) ? s.live : [], chat: { ...s.chat, messages: upsert(s.chat.messages, e.message) } } : s;
    case "title":
      return s.chat ? { ...s, chat: { ...s.chat, title: e.title } } : s;
    case "state":
      return s.chat ? { ...s, live: e.status === "running" ? s.live : [], chat: { ...s.chat, status: e.status, error: e.error, tokens: e.tokens, cost: e.cost } } : s;
  }
}

/** A chat as it happens. The browser reconnects by itself and then gets the whole chat again. */
export function useChat(chatId: string | null) {
  const [state, dispatch] = React.useReducer(reduce, { chat: null, live: [], missing: false });
  React.useEffect(() => {
    if (!chatId) return;
    const source = new EventSource(`/api/ai/chats/${encodeURIComponent(chatId)}/events`);
    source.onmessage = (e) => dispatch(JSON.parse(e.data) as Event);
    // An answer that is not a stream (no such chat, signed out) ends it for good.
    source.onerror = () => source.readyState === EventSource.CLOSED && dispatch({ type: "missing" });
    return () => source.close();
  }, [chatId]);
  return state;
}

/** A request to the agent's routes: its answer, or an error to show. */
export async function post<T>(path: string, body: object): Promise<{ data: T; error?: never } | { data?: never; error: string }> {
  try {
    const res = await fetch(path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
    const data = (await res.json()) as T & { error?: string };
    return res.ok ? { data } : { error: data.error ?? "Something went wrong." };
  } catch {
    return { error: "Could not reach Serve. Check your connection and try again." };
  }
}
