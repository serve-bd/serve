import type { PlainDnsProvider } from "@/lib/dns-providers";

/** What the hook needs, written next to it for one run. Zones are by the name certbot asks for. */
export type DnsHookConfig = { provider: PlainDnsProvider; api: string; token: string; zones: Record<string, { id: string; name: string }>; wait: number };

/**
 * Certbot's DNS check at Hetzner or DigitalOcean: certbot runs this to add the TXT record it asks
 * for, and again to remove it. It uses only what the certbot image has, so no other image is needed.
 * A certificate for example.com and *.example.com needs two values under one name: each is added
 * beside the other.
 */
export const DNS_HOOK = `import json, os, sys, time, urllib.error, urllib.parse, urllib.request

action, path = sys.argv[1], sys.argv[2]
cfg = json.load(open(path))
domain = os.environ["CERTBOT_DOMAIN"]
value = os.environ["CERTBOT_VALIDATION"]
zone = cfg["zones"][domain]
host = "_acme-challenge." + domain
name = host[: -len(zone["name"]) - 1]


def call(method, url, body=None):
    req = urllib.request.Request(
        cfg["api"] + url,
        method=method,
        data=None if body is None else json.dumps(body).encode(),
        headers={"Authorization": "Bearer " + cfg["token"], "Content-Type": "application/json", "User-Agent": "serve"},
    )
    try:
        with urllib.request.urlopen(req, timeout=30) as res:
            raw = res.read()
            return json.loads(raw) if raw else {}
    except urllib.error.HTTPError as e:
        sys.exit("DNS provider answered %s: %s" % (e.code, e.read().decode(errors="replace")[:300]))


def hetzner():
    base = "/zones/%s/rrsets/%s/TXT/actions/" % (zone["id"], urllib.parse.quote(name, safe=""))
    record = {"records": [{"value": json.dumps(value)}]}
    done = call("POST", base + ("add_records" if action == "auth" else "remove_records"), record).get("action") or {}
    for _ in range(60):
        if done.get("status") != "running":
            break
        time.sleep(1)
        done = call("GET", "/zones/actions/%s" % done["id"])["action"]
    if done.get("status") == "error":
        sys.exit("Hetzner could not change the record: %s" % (done.get("error") or {}).get("message"))


def digitalocean():
    base = "/domains/%s/records" % urllib.parse.quote(zone["name"])
    if action == "auth":
        call("POST", base, {"type": "TXT", "name": name, "data": value, "ttl": 60})
        return
    page = 1
    while page:
        res = call("GET", base + "?type=TXT&per_page=200&page=%d" % page)
        for r in res["domain_records"]:
            if r["type"] == "TXT" and r["name"] == name and r["data"].strip('"') == value:
                call("DELETE", base + "/%s" % r["id"])
                return
        page = page + 1 if ((res.get("links") or {}).get("pages") or {}).get("next") else 0


{"hetzner": hetzner, "digitalocean": digitalocean}[cfg["provider"]]()
# The nameservers need a moment: wait once, after the last record.
if action == "auth" and os.environ.get("CERTBOT_REMAINING_CHALLENGES", "0") == "0":
    time.sleep(cfg["wait"])
`;
