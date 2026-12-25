import { dnsProviders, type PlainDnsProvider } from "@/lib/dns-providers";
import { Cloudflare, CloudflareError, type CfDnsRecord, type CfZone } from "./api";

/** The API addresses, replaceable for tests. */
export const plainDnsApi = (provider: PlainDnsProvider) =>
  provider === "hetzner" ? (process.env.SERVE_HETZNER_API ?? "https://api.hetzner.cloud/v1") : (process.env.SERVE_DIGITALOCEAN_API ?? "https://api.digitalocean.com/v2");

const RECORD_TTL = 300;

/** A record's name inside its zone: "@" for the zone itself. */
export function relativeName(hostname: string, zone: string) {
  const host = hostname.toLowerCase().replace(/\.$/, "");
  if (host === zone) return "@";
  if (!host.endsWith(`.${zone}`)) throw new CloudflareError(`${hostname} is not in ${zone}.`, 400);
  return host.slice(0, -zone.length - 1);
}
const fullName = (name: string, zone: string) => (name === "@" || name === "" ? zone : `${name}.${zone}`);

const zoneRow = (id: string, name: string, status = "active"): CfZone => ({ id, name, status, paused: false, name_servers: [] });
const row = (id: string, type: string, name: string, content: string, ttl: number | null, comment: string | null): CfDnsRecord => ({
  id,
  type,
  name,
  content,
  proxied: false,
  proxiable: false,
  ttl: ttl ?? 0,
  comment,
});

/**
 * A DNS provider that only keeps records. It answers the zone and record calls of the Cloudflare
 * client in the same shape, so everything built on those (domains, previews, moves between servers,
 * status pages) works with it. Tunnels, the proxy and origin certificates exist only at Cloudflare.
 */
abstract class PlainDns extends Cloudflare {
  protected abstract provider: PlainDnsProvider;

  protected async call<T>(method: string, path: string, body?: unknown): Promise<T> {
    const label = dnsProviders[this.provider].label;
    const res = await fetch(`${plainDnsApi(this.provider)}${path}`, {
      method,
      headers: { authorization: `Bearer ${this.token}`, ...(body === undefined ? {} : { "content-type": "application/json" }) },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(20000),
    });
    const text = await res.text();
    let json: { message?: string; error?: { message?: string } } = {};
    try {
      json = text ? JSON.parse(text) : {};
    } catch {
      throw new CloudflareError(`${label} returned HTTP ${res.status}`, res.status);
    }
    if (!res.ok) throw new CloudflareError(json.error?.message ?? json.message ?? `${label} returned HTTP ${res.status}`, res.status);
    return json as T;
  }

  /** Whether the token may change records: asks to delete a record that cannot exist, so nothing changes. */
  abstract canWrite(zoneId: string): Promise<boolean>;

  protected async refusedToWrite(attempt: Promise<unknown>) {
    return attempt.then(
      () => false,
      (e: unknown) => e instanceof CloudflareError && (e.status === 401 || e.status === 403),
    );
  }

  override async zone(zoneId: string): Promise<CfZone> {
    const zone = (await this.zones()).find((z) => z.id === zoneId);
    if (!zone) throw new CloudflareError("The DNS zone was not found.", 404);
    return zone;
  }
}

type HetznerAction = { id: number; status: "running" | "success" | "error"; error?: { message?: string } | null };

/** Hetzner DNS in the Cloud API. Records have no id there, so theirs is name/type/value. */
export class HetznerDns extends PlainDns {
  protected provider = "hetzner" as const;
  override label = "Hetzner";

  override async zones(): Promise<CfZone[]> {
    const zones: CfZone[] = [];
    for (let page = 1; page < 100; page++) {
      const res = await this.call<{
        zones: { id: number; name: string; authoritative_nameservers?: { delegation_status?: string } }[];
        meta?: { pagination?: { next_page: number | null } };
      }>("GET", `/zones?mode=primary&per_page=50&page=${page}`);
      // Nameservers not switched to Hetzner yet: records there have no effect.
      for (const z of res.zones)
        zones.push(zoneRow(String(z.id), z.name, ["invalid", "lame", "unregistered"].includes(z.authoritative_nameservers?.delegation_status ?? "") ? "pending" : "active"));
      if (!res.meta?.pagination?.next_page) break;
    }
    return zones;
  }

  /** Changes run in the background there: wait, so a failure is reported and the next step sees the change. */
  private async change(method: string, path: string, body?: unknown) {
    let { action } = await this.call<{ action: HetznerAction }>(method, path, body);
    for (let i = 0; action?.status === "running" && i < 40; i++) {
      await new Promise((r) => setTimeout(r, Math.min(1000, 100 * (i + 1))));
      ({ action } = await this.call<{ action: HetznerAction }>("GET", `/zones/actions/${action.id}`));
    }
    if (action?.status === "error") throw new CloudflareError(action.error?.message ?? "Hetzner could not change the record.", 422);
  }

