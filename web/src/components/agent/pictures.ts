/** Longest side of a picture: enough to read a screenshot, and what the AI companies look at. */
const MAX_SIDE = 2000;
/** All pictures of one message together, as text: what one request to Serve may hold. */
export const MAX_CHARS = 7_500_000;

/**
 * A picture as a JPEG data URL. Drawing it again makes it small, and drops what a photo hides,
 * like the place where it was taken.
 */
export async function toJpeg(file: File): Promise<string> {
  const bitmap = await createImageBitmap(file);
  const scale = Math.min(1, MAX_SIDE / Math.max(bitmap.width, bitmap.height));
  const canvas = document.createElement("canvas");
  canvas.width = Math.max(1, Math.round(bitmap.width * scale));
  canvas.height = Math.max(1, Math.round(bitmap.height * scale));
  const c = canvas.getContext("2d")!;
  // JPEG has no see-through parts: they would turn black.
  c.fillStyle = "#fff";
  c.fillRect(0, 0, canvas.width, canvas.height);
  c.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
  bitmap.close();
  return canvas.toDataURL("image/jpeg", 0.85);
}
