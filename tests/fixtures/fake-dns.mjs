// Fake Hetzner and DigitalOcean DNS APIs in memory: node fake-dns.mjs <port>, or import { fakeDns }.
import http from "node:http";
export function fakeDns({ hetzner = ["example.com"], digitalocean = ["example.org"], readonly = false } = {}) {
  const rr = new Map();
  let recs = [],
    next = 100,
    actions = 0;
  const log = [];
  const zid = (n) => hetzner.indexOf(n) + 1;
  const server = http.createServer(async (req, res) => {
    let raw = "";
    for await (const c of req) raw += c;
    const body = raw ? JSON.parse(raw) : {};
    const u = new URL(req.url, "http://x"),
      p = u.pathname,
      m = req.method;
    const send = (s, j) => {
      res.writeHead(s, { "content-type": "application/json" });
      res.end(j === undefined ? "" : JSON.stringify(j));
    };
    log.push(`${m} ${p}`);
    if (!/^Bearer good/.test(req.headers.authorization ?? ""))
      return send(
        401,
        p.startsWith("/h/") ? { error: { code: "unauthorized", message: "unable to authenticate" } } : { id: "unauthorized", message: "Unable to authenticate you" },
      );
    if ((readonly || /readonly/.test(req.headers.authorization)) && m !== "GET") return send(403, { message: "read only", error: { message: "read only" } });
    let x;
    if (p === "/h/zones")
      return send(200, {
        zones: hetzner.map((n) => ({ id: zid(n), name: n, authoritative_nameservers: { delegation_status: n.startsWith("lame") ? "lame" : "valid" } })),
        meta: { pagination: { next_page: null } },
      });
    if ((x = /^\/h\/zones\/actions\/(\d+)$/.exec(p))) return send(200, { action: { id: +x[1], status: "success" } });
    if ((x = /^\/h\/zones\/(\d+)\/rrsets$/.exec(p))) {
      const n = u.searchParams.get("name"),
        t = u.searchParams.get("type");
      return send(200, {
        rrsets: [...rr.values()].filter((r) => r.zone === Number(x[1]) && (!n || r.name === n) && (!t || r.type === t)),
        meta: { pagination: { next_page: null } },
      });
    }
    if ((x = /^\/h\/zones\/(\d+)\/rrsets\/([^/]+)\/([A-Z]+)(?:\/actions\/(\w+))?$/.exec(p))) {
      const name = decodeURIComponent(x[2]),
        key = `${x[1]} ${name} ${x[3]}`;
      let set = rr.get(key);
      if (x[4] === "add_records") {
        if (set && body.ttl && body.ttl !== set.ttl) return send(422, { error: { message: "ttl mismatch" } });
        if (set?.records.some((r) => body.records.some((b) => b.value === r.value))) return send(409, { error: { message: "duplicate" } });
        if (!set) rr.set(key, (set = { zone: +x[1], name, type: x[3], ttl: body.ttl ?? 3600, records: [] }));
        set.records.push(...body.records);
      } else {
        if (!set) return send(404, { error: { message: "rrset not found" } });
        if (x[4] === "remove_records") {
          set.records = set.records.filter((r) => !body.records.some((b) => b.value === r.value));
          if (!set.records.length) rr.delete(key);
        }
        if (x[4] === "update_records") for (const b of body.records) set.records.find((r) => r.value === b.value).comment = b.comment;
      }
      return send(201, { action: { id: ++actions, status: "running" } });
    }
    if (p === "/d/domains") return send(200, { domains: digitalocean.map((name) => ({ name })), links: {} });
    if ((x = /^\/d\/domains\/([^/]+)\/records(?:\/(\d+))?$/.exec(p))) {
      const z = x[1],
        t = u.searchParams.get("type");
      if (!digitalocean.includes(z)) return send(404, { message: "no zone" });
      if (!x[2] && m === "GET") {
        // Two per page, to exercise paging.
        const all = recs.filter((r) => r.z === z && (!t || r.type === t)),
          pg = +(u.searchParams.get("page") ?? 1);
        return send(200, { domain_records: all.slice((pg - 1) * 2, pg * 2), links: all.length > pg * 2 ? { pages: { next: "x" } } : {} });
      }
      if (m === "POST") {
        const r = { z, id: next++, ...body };
        recs.push(r);
        return send(201, { domain_record: r });
      }
      const r = recs.find((r) => r.z === z && r.id === Number(x[2]));
      if (!r) return send(404, { id: "not_found", message: "not found" });
      if (m === "DELETE") {
        recs = recs.filter((o) => o !== r);
        return send(204);
      }
      Object.assign(r, body);
      return send(200, { domain_record: r });
    }
    send(404, { message: "?", error: { message: "?" } });
  });
  return {
    server,
    log,
    hetzner: () => [...rr.values()].flatMap((s) => s.records.map((r) => `${s.name} ${s.type} ${r.value} ${r.comment ?? ""}`.trim())),
    digitalocean: () => recs.map((r) => `${r.name} ${r.type} ${r.data}`),
  };
}
