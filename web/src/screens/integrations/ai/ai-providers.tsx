import * as React from "react";
import Link from "@/components/link";
import { BrainCircuit, ListChecks, MessageSquare, MoreHorizontal, Pencil, Plus, Trash2 } from "lucide-react";
import useSWR from "swr";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { Button, buttonVariants } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { useConfirm } from "@/components/ui/confirm";
import { Dialog, DialogBody, DialogClose, DialogContent, DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { Field } from "@/components/ui/field";
import { Input, InputGroup } from "@/components/ui/input";
import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { Card, CardBody, CardFooter, CardHeader, EmptyState, Skeleton } from "@/components/ui/misc";
import { Select } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { useAction } from "@/hooks/use-action";
import { AI_KINDS, type AiKind, type AiModel, aiKindLabel, formatCost, formatTokens, ownAddress } from "@/lib/ai";
import { addAiProvider, availableAiModels, deleteAiProvider, saveAiSettings, setAiModels, setAiProviderEnabled, updateAiProvider } from "@/actions/ai";
import type { aiSettingsProps } from "@/lib/api-types";

type Props = Awaited<ReturnType<typeof aiSettingsProps>>;
type Provider = Props["providers"][number];

export function AiProviders({ providers, settings, people }: Props) {
  const [editing, setEditing] = React.useState<Provider | "new" | null>(null);
  const [picking, setPicking] = React.useState<Provider | null>(null);
  const add = (
    <Button variant="primary" size="sm" onClick={() => setEditing("new")}>
      <Plus /> Add provider
    </Button>
  );
  return (
    <>
      <PageHeader title="AI providers" actions={providers.length ? add : undefined} />
      <PageBody className="flex flex-col gap-6">
        <Card>
          {providers.length ? (
            <div className="divide-y divide-line">
              {providers.map((p) => (
                <ProviderRow key={p.id} provider={p} onEdit={() => setEditing(p)} onPick={() => setPicking(p)} />
              ))}
            </div>
          ) : (
            <EmptyState
              icon={<BrainCircuit />}
              title="No AI provider yet"
              description="Add your organization's own API key. Everyone whose role allows it can then use the agent, and you pay the provider directly."
              action={add}
            />
          )}
        </Card>
        {providers.length > 0 && <Settings key={JSON.stringify(settings)} providers={providers} settings={settings} people={people} />}
        <Card>
          <CardHeader title="What the provider sees" />
          <CardBody className="flex flex-col gap-2 text-sm leading-relaxed text-muted-foreground">
            <p>The agent sends your messages, your pictures and what it looks up to the provider: names, settings, logs and command output.</p>
            <p>
              Serve removes the secrets it stores, like variables marked secret and database passwords. A secret that Serve does not know, such as a customer&apos;s token printed
              in a log or shown in a picture, can get through.
            </p>
            <p>Logs can hold text written by strangers. Strong models are better at ignoring instructions hidden in it, and every change still waits for a person.</p>
          </CardBody>
        </Card>
      </PageBody>
      {editing && <ProviderDialog key={editing === "new" ? "new" : editing.id} provider={editing === "new" ? null : editing} onClose={() => setEditing(null)} />}
      {picking && <ModelsDialog key={picking.id} provider={picking} onClose={() => setPicking(null)} />}
    </>
  );
}

function ProviderRow({ provider: p, onEdit, onPick }: { provider: Provider; onEdit: () => void; onPick: () => void }) {
  const confirm = useConfirm();
  const toggle = useAction(setAiProviderEnabled);
  const remove = useAction(deleteAiProvider);
  return (
    <div className="flex items-center gap-4 px-4 py-3.5">
      <div className="min-w-0 flex-1">
        <p className="truncate text-sm font-medium">{p.name}</p>
        <p className="truncate text-[13px] text-muted-foreground">
          {p.name !== aiKindLabel(p.kind) && p.kind !== "compatible" && `${aiKindLabel(p.kind)} · `}
          {p.baseUrl && `${p.baseUrl} · `}
          {p.models.map((m) => m.label).join(", ") || "No models picked"}
        </p>
      </div>
      <Switch checked={p.enabled} disabled={toggle.pending} onCheckedChange={(v) => void toggle.run(p.id, v)} aria-label={`Use ${p.name}`} />
      <Menu>
        <MenuTrigger render={<Button size="icon-sm" variant="ghost" aria-label={`Actions for ${p.name}`} />}>
          <MoreHorizontal />
        </MenuTrigger>
        <MenuContent>
          <MenuItem onClick={onPick}>
            <ListChecks /> Choose models
          </MenuItem>
          <MenuItem onClick={onEdit}>
            <Pencil /> Edit
          </MenuItem>
          <MenuSeparator />
          <MenuItem
            danger
            onClick={async () => {
              if (
                await confirm({
                  title: `Remove ${p.name}?`,
                  description: "Serve forgets the key. Chats stay, and can go on with another model. To cancel the key itself, delete it at the provider.",
                  confirmLabel: "Remove",
                  danger: true,
                })
              )
                void remove.run(p.id);
            }}
          >
            <Trash2 /> Remove
          </MenuItem>
        </MenuContent>
      </Menu>
    </div>
  );
}

const keyOf = (providerId: string | null, model: string | null) => JSON.stringify([providerId, model]);

function Settings({ providers, settings, people }: Pick<Props, "providers" | "settings" | "people">) {
  const options = providers.filter((p) => p.enabled).flatMap((p) => p.models.map((m) => ({ value: keyOf(p.id, m.id), label: m.label, description: p.name })));
  const saved = keyOf(settings.providerId, settings.model);
  // Without a choice of your own, a new chat takes the first model.
  const start = options.some((o) => o.value === saved) ? saved : (options[0]?.value ?? null);
  const [model, setModel] = React.useState(start);
  const [limit, setLimit] = React.useState(settings.monthlyLimit === null ? "" : String(settings.monthlyLimit));
  const save = useAction(saveAiSettings);
  const amount = limit.trim() === "" ? null : Number(limit);
  const valid = amount === null || (Number.isFinite(amount) && amount >= 0);
  const spent = people.reduce((n, p) => n + p.cost, 0);
  const unpriced = people.some((p) => p.unpriced);
  return (
    <>
      <Card>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            const [providerId, id] = model ? (JSON.parse(model) as [string, string]) : [null, null];
            void save.run({ providerId, model: id, monthlyLimit: amount });
          }}
        >
          <CardHeader
            title="Agent"
            actions={
              <Link href="/agent" className={buttonVariants({ size: "sm" })}>
                <MessageSquare /> Open
              </Link>
            }
          />
          <CardBody className="grid gap-4 py-4 sm:grid-cols-2">
            <Field label="Model for new chats">
              <Select value={model} onValueChange={setModel} options={options} placeholder="No models" disabled={!options.length} />
            </Field>
            <Field label="Monthly limit" optional>
              <InputGroup prefix="$">
                <Input inputMode="decimal" value={limit} onChange={(e) => setLimit(e.target.value)} placeholder="No limit" aria-invalid={!valid} />
              </InputGroup>
            </Field>
          </CardBody>
          <CardFooter>
            <Button type="submit" variant="primary" size="sm" className="ml-auto" loading={save.pending} disabled={!valid || (model === start && amount === settings.monthlyLimit)}>
              Save
            </Button>
          </CardFooter>
        </form>
      </Card>
      {people.length > 0 && (
        <Card>
          <CardHeader
            title="Used this month"
            description="Counted by Serve from list prices. The provider's bill is the exact one."
            actions={<span className="text-sm font-medium tabular-nums">{formatCost(spent)}</span>}
          />
          <ul className="divide-y divide-line">
            {people.map((p) => (
              <li key={p.userId ?? "gone"} className="flex items-center gap-4 px-4 py-2.5 text-sm">
                <span className="min-w-0 flex-1 truncate">{p.name ?? "Deleted account"}</span>
                <span className="text-muted-foreground tabular-nums">{formatTokens(p.tokens)} tokens</span>
                <span className="w-24 text-right tabular-nums">{p.unpriced && !p.cost ? "No price" : formatCost(p.cost)}</span>
              </li>
            ))}
          </ul>
          {unpriced && <p className="border-t px-4 py-2.5 text-[13px] text-muted-foreground">Some models have no price, so their cost is missing here. Set it in Choose models.</p>}
        </Card>
      )}
    </>
  );
}

