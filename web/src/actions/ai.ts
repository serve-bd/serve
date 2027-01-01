import { type ActionResult, callAction } from "@/lib/call-action";
import type { AiModel } from "@/lib/ai";

export const addAiProvider = (input: {
  kind: "anthropic" | "openai" | "deepseek" | "ollama" | "compatible";
  name: string;
  baseUrl: string;
  /** Empty keeps the stored key when editing. */
  apiKey: string;
}) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("ai/addAiProvider", [input]);

export const updateAiProvider = (
  id: string,
  input: {
    kind: "anthropic" | "openai" | "deepseek" | "ollama" | "compatible";
    name: string;
    baseUrl: string;
    /** Empty keeps the stored key when editing. */
    apiKey: string;
  },
) => callAction<ActionResult>("ai/updateAiProvider", [id, input]);

export const setAiProviderEnabled = (id: string, enabled: boolean) => callAction<ActionResult>("ai/setAiProviderEnabled", [id, enabled]);

export const deleteAiProvider = (id: string) => callAction<ActionResult>("ai/deleteAiProvider", [id]);

/** Every model the key can use, for the picker. */
export const availableAiModels = (id: string) => callAction<ActionResult<AiModel[]>>("ai/availableAiModels", [id]);

export const setAiModels = (
  id: string,
  input: {
    id: string;
    label: string;
    context: number;
    price: {
      input: number;
      cached: number;
      cacheWrite: number;
      output: number;
      long?: {
        over: number;
        input: number;
        cached: number;
        cacheWrite: number;
        output: number;
      };
    } | null;
    maxOutput?: number;
    adaptive?: boolean;
    effort?: boolean;
    images?: boolean;
  }[],
) => callAction<ActionResult>("ai/setAiModels", [id, input]);

export const saveAiSettings = (input: { providerId: string | null; model: string | null; monthlyLimit: number | null }) => callAction<ActionResult>("ai/saveAiSettings", [input]);

export const myAiChats = () =>
  callAction<
    ActionResult<
      {
        id: string;
        title: string;
        updatedAt: Date;
      }[]
    >
  >("ai/myAiChats", []);

export const renameAiChat = (chatId: string, title: string) => callAction<ActionResult>("ai/renameAiChat", [chatId, title]);

export const deleteAiChat = (chatId: string) => callAction<ActionResult>("ai/deleteAiChat", [chatId]);
