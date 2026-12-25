/** Where a connected DNS account lives. The Cloudflare tables hold all of them. */
export type DnsProvider = "cloudflare" | "hetzner" | "digitalocean";

/** The providers besides Cloudflare: an API token and DNS records, no tunnels, no proxy. */
export type PlainDnsProvider = Exclude<DnsProvider, "cloudflare">;

export const dnsProviders: Record<DnsProvider, { label: string; tokenHelp: string; tokenUrl: string }> = {
  cloudflare: { label: "Cloudflare", tokenHelp: "", tokenUrl: "https://dash.cloudflare.com/profile/api-tokens" },
  hetzner: {
    label: "Hetzner",
    tokenHelp: "In the Hetzner Console, open the project that holds the DNS zones, then Security, API tokens. Choose Read & Write.",
    tokenUrl: "https://console.hetzner.com/projects",
  },
  digitalocean: {
    label: "DigitalOcean",
    tokenHelp: "In DigitalOcean, open API, Tokens. A custom token needs create, read, update and delete for domain.",
    tokenUrl: "https://cloud.digitalocean.com/account/api/tokens",
  },
};

export const plainDnsProviders: PlainDnsProvider[] = ["hetzner", "digitalocean"];