  override async canWrite(zoneId: string) {
    return !(await this.refusedToWrite(this.call("DELETE", `/zones/${zoneId}/rrsets/_serve-write-check/TXT`)));
  }

  override async dnsRecords(zoneId: string, filter: { name?: string; type?: string } = {}): Promise<CfDnsRecord[]> {
    const { name: zone } = await this.zone(zoneId);
    const records: CfDnsRecord[] = [];
    const qs = new URLSearchParams({ per_page: "50" });
    if (filter.name) qs.set("name", relativeName(filter.name, zone));
    if (filter.type) qs.set("type", filter.type);
    for (let page = 1; page < 200; page++) {
      qs.set("page", String(page));
      const res = await this.call<{
        rrsets: { name: string; type: string; ttl: number | null; records: { value: string; comment?: string }[] }[];
        meta?: { pagination?: { next_page: number | null } };
      }>("GET", `/zones/${zoneId}/rrsets?${qs}`);
      for (const s of res.rrsets) for (const r of s.records) records.push(row(`${s.name}/${s.type}/${r.value}`, s.type, fullName(s.name, zone), r.value, s.ttl, r.comment || null));
      if (!res.meta?.pagination?.next_page) break;
    }
    return records;
  }

  private rrset(zoneId: string, name: string, type: string) {
    return `/zones/${zoneId}/rrsets/${encodeURIComponent(name)}/${type}`;
  }

  override async createDnsRecord(zoneId: string, record: Partial<CfDnsRecord>) {
    const { name: zone } = await this.zone(zoneId);
    const name = relativeName(record.name!, zone);
    const type = record.type!;
    const siblings = await this.dnsRecords(zoneId, { name: record.name, type });
    // Records of one name share a TTL: it is only set with the first one.
    await this.change("POST", `${this.rrset(zoneId, name, type)}/actions/add_records`, {
      ...(siblings.length ? {} : { ttl: RECORD_TTL }),
      records: [{ value: record.content, ...(record.comment ? { comment: record.comment } : {}) }],
    });
    return row(`${name}/${type}/${record.content}`, type, fullName(name, zone), record.content!, RECORD_TTL, record.comment ?? null);
  }

  override async updateDnsRecord(zoneId: string, recordId: string, change: Partial<CfDnsRecord>) {
    const current = await this.find(zoneId, recordId);
    if (!current) throw new CloudflareError("The DNS record was not found.", 404);
    const next = { ...current, ...change, proxied: false };
    const [name, type] = recordId.split("/");
    if (next.content !== current.content) {
      // The new address first, so the name never stops answering.
      const made = await this.createDnsRecord(zoneId, next);
      await this.deleteDnsRecord(zoneId, recordId);
      return made;
    }
    if (next.comment !== current.comment)
      await this.change("POST", `${this.rrset(zoneId, name, type)}/actions/update_records`, { records: [{ value: next.content, comment: next.comment ?? "" }] });
    return next;
  }

  private async find(zoneId: string, recordId: string) {
    const [name, type] = recordId.split("/");
    const { name: zone } = await this.zone(zoneId);
    return (await this.dnsRecords(zoneId, { name: fullName(name, zone), type })).find((r) => r.id === recordId);
  }

  override async deleteDnsRecord(zoneId: string, recordId: string) {
    const current = await this.find(zoneId, recordId);
    if (!current) throw new CloudflareError("The DNS record was not found.", 404);
    const [name, type] = recordId.split("/");
    await this.change("POST", `${this.rrset(zoneId, name, type)}/actions/remove_records`, { records: [{ value: current.content }] });
  }
}

type DoRecord = { id: number; type: string; name: string; data: string; ttl: number };

const MARK = "serve-managed";

/**
 * DigitalOcean DNS. Its records have no comment to mark the ones Serve made, so Serve writes a TXT
 * record next to each (_serve.<name>) that holds the record's id. Without it a record counts as the user's.
 */
export class DigitalOceanDns extends PlainDns {
  protected provider = "digitalocean" as const;
  override label = "DigitalOcean";

  override async zones(): Promise<CfZone[]> {
    const zones: CfZone[] = [];
    for (let page = 1; page < 100; page++) {
      const res = await this.call<{ domains: { name: string }[]; links?: { pages?: { next?: string } } }>("GET", `/domains?per_page=200&page=${page}`);
      zones.push(...res.domains.map((d) => zoneRow(d.name, d.name)));
      if (!res.links?.pages?.next) break;
    }
    return zones;
  }

