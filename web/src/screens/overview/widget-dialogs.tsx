import * as React from "react";
import {
  Activity,
  AlertTriangle,
  ArrowUpCircle,
  Blocks,
  Box,
  Bug,
  CalendarClock,
  CalendarDays,
  ChartLine,
  Columns2,
  Cpu,
  DatabaseBackup,
  Flame,
  Gauge,
  Globe,
  Hammer,
  HardDrive,
  HeartPulse,
  History,
  Link2,
  Plus,
  Rocket,
  Server,
  ShieldCheck,
  Siren,
  Sparkles,
  StickyNote,
  Sun,
  Timer,
  X,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogBody, DialogContent, DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { Field } from "@/components/ui/field";
import { Input, Textarea } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { ACTIVITY_WEEKS, TRAFFIC_HOURS, type Widget, WIDGET_GROUPS, WIDGETS, type WidgetType, widgetSchema } from "@/lib/dashboard";
import { cn } from "@/lib/utils";
import type { Choices } from "./edit-rows";

const ICONS: Record<string, React.ComponentType<{ className?: string }>> = {
  Sun,
  Gauge,
  AlertTriangle,
  Rocket,
  CalendarDays,
  Blocks,
  Box,
  Server,
  Activity,
  Link2,
  StickyNote,
  Globe,
  Hammer,
  Timer,
  ArrowUpCircle,
  HeartPulse,
  Siren,
  DatabaseBackup,
  CalendarClock,
  ShieldCheck,
  Bug,
  ChartLine,
  Cpu,
  Flame,
  HardDrive,
  Sparkles,
  History,
};

export const WidgetIcon = ({ type, className }: { type: WidgetType; className?: string }) => {
  const Icon = ICONS[WIDGETS[type].icon] ?? Box;
  return <Icon className={className} />;
};

export function AddWidgetDialog({
  open,
  inner,
  onOpenChange,
  onPick,
}: {
  open: boolean;
  inner: boolean;
  onOpenChange: (o: boolean) => void;
  onPick: (type: WidgetType | "row") => void;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent size="lg">
        <DialogHeader title="Add to this column" description="Pick a widget. You can change its look in its settings afterwards." />
        <DialogBody>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            {!inner && (
              <button
                type="button"
                onClick={() => onPick("row")}
                className="flex items-start gap-3 rounded-xl border border-dashed border-line-strong bg-surface p-3 text-left transition-colors hover:border-fg/30 hover:bg-hover/60 focus-visible:border-primary focus-visible:outline-none sm:col-span-2"
              >
                <span className="flex size-8 flex-none items-center justify-center rounded-lg bg-sunken text-fg-2">
                  <Columns2 className="size-4" />
                </span>
                <span className="flex min-w-0 flex-col gap-0.5">
                  <span className="text-sm font-medium text-fg">Row</span>
                  <span className="text-xs leading-relaxed text-muted-foreground">Split this column into smaller columns, to put small widgets side by side.</span>
                </span>
              </button>
            )}
            {WIDGET_GROUPS.map((g) => (
              <React.Fragment key={g.title}>
                <h3 className="mt-3 text-xs font-medium text-muted-foreground first:mt-0 sm:col-span-2">{g.title}</h3>
                {g.types.map((type) => (
                  <button
                    key={type}
                    type="button"
                    onClick={() => onPick(type)}
                    className="flex items-start gap-3 rounded-xl border border-line bg-surface p-3 text-left transition-colors hover:border-line-strong hover:bg-hover/60 focus-visible:border-primary focus-visible:outline-none"
                  >
                    <span className="flex size-8 flex-none items-center justify-center rounded-lg bg-sunken text-fg-2">
                      <WidgetIcon type={type} className="size-4" />
                    </span>
                    <span className="flex min-w-0 flex-col gap-0.5">
                      <span className="text-sm font-medium text-fg">{WIDGETS[type].name}</span>
                      <span className="text-xs leading-relaxed text-muted-foreground">{WIDGETS[type].description}</span>
                    </span>
                  </button>
                ))}
              </React.Fragment>
            ))}
          </div>
        </DialogBody>
      </DialogContent>
    </Dialog>
  );
}

function Segmented<T extends string | number>({ value, options, onChange, label }: { value: T; options: { value: T; label: string }[]; onChange: (v: T) => void; label: string }) {
  return (
    <div role="radiogroup" aria-label={label} className="flex w-fit items-center rounded-lg border border-line bg-surface-2 p-0.5">
      {options.map((o) => (
        <button
          key={String(o.value)}
          type="button"
          role="radio"
          aria-checked={value === o.value}
          onClick={() => onChange(o.value)}
          className={cn("h-7 rounded-md px-3 text-sm font-medium transition-colors", value === o.value ? "bg-surface text-fg" : "text-muted-foreground hover:text-fg")}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

/** One setting: its name on the left, its control on the right. */
function SettingRow({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <label className="flex min-h-12 items-center justify-between gap-4 text-sm font-medium text-fg">
      {label}
      {children}
    </label>
  );
}

const PRESET_LINKS = [
  { label: "Projects", href: "/projects" },
  { label: "Servers", href: "/servers" },
  { label: "Templates", href: "/templates" },
  { label: "Domains", href: "/domains" },
  { label: "Monitoring", href: "/monitoring" },
  { label: "Activity", href: "/activity" },
  { label: "Account", href: "/account" },
];

export function WidgetSettings({ widget, projects, services, servers, onClose, onSave }: { widget: Widget; onClose: () => void; onSave: (w: Widget) => void } & Choices) {
  const [draft, setDraft] = React.useState<Widget>(widget);
  const [error, setError] = React.useState<string | null>(null);
  const meta = WIDGETS[widget.type];
  const set = (patch: Partial<Widget>) => setDraft((d) => ({ ...d, ...patch }));
  const setOption = (patch: Partial<Widget["options"]>) => setDraft((d) => ({ ...d, options: { ...d.options, ...patch } }));
  const links = draft.options.links ?? [];
  // Text while typing, so the field can be emptied; made a number in range on save.
  const [rows, setRows] = React.useState(String(widget.limit ?? meta.limit?.default ?? ""));
  /** Projects widget: the ticked projects, or null for all of them. */
  const picked = widget.type === "projects" ? (draft.options.projectIds ?? null) : null;

  const save = () => {
    const n = Math.round(Number(rows));
    const clean: Widget = {
      ...draft,
      limit: meta.limit && n > 0 ? Math.min(meta.limit.max, n) : undefined,
      title: draft.title?.trim() || undefined,
      options: { ...draft.options, links: draft.options.links?.filter((l) => l.label.trim() || l.href.trim()) },
    };
    if (picked && !picked.length) {
      setError("Tick at least one project");
      return;
    }
    const parsed = widgetSchema.safeParse(clean);
    if (!parsed.success) {
      setError(parsed.error.issues[0]?.message ?? "Check the values");
      return;
    }
    onSave(parsed.data as Widget);
  };

  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent size="md">
        <DialogHeader title={`${meta.name} settings`} />
        <DialogBody>
          <Field label="Title" optional>
            <Input
              value={draft.title ?? ""}
              placeholder={widget.type === "project" || widget.type === "server" || widget.type === "service" ? `The ${widget.type}'s name` : meta.name}
              onChange={(e) => set({ title: e.target.value })}
              maxLength={60}
            />
          </Field>

          {widget.type === "projects" && (
            <div className="flex flex-col gap-2">
              <span className="text-sm font-medium">Show</span>
              <Segmented
                label="Show"
                value={picked ? "picked" : "all"}
                options={[
                  { value: "all", label: "All projects" },
                  { value: "picked", label: "Pick projects" },
                ]}
                onChange={(v) => setOption({ projectIds: v === "all" ? undefined : (picked ?? []) })}
              />
              {picked && (
                <div className="max-h-56 divide-y divide-line overflow-y-auto rounded-lg border border-line scrollbar-thin">
                  {projects.map((p) => (
                    <label key={p.id} className="flex cursor-pointer items-center gap-3 px-3 py-2 text-sm text-fg transition-colors hover:bg-hover/60">
                      <Checkbox
                        checked={picked.includes(p.id)}
                        onCheckedChange={(on) => {
                          setError(null);
                          setOption({ projectIds: on ? [...picked, p.id] : picked.filter((id) => id !== p.id) });
                        }}
                      />
                      <span className="min-w-0 truncate">{p.name}</span>
                    </label>
                  ))}
                  {!projects.length && <p className="px-3 py-2 text-sm text-muted-foreground">No projects yet.</p>}
                </div>
              )}
            </div>
          )}
          {widget.type === "project" && (
            <Field label="Project">
              <Select
                value={draft.options.projectId ?? null}
                onValueChange={(v) => setOption({ projectId: v })}
                options={projects.map((p) => ({ value: p.id, label: p.name }))}
                placeholder="Pick a project"
              />
            </Field>
          )}
          {widget.type === "server" && (
            <Field label="Server">
              <Select
                value={draft.options.serverId ?? null}
                onValueChange={(v) => setOption({ serverId: v })}
                options={servers.map((s) => ({ value: s.id, label: s.name }))}
                placeholder="Pick a server"
              />
            </Field>
          )}
          {widget.type === "service" && (
            <Field label="Service">
              <Select
                value={draft.options.serviceId ?? null}
                onValueChange={(v) => setOption({ serviceId: v })}
                options={services.map((s) => ({ value: s.id, label: s.name }))}
                placeholder="Pick a service"
              />
            </Field>
          )}
          {widget.type === "traffic" && (
            <>
              <Field label="Project">
                <Select
                  value={draft.options.projectId ?? "all"}
                  onValueChange={(v) => setOption({ projectId: v === "all" ? undefined : v })}
                  options={[{ value: "all", label: "All projects" }, ...projects.map((p) => ({ value: p.id, label: p.name }))]}
                />
              </Field>
              <Field label="Period">
                <Segmented
                  label="Period"
                  value={draft.options.hours ?? TRAFFIC_HOURS[0]}
                  options={TRAFFIC_HOURS.map((n) => ({ value: n as number, label: n === 24 ? "24 hours" : `${n / 24} days` }))}
                  onChange={(v) => setOption({ hours: v })}
                />
              </Field>
            </>
          )}
          {widget.type === "activity" && (
            <Field label="Period">
              <Segmented
                label="Period"
                value={draft.options.weeks ?? 26}
                options={ACTIVITY_WEEKS.map((n) => ({ value: n, label: n === 52 ? "1 year" : `${n} weeks` }))}
                onChange={(v) => setOption({ weeks: v })}
              />
            </Field>
          )}
          {widget.type === "note" && (
            <Field label="Note" description="Plain text. Only you see it.">
              <Textarea
                rows={6}
                value={draft.options.text ?? ""}
                onChange={(e) => setOption({ text: e.target.value })}
                maxLength={4000}
                placeholder="Things to check, a deploy checklist, anything."
              />
            </Field>
          )}
          {widget.type === "shortcuts" && (
            <Field label="Links" description="A path inside Serve, like /servers, or a full web address.">
              <div className="flex flex-col gap-2">
                {links.map((l, i) => (
                  <div key={i} className="flex gap-2">
                    <Input
                      aria-label="Name"
                      value={l.label}
                      placeholder="Name"
                      className="w-[38%]"
                      maxLength={40}
                      onChange={(e) => setOption({ links: links.map((x, j) => (j === i ? { ...x, label: e.target.value } : x)) })}
                    />
                    <Input
                      aria-label="Address"
                      value={l.href}
                      placeholder="https://… or /servers"
                      onChange={(e) => setOption({ links: links.map((x, j) => (j === i ? { ...x, href: e.target.value } : x)) })}
                    />
                    <Button variant="ghost" size="icon" title="Remove link" onClick={() => setOption({ links: links.filter((_, j) => j !== i) })}>
                      <X />
                    </Button>
                  </div>
                ))}
                <div className="flex flex-wrap items-center gap-1.5">
                  <Button size="xs" onClick={() => setOption({ links: [...links, { label: "", href: "" }] })} disabled={links.length >= 16}>
                    <Plus /> Add link
                  </Button>
                  {PRESET_LINKS.filter((p) => !links.some((l) => l.href === p.href)).map((p) => (
                    <button
                      key={p.href}
                      type="button"
                      disabled={links.length >= 16}
                      onClick={() => setOption({ links: [...links, p] })}
                      className="h-7 rounded-lg border border-dashed border-line-strong px-2 text-xs text-muted-foreground transition-colors hover:border-fg/30 hover:text-fg"
                    >
                      + {p.label}
                    </button>
                  ))}
                </div>
              </div>
            </Field>
          )}

          <div className="divide-y divide-line border-t border-line">
            {meta.limit && picked === null && (
              <SettingRow label="Rows">
                <Input type="number" min={1} max={meta.limit.max} className="h-8 w-18" value={rows} onChange={(e) => setRows(e.target.value)} />
              </SettingRow>
            )}
            <SettingRow label="Card around it">
              <Switch checked={draft.frame === "card"} onCheckedChange={(v) => set({ frame: v ? "card" : "plain" })} />
            </SettingRow>
            <SettingRow label="Stretch to the column's height">
              <Switch checked={draft.fill} onCheckedChange={(v) => set({ fill: v })} />
            </SettingRow>
          </div>
          {error && <p className="text-xs text-bad">{error}</p>}
        </DialogBody>
        <DialogFooter>
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" onClick={save}>
            Save
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