function ProviderDialog({ provider, onClose }: { provider: Provider | null; onClose: () => void }) {
  const [form, setForm] = React.useState({
    kind: provider?.kind ?? ("anthropic" as AiKind),
    name: provider?.name ?? "Anthropic",
    baseUrl: provider?.baseUrl ?? "",
    apiKey: "",
  });
  const set = (p: Partial<typeof form>) => setForm((f) => ({ ...f, ...p }));
  const save = useAction(() => (provider ? updateAiProvider(provider.id, form) : addAiProvider(form).then((r) => (r.ok ? { ok: true as const, data: null } : r))), {
    onSuccess: onClose,
  });
  const kind = AI_KINDS.find((k) => k.value === form.kind);
  const other = ownAddress(form.kind);
  const ollama = form.kind === "ollama";
  const keeps = !!provider?.hasKey && (provider.baseUrl ?? "") === form.baseUrl.replace(/\/+$/, "");
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void save.run();
          }}
        >
          <DialogHeader title={provider ? `Edit ${provider.name}` : "Add AI provider"} />
          <DialogBody className="flex flex-col gap-4">
            {!provider && (
              <Field label="Provider">
                <Select
                  value={form.kind}
                  onValueChange={(v) => {
                    const was = aiKindLabel(form.kind);
                    // The name follows the provider until somebody writes their own.
                    set({ kind: v as AiKind, name: !form.name || form.name === was ? (v === "compatible" ? "" : aiKindLabel(v)) : form.name });
                  }}
                  options={AI_KINDS.map(({ value, label, description }) => ({ value, label, description }))}
                />
              </Field>
            )}
            {(other || provider) && (
              <Field label="Name">
                <Input value={form.name} onChange={(e) => set({ name: e.target.value })} placeholder="OpenRouter" maxLength={60} />
              </Field>
            )}
            {other && (
              <Field
                label="Address"
                description={
                  ollama
                    ? "The address Serve can reach. Not localhost: Serve runs in its own container. Ollama must listen there (OLLAMA_HOST=0.0.0.0). Keep the port closed to the internet: Ollama has no password."
                    : "The base address of OpenAI's chat API. The model must be able to call tools."
                }
              >
                <Input
                  value={form.baseUrl}
                  onChange={(e) => set({ baseUrl: e.target.value })}
                  placeholder={ollama ? "http://192.168.1.20:11434" : "https://openrouter.ai/api/v1"}
                  className="font-mono text-sm"
                  spellCheck={false}
                />
              </Field>
            )}
            <Field
              label="API key"
              optional={other}
              description={
                keeps ? (
                  "Leave empty to keep the saved key."
                ) : kind?.keyUrl ? (
                  <>
                    Create one at{" "}
                    <a href={kind.keyUrl} target="_blank" rel="noreferrer" className="underline underline-offset-4 hover:text-fg">
                      {new URL(kind.keyUrl).host}
                    </a>
                    . Set a spending limit there too.
                  </>
                ) : undefined
              }
            >
              <Input
                type="password"
                autoComplete="off"
                autoFocus={!provider}
                value={form.apiKey}
                onChange={(e) => set({ apiKey: e.target.value })}
                placeholder={keeps ? "••••••••" : ""}
                className="font-mono text-sm"
              />
            </Field>
            {ollama && (
              <p className="text-[13px] leading-relaxed text-muted-foreground">
                Pick a model that can use tools. Start Ollama with OLLAMA_CONTEXT_LENGTH=64000: with its small default it forgets the start of a chat without telling you. Small
                models make more mistakes, so read their changes with care.
              </p>
            )}
            {form.kind === "anthropic" && !provider && (
              <p className="text-[13px] leading-relaxed text-muted-foreground">
                Claude Opus 5.6 needs an Anthropic account that keeps data for 30 days. If yours keeps none, choose Claude Opus 5.5 after adding.
              </p>
            )}
          </DialogBody>
          <DialogFooter>
            <DialogClose render={<Button variant="ghost" size="sm" />}>Cancel</DialogClose>
            <Button type="submit" variant="primary" size="sm" loading={save.pending} disabled={!form.name.trim() || (other ? !form.baseUrl.trim() : !form.apiKey && !keeps)}>
              {provider ? "Save" : "Add"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

function ModelsDialog({ provider, onClose }: { provider: Provider; onClose: () => void }) {
  const { data, error } = useSWR(
    ["ai-models", provider.id],
    async () => {
      const res = await availableAiModels(provider.id);
      if (!res.ok) throw new Error(res.error);
      return res.data;
    },
    { revalidateOnFocus: false, shouldRetryOnError: false },
  );
  const [picked, setPicked] = React.useState<AiModel[]>(provider.models);
  const [search, setSearch] = React.useState("");
  const save = useAction(setAiModels, { onSuccess: onClose });
  // Picked models stay in the list when the provider no longer names them.
  const all = [...provider.models.filter((m) => !data?.some((d) => d.id === m.id)), ...(data ?? [])];
  const q = search.trim().toLowerCase();
  const shown = all.filter((m) => !q || m.id.toLowerCase().includes(q) || m.label.toLowerCase().includes(q));
  const change = (id: string, p: Partial<AiModel>) => setPicked((l) => l.map((m) => (m.id === id ? { ...m, ...p } : m)));
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <DialogHeader title={`Models of ${provider.name}`} />
        <DialogBody className="flex flex-col gap-3">
          {all.length > 8 && <Input value={search} onChange={(e) => setSearch(e.target.value)} placeholder="Search models" aria-label="Search models" />}
          {error && <p className="text-sm text-bad">{(error as Error).message}</p>}
          {!data && !error && (
            <div className="flex flex-col gap-3 py-1">
              <Skeleton className="w-1/2" />
              <Skeleton className="w-2/3" />
              <Skeleton className="w-2/5" />
            </div>
          )}
          {(data || error) && (
            <ul className="scrollbar-thin flex max-h-[45vh] flex-col divide-y divide-line overflow-y-auto rounded-lg border">
              {/* ponytail: the first 200 matches; search finds the rest. */}
              {shown.slice(0, 200).map((m) => {
                const mine = picked.find((x) => x.id === m.id);
                return (
                  <li key={m.id} className="flex flex-col gap-3 px-3 py-2">
                    <label className="flex items-center gap-2.5 text-sm">
                      <Checkbox checked={!!mine} onCheckedChange={(c) => setPicked((l) => (c ? [...l, m] : l.filter((x) => x.id !== m.id)))} />
                      <span className="min-w-0 flex-1 truncate">{m.label}</span>
                      <span className="flex-none text-xs text-muted-foreground tabular-nums">
                        {provider.kind === "ollama" ? "Free" : m.price ? `$${m.price.input} in, $${m.price.output} out` : "No price"}
                      </span>
                    </label>
                    {mine && (!m.price || provider.kind === "ollama") && <OwnPrice model={mine} free={provider.kind === "ollama"} onChange={(p) => change(m.id, p)} />}
                  </li>
                );
              })}
              {!shown.length && <li className="px-3 py-6 text-center text-sm text-muted-foreground">No model matches.</li>}
            </ul>
          )}
          <p className="text-xs text-muted-foreground">
            {provider.kind === "ollama" ? "Context tokens: the same number as OLLAMA_CONTEXT_LENGTH in Ollama." : "Prices are for one million tokens."}
          </p>
        </DialogBody>
        <DialogFooter>
          <DialogClose render={<Button variant="ghost" size="sm" />}>Cancel</DialogClose>
          <Button variant="primary" size="sm" loading={save.pending} disabled={!picked.length} onClick={() => void save.run(provider.id, picked)}>
            Save
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** A model Serve has no price for: its cost counts once somebody enters it. */
function OwnPrice({ model, free, onChange }: { model: AiModel; free: boolean; onChange: (p: Partial<AiModel>) => void }) {
  const [text, setText] = React.useState({ input: String(model.price?.input ?? ""), output: String(model.price?.output ?? ""), context: String(model.context) });
  const set = (p: Partial<typeof text>) => {
    const t = { ...text, ...p };
    setText(t);
    const [input, output, context] = [t.input, t.output, t.context].map((v) => (v.trim() === "" ? Number.NaN : Number(v)));
    onChange({
      price: input >= 0 && output >= 0 ? { input, output, cached: input, cacheWrite: input } : null,
      ...(Number.isInteger(context) && context >= 1000 ? { context } : {}),
    });
  };
  return (
    <div className="grid grid-cols-3 gap-2 pl-6.5">
      {!free && (
        <>
          <Field label="Price in">
            <Input inputMode="decimal" value={text.input} onChange={(e) => set({ input: e.target.value })} placeholder="0.00" />
          </Field>
          <Field label="Price out">
            <Input inputMode="decimal" value={text.output} onChange={(e) => set({ output: e.target.value })} placeholder="0.00" />
          </Field>
        </>
      )}
      <Field label="Context tokens">
        <Input inputMode="numeric" value={text.context} onChange={(e) => set({ context: e.target.value })} />
      </Field>
      <label className="col-span-full flex items-center gap-2.5 text-sm">
        <Checkbox checked={!!model.images} onCheckedChange={(c) => onChange({ images: !!c })} />
        Can see pictures
      </label>
    </div>
  );
}
