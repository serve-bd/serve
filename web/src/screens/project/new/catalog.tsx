import * as React from "react";
import Link from "@/components/link";
import { ChevronRight, Search, ShieldAlert } from "lucide-react";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { Badge } from "@/components/ui/misc";
import { ServiceIcon } from "@/components/service-icon";
import { ReloadTemplates } from "@/components/reload-templates";
import { TemplateLogo } from "@/components/template-logo";
import type { DbEngine } from "@/lib/service-types";
import { type Props, type GitAccess, SectionTitle, starts } from "./form-parts";

export type Kind = "git" | "image" | "dockerfile" | "database" | "compose" | "stack";

const POPULAR = "Popular";

const YOURS = "Your templates";

const ENGINE_BLURB: Partial<Record<DbEngine, string>> = {
  postgres: "Relational database with strong SQL support and extensions.",
  mysql: "Relational database for web and general-purpose apps.",
  mariadb: "Relational database, a drop-in replacement for MySQL.",
  mongodb: "Document database that stores JSON-like records.",
  redis: "In-memory key-value store for caches, queues and sessions.",
  valkey: "Open source, Redis-compatible in-memory store.",
  clickhouse: "Column database for fast analytics over large data.",
  influxdb: "Time series database for metrics, sensors and events.",
};

function StartCard({ icon, title, body, onClick }: { icon: React.ReactNode; title: string; body: string; onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="group flex items-start gap-4 rounded-xl border border-line bg-surface p-5 text-left transition-[border-color,box-shadow] hover:border-line-strong hover:shadow-md"
    >
      {icon}
      <span className="flex min-w-0 flex-1 flex-col gap-1">
        <span className="text-base font-medium text-fg">{title}</span>
        <span className="text-sm leading-snug text-muted-foreground">{body}</span>
      </span>
      <ChevronRight className="mt-0.5 size-4 flex-none self-center text-faint transition-transform group-hover:translate-x-0.5" />
    </button>
  );
}

export function Catalog({ props, onStart, onTemplate }: { props: Props; onStart: (k: Kind, engine?: DbEngine, access?: GitAccess) => void; onTemplate: (id: string) => void }) {
  const [query, setQuery] = React.useState("");
  const hasCustom = props.templates.some((t) => t.custom);
  const [category, setCategory] = React.useState("All");
  const builtIn = [...new Set(props.templates.filter((t) => !t.custom).map((t) => t.category))];
  const chips = ["All", POPULAR, ...(hasCustom ? [YOURS] : []), ...builtIn];
  const q = query.trim().toLowerCase();
  const list = props.templates
    .filter((t) =>
      q
        ? `${t.name} ${t.description} ${t.category}`.toLowerCase().includes(q)
        : category === POPULAR
          ? t.popular || t.custom
          : category === YOURS
            ? t.custom
            : category === "All" || t.category === category,
    )
    .sort((a, b) => Number(b.custom) - Number(a.custom) || a.name.localeCompare(b.name));

  return (
    <div className="flex flex-col gap-8">
      <section className="flex flex-col gap-3">
        <SectionTitle title="Applications" description="Your own code or a ready-made image." />
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-3">
          {starts
            .filter((k) => k.id !== "database")
            .map((k) => (
              <StartCard
                key={k.key}
                icon={<span className="flex size-11 flex-none items-center justify-center rounded-xl bg-primary-soft text-primary [&_svg]:size-[22px]">{k.icon}</span>}
                title={k.title}
                body={k.body}
                onClick={() => onStart(k.id, undefined, k.access)}
              />
            ))}
        </div>
      </section>

      <section className="flex flex-col gap-3">
        <SectionTitle title="Databases" description="Managed for you: credentials, backups and upgrades." />
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-3">
          {props.engines.map((e) => (
            <StartCard
              key={e.engine}
              icon={<ServiceIcon type="database" engine={e.engine} size="md" />}
              title={e.label}
              body={ENGINE_BLURB[e.engine] ?? "A managed database."}
              onClick={() => onStart("database", e.engine)}
            />
          ))}
        </div>
      </section>

      <section className="flex flex-col gap-4">
        <div className="flex flex-col gap-3 sm:flex-row sm:items-end sm:justify-between">
          <div>
            <h2 className="text-base font-medium text-fg">Services</h2>
            <p className="text-sm text-muted-foreground">Ready-made apps. Review the settings after creating, then deploy.</p>
          </div>
          <div className="flex w-full items-center gap-2 sm:ml-auto sm:w-auto sm:flex-none">
            {/* Fixed-width wrapper: the select must not shrink and cut its label. */}
            <div className="w-40 flex-none sm:w-44">
              <Select
                size="sm"
                value={category}
                onValueChange={setCategory}
                options={chips.map((c) => ({ value: c, label: c === "All" ? "All services" : c }))}
                className="w-full"
              />
            </div>
            <div className="relative min-w-0 flex-1 sm:w-64 sm:flex-none">
              <Search className="pointer-events-none absolute top-1/2 left-3 size-3.5 -translate-y-1/2 text-faint" />
              <Input
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder={`Search ${props.templates.length} services`}
                className="pl-8"
                aria-label="Search services"
              />
            </div>
            <ReloadTemplates className="size-9" />
          </div>
        </div>
        {list.length ? (
          <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2 lg:grid-cols-3 2xl:grid-cols-4">
            {list.map((t) => (
              <button
                key={t.id}
                type="button"
                onClick={() => onTemplate(t.id)}
                className="group flex items-start gap-3 rounded-xl border border-line bg-surface p-3.5 text-left transition-[border-color,box-shadow] hover:border-line-strong hover:shadow-md"
              >
                <TemplateLogo id={t.id} name={t.name} iconUrl={t.iconUrl} custom={t.custom} />
                <span className="flex min-w-0 flex-col gap-0.5">
                  <span className="flex min-w-0 items-center gap-1.5">
                    <span className="truncate text-sm font-medium text-fg">{t.name}</span>
                    {t.custom && <Badge tone="info">Custom</Badge>}
                    {t.hostAccess && <ShieldAlert className="size-3.5 flex-none text-warn" aria-label="Needs host access" />}
                  </span>
                  <span className="line-clamp-2 text-xs leading-snug text-muted-foreground">{t.description || t.category}</span>
                </span>
              </button>
            ))}
          </div>
        ) : (
          <div className="rounded-xl border border-dashed border-line px-4 py-10 text-center text-sm text-muted-foreground">
            No service matches “{query}”. Paste its compose file with{" "}
            <button type="button" className="font-medium text-primary" onClick={() => onStart("compose")}>
              Docker Compose
            </button>
            {props.canManageTemplates && (
              <>
                {" "}
                or{" "}
                <Link href="/templates/new" className="font-medium text-primary">
                  add a template
                </Link>
              </>
            )}
            .
          </div>
        )}
      </section>
    </div>
  );
}
