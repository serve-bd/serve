import { and, eq, inArray } from "drizzle-orm";
import type { AiKind, AiModel, AiPart } from "@/lib/ai";
import { UserError } from "@/server/action";
import { decrypt, encrypt } from "@/server/crypto";
import { db, schema } from "@/server/db";
import { newId } from "@/server/id";

/** What one request to an AI may carry: providers refuse more bytes, or make many pictures smaller. */
const MAX_SENT = 20;
const MAX_SENT_CHARS = 20_000_000;

/** Whether a model can look at pictures: what its provider says, else what is known by its name. */
export function seesPictures(kind: AiKind, model: Pick<AiModel, "id" | "images">): boolean {
  if (model.images !== undefined) return model.images;
  if (kind === "anthropic") return true;
  if (kind === "openai") return /^(gpt-([5-9]|4o|4\.1|4-turbo)|o3(?!-mini)|o[4-9])/.test(model.id);
  return kind === "deepseek" && (model.id === "deepseek-flash" || model.id.includes("vision"));
}

/** The browser sends JPEG only, whatever the person picked: anything else is refused. */
export function readPicture(base64: string): string {
  const bytes = Buffer.from(base64, "base64");
  if (bytes.length < 4 || bytes.readUIntBE(0, 3) !== 0xffd8ff) throw new UserError("This picture cannot be read. Try another one.");
  return bytes.toString("base64");
}

export async function savePictures(chatId: string, pictures: string[]): Promise<AiPart[]> {
  if (!pictures.length) return [];
  const rows = pictures.map((data) => ({ id: newId(), chatId, data: encrypt(data) }));
  await db.insert(schema.aiPicture).values(rows);
  return rows.map((r) => ({ type: "image", id: r.id }));
}

export async function pictureOf(chatId: string, id: string): Promise<Buffer | null> {
  const [row] = await db
    .select()
    .from(schema.aiPicture)
    .where(and(eq(schema.aiPicture.id, id), eq(schema.aiPicture.chatId, chatId)));
  return row ? Buffer.from(decrypt(row.data), "base64") : null;
}

/** The pictures that go along with a request, by id: the newest ones that fit. */
export async function picturesFor(chatId: string, ids: string[]): Promise<Map<string, string>> {
  const newest = ids.slice(-MAX_SENT).reverse();
  if (!newest.length) return new Map();
  const rows = await db
    .select()
    .from(schema.aiPicture)
    .where(and(eq(schema.aiPicture.chatId, chatId), inArray(schema.aiPicture.id, newest)));
  const out = new Map<string, string>();
  let size = 0;
  for (const id of newest) {
    const row = rows.find((r) => r.id === id);
    if (!row) continue;
    const data = decrypt(row.data);
    size += data.length;
    if (size > MAX_SENT_CHARS) break;
    out.set(id, data);
  }
  return out;
}
