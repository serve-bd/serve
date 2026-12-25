import { sh } from "./ssh";

/* Shell scripts that change ~/.ssh/authorized_keys on a server. */

/** "<type> <base64>" of a public key line: what identifies it in authorized_keys. */
export const keyBlob = (publicKey: string) => publicKey.trim().split(/\s+/).slice(0, 2).join(" ");

const FILE = `f="$HOME/.ssh/authorized_keys"; if [ -L "$f" ]; then f=$(readlink -f "$f"); fi`;

/** Adds the new key, with the restrictions (from="…" and the like) the old key's line has. */
export function addKeyScript(oldKey: string, newKey: string) {
  return `set -eu
umask 077
mkdir -p "$HOME/.ssh"
${FILE}
touch "$f"
if grep -qF ${sh(keyBlob(newKey))} "$f"; then exit 0; fi
opts=$(awk -v k=${sh(keyBlob(oldKey))} '!/^[ \\t]*#/ { i = index($0, k); if (i) { print substr($0, 1, i - 1); exit } }' "$f")
if [ -s "$f" ] && [ -n "$(tail -c 1 "$f")" ]; then echo >> "$f"; fi
printf '%s%s\\n' "$opts" ${sh(newKey.trim())} >> "$f"`;
}

/** Takes a key out. With `keep`, only while that key is in the file, so nobody is locked out. */
export function removeKeyScript(key: string, keep?: string) {
  const has = (file: string) => (keep ? `grep -qF ${sh(keyBlob(keep))} "${file}"` : "true");
  // Written next to the file and moved over it: a full disk never leaves a cut-off file.
  return `set -eu
${FILE}
[ -f "$f" ] || exit 0
grep -qF ${sh(keyBlob(key))} "$f" || exit 0
${has("$f")}
t="$f.serve-$$"
trap 'rm -f "$t"' EXIT
cp -p "$f" "$t"
{ grep -vF ${sh(keyBlob(key))} "$f" || [ $? -eq 1 ]; } > "$t"
${has("$t")}
mv "$t" "$f"`;
}
