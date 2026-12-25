/** Where backups are copied to. Anything but s3 is a server with a folder on it (see backups/remote). */
export type StorageKind = "s3" | "sftp" | "ftps" | "webdav";

export const STORAGE_KINDS: Record<Exclude<StorageKind, "s3">, { label: string; port: number; placeholder: string }> = {
  sftp: { label: "SFTP", port: 22, placeholder: "nas.example.com" },
  ftps: { label: "FTPS", port: 21, placeholder: "ftp.example.com" },
  webdav: { label: "WebDAV", port: 443, placeholder: "https://cloud.example.com/remote.php/dav/files/me" },
};

/** What to call a storage in logs and messages. */
export const storageLabel = (d: { kind?: StorageKind; bucket: string; endpoint: string }) =>
  !d.kind || d.kind === "s3" ? `S3 bucket ${d.bucket}` : `${d.bucket} on ${d.endpoint.replace(/^[a-z]+:\/\//, "").replace(/\/.*$/, "")}`;