  override async canWrite(zoneId: string) {
    return !(await this.refusedToWrite(this.call("DELETE", `/domains/${encodeURIComponent(zoneId)}/records/1`)));
  }

  private path = (zoneId: string) => `/domains/${encodeURIComponent(zoneId)}/records`;

  private async all(zoneId: string) {
    const records: DoRecord[] = [];
    for (let page = 1; page < 100; page++) {
      const res = await this.call<{ domain_records: DoRecord[]; links?: { pages?: { next?: string } } }>("GET", `${this.path(zoneId)}?per_page=200&page=${page}`);
      records.push(...res.domain_records);
      if (!res.links?.pages?.next) break;
    }
    return records;
  }

  /** Where a record's mark is: a name of its own, as a wildcard cannot have names below it. */
  private markName(name: string) {
    if (name === "@") return "_serve";
    return name.startsWith("*") ? `_serve-wildcard${name.slice(1)}` : `_serve.${name}`;
  }

  private marks(records: DoRecord[]) {
    const marks = new Map<number, { id: number; comment: string }>();
    for (const r of records) {
      const m = r.type === "TXT" ? new RegExp(`^"?${MARK} (\\d+) (.*?)"?$`).exec(r.data) : null;
      if (m) marks.set(Number(m[1]), { id: r.id, comment: m[2] });
    }
    return marks;
  }

  override async dnsRecords(zoneId: string, filter: { name?: string; type?: string } = {}): Promise<CfDnsRecord[]> {
    const records = await this.all(zoneId);
    const marks = this.marks(records);
    const name = filter.name ? relativeName(filter.name, zoneId) : null;
    return records
      .filter((r) => (!name || r.name === name) && (!filter.type || r.type === filter.type))
      .map((r) => row(String(r.id), r.type, fullName(r.name, zoneId), r.data, r.ttl, marks.get(r.id)?.comment ?? null));
  }

  override async createDnsRecord(zoneId: string, record: Partial<CfDnsRecord>) {
    const name = relativeName(record.name!, zoneId);
    const { domain_record: made } = await this.call<{ domain_record: DoRecord }>("POST", this.path(zoneId), {
      type: record.type,
      name,
      data: record.content,
      ttl: RECORD_TTL,
    });
    if (record.comment) {
      try {
        await this.mark(zoneId, made.id, name, record.comment);
      } catch (e) {
        // Without its mark Serve would later take the record for the user's own: take it back.
        await this.call("DELETE", `${this.path(zoneId)}/${made.id}`).catch(() => {});
        throw e;
      }
    }
    return row(String(made.id), made.type, fullName(name, zoneId), made.data, made.ttl, record.comment ?? null);
  }

  private async mark(zoneId: string, recordId: number, name: string, comment: string) {
    await this.call("POST", this.path(zoneId), { type: "TXT", name: this.markName(name), data: `${MARK} ${recordId} ${comment}`, ttl: RECORD_TTL });
  }

  override async updateDnsRecord(zoneId: string, recordId: string, change: Partial<CfDnsRecord>) {
    const records = await this.all(zoneId);
    const current = records.find((r) => String(r.id) === recordId);
    if (!current) throw new CloudflareError("The DNS record was not found.", 404);
    const old = this.marks(records).get(current.id);
    if (change.content && change.content !== current.data)
      await this.call("PUT", `${this.path(zoneId)}/${recordId}`, { type: current.type, name: current.name, data: change.content, ttl: current.ttl });
    const comment = change.comment === undefined ? (old?.comment ?? null) : change.comment;
    if (comment && comment !== old?.comment) await this.mark(zoneId, current.id, current.name, comment);
    if (old && comment !== old.comment) await this.call("DELETE", `${this.path(zoneId)}/${old.id}`);
    return row(recordId, current.type, fullName(current.name, zoneId), change.content ?? current.data, current.ttl, comment);
  }

  override async deleteDnsRecord(zoneId: string, recordId: string) {
    const mark = this.marks(await this.all(zoneId)).get(Number(recordId));
    await this.call("DELETE", `${this.path(zoneId)}/${recordId}`).catch(async (e: unknown) => {
      // Deleted by hand: its mark still goes.
      if (mark && e instanceof CloudflareError && e.status === 404) await this.call("DELETE", `${this.path(zoneId)}/${mark.id}`).catch(() => {});
      throw e;
    });
    if (mark) await this.call("DELETE", `${this.path(zoneId)}/${mark.id}`).catch(() => {});
  }
}

export const plainDnsClient = (provider: PlainDnsProvider, token: string) => (provider === "hetzner" ? new HetznerDns(token) : new DigitalOceanDns(token));
