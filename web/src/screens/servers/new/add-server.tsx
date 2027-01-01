import * as React from "react";
import Link from "@/components/link";
import { showError } from "@/hooks/use-action";
import { useRouter } from "@/lib/navigation";
import { ArrowLeft, ArrowRight, Cable, Download, Globe, KeyRound, Network, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardBody, CardFooter, CardHeader } from "@/components/ui/misc";
import { Field } from "@/components/ui/field";
import { Input, Textarea } from "@/components/ui/input";
import { MaskedInput } from "@/components/ui/masked-input";
import { type KeyKind, KeyKindField } from "@/components/ssh-key-kind";
import { SshPublicKey } from "@/components/ssh-public-key";
import { createPrivateKey, createServer, updateServer, validateServer } from "@/actions/servers";
import { createTunnelServer } from "@/actions/tunnel";
import { Select } from "@/components/ui/select";
import { createTailscaleServer } from "@/actions/tailscale";
import { cn } from "@/lib/utils";
import { type Key, type Tailnet, type KeyMode, ConnectStep, TailscaleJoinStep, JoinStep } from "./join-steps";
import { type Step, Stepper, STEPS, TUNNEL_STEPS } from "./stepper";

/**
 * `onFinished`: shown as a Continue button once the server exists, in place of the link to its page (onboarding).
 * `tailnets`: connected tailnets, for Root admins (null: the option is not offered).
 */
export function AddServer({
  keys: initialKeys,
  tunnel,
  tailnets,
  onFinished,
}: {
  keys: Key[];
  tunnel: { address: string; port: number };
  tailnets?: Tailnet[] | null;
  onFinished?: () => void;
}) {
  const router = useRouter();
  const [step, setStep] = React.useState<Step>("connection");
  // Reachable over SSH, without a public IP (it connects out through a tunnel), or through a tailnet.
  const [reach, setReach] = React.useState<"ssh" | "tunnel" | "tailscale">("ssh");
  const [tailnetId, setTailnetId] = React.useState<string | null>(tailnets?.[0]?.id ?? null);
  const [tunnelForm, setTunnelForm] = React.useState({ address: tunnel.address, sshPort: "22" });
  const [joined, setJoined] = React.useState<{ id: string; command: string; expiresAt: string } | null>(null);
  const [conn, setConn] = React.useState({ name: "", host: "", port: "22", username: "root" });
  const [keys, setKeys] = React.useState(initialKeys);
  const [keyMode, setKeyMode] = React.useState<KeyMode>(initialKeys.length ? "existing" : "generate");
  const [keyId, setKeyId] = React.useState<string | null>(initialKeys[0]?.id ?? null);
  const [pem, setPem] = React.useState("");
  const [busy, setBusy] = React.useState(false);
  const [kind, setKind] = React.useState<KeyKind>("ed25519");
  const [serverId, setServerId] = React.useState<string | null>(null);

  const key = keys.find((k) => k.id === keyId) ?? null;
  const port = Number(conn.port) || 22;
  const connectionValid = conn.name.trim() && conn.host.trim() && port > 0 && port < 65536 && conn.username.trim();
  const sshPort = Number(tunnelForm.sshPort) || 22;
  const tunnelValid = conn.name.trim() && conn.username.trim() && tunnelForm.address.trim() && sshPort > 0 && sshPort < 65536;
  const tailscaleValid = !!(conn.name.trim() && conn.username.trim() && tailnetId && sshPort > 0 && sshPort < 65536);
  const tailnet = tailnets?.find((t) => t.id === tailnetId) ?? null;

  async function createTailscale() {
    if (!tailnetId) return;
    setBusy(true);
    const res = await createTailscaleServer({ name: conn.name.trim(), username: conn.username.trim(), sshPort, tailnetId, origin: window.location.origin });
    setBusy(false);
    if (!res.ok) return showError(res.error);
    setJoined(res.data);
    setServerId(res.data.id);
    setStep("join");
    router.refresh();
  }

  async function createTunnel() {
    setBusy(true);
    const res = await createTunnelServer({
      name: conn.name.trim(),
      username: conn.username.trim(),
      sshPort,
      address: tunnelForm.address.trim(),
      origin: window.location.origin,
    });
    setBusy(false);
    if (!res.ok) return showError(res.error);
    setJoined(res.data);
    setServerId(res.data.id);
    setStep("join");
    router.refresh();
  }

  async function prepareKey() {
    if (keyMode === "existing") return key;
    setBusy(true);
    const res = await createPrivateKey({ name: `${conn.name.trim() || conn.host.trim()} key`, privateKey: keyMode === "import" ? pem : undefined, kind });
    setBusy(false);
    if (!res.ok) {
      showError(res.error);
      return null;
    }
    const created = { id: res.data.id, name: `${conn.name.trim() || conn.host.trim()} key`, publicKey: res.data.publicKey, fingerprint: res.data.fingerprint };
    setKeys((k) => [created, ...k]);
    setKeyId(created.id);
    setKeyMode("existing");
    return created;
  }

  async function connect() {
    if (!key) return;
    setBusy(true);
    const payload = { name: conn.name.trim(), host: conn.host.trim(), port, username: conn.username.trim(), privateKeyId: key.id };
    let id = serverId;
    if (id) {
      const res = await updateServer(id, payload);
      if (!res.ok) {
        setBusy(false);
        showError(res.error);
        return;
      }
    } else {
      const res = await createServer(payload);
      if (!res.ok) {
        setBusy(false);
        showError(res.error);
        return;
      }
      id = res.data.id;
      setServerId(id);
    }
    const v = await validateServer(id);
    setBusy(false);
    if (!v.ok) {
      showError(v.error);
      return;
    }
    setStep("connect");
    router.refresh();
  }

  return (
    <div className="flex animate-rise flex-col gap-5">
      <Stepper step={step} steps={reach === "ssh" ? STEPS : TUNNEL_STEPS} />

      {step === "connection" && (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (reach === "tunnel") {
              if (tunnelValid) void createTunnel();
            } else if (reach === "tailscale") {
              if (tailscaleValid) void createTailscale();
            } else if (connectionValid) setStep("key");
          }}
        >
          <Card>
            <CardHeader title="Where is the server?" description={<>Any Linux machine with SSH. The connection uses this user to install and run Docker.</>} />
            <CardBody className="flex flex-col gap-4 py-5">
              <div className={cn("grid grid-cols-1 gap-2", tailnets ? "sm:grid-cols-3" : "sm:grid-cols-2")} role="radiogroup" aria-label="How to reach the server">
                {(
                  [
                    ["ssh", "Public IP or hostname", "A VPS or any machine reachable over SSH", Globe],
                    ["tunnel", "No public IP", "Home or office internet, shared IP, behind NAT", Cable],
                    ...(tailnets ? ([["tailscale", "Through Tailscale", "Any machine, joined to your tailnet", Network]] as const) : []),
                  ] as const
                ).map(([value, label, hint, Icon]) => (
                  <button
                    key={value}
                    type="button"
                    role="radio"
                    aria-checked={reach === value}
                    onClick={() => setReach(value)}
                    className={cn(
                      "flex items-center gap-3 rounded-xl border px-3 py-2.5 text-left transition-[border-color,background-color,box-shadow]",
                      reach === value ? "border-primary bg-primary-soft/50 ring-3 ring-[var(--ring)]/25" : "border-line bg-surface hover:bg-surface-2",
                    )}
                  >
                    <Icon className={cn("size-4 flex-none", reach === value ? "text-primary" : "text-muted-foreground")} />
                    <span className="flex min-w-0 flex-col">
                      <span className="text-sm font-medium text-fg">{label}</span>
                      <span className="truncate text-xs text-muted-foreground">{hint}</span>
                    </span>
                  </button>
                ))}
              </div>
              <Field label="Name" description={<>Shown in the dashboard, for example the provider and region.</>}>
                <Input value={conn.name} onChange={(e) => setConn({ ...conn, name: e.target.value })} placeholder="hetzner-fsn-1" autoFocus />
              </Field>
              {reach === "ssh" && (
                <div className="grid grid-cols-1 gap-4 sm:grid-cols-[minmax(0,1fr)_110px]">
                  <Field label="IP address or hostname">
                    <MaskedInput
                      label="IP address"
                      value={conn.host}
                      onChange={(e) => setConn({ ...conn, host: e.target.value })}
                      placeholder="203.0.113.10"
                      className="font-mono"
                      autoComplete="off"
                      spellCheck={false}
                    />
                  </Field>
                  <Field label="SSH port">
                    <Input
                      value={conn.port}
                      onChange={(e) => setConn({ ...conn, port: e.target.value.replace(/\D/g, "").slice(0, 5) })}
                      inputMode="numeric"
                      className="font-mono"
                    />
                  </Field>
                </div>
              )}
              <Field label="User" description="root, or a user with passwordless sudo who can run Docker.">
                <Input
                  value={conn.username}
                  onChange={(e) => setConn({ ...conn, username: e.target.value })}
                  className="font-mono sm:max-w-56"
                  autoComplete="off"
                  spellCheck={false}
                />
              </Field>
              {reach === "tailscale" &&
                (tailnets?.length ? (
                  <div className="grid grid-cols-1 gap-4 sm:grid-cols-[minmax(0,1fr)_110px]">
                    <Field label="Tailnet" description="The server joins it with a single-use key; Serve then connects to its Tailscale address.">
                      <Select value={tailnetId} onValueChange={setTailnetId} options={tailnets.map((t) => ({ value: t.id, label: t.name }))} />
                    </Field>
                    <Field label="Its SSH port" description="On the server itself.">
                      <Input
                        value={tunnelForm.sshPort}
                        onChange={(e) => setTunnelForm({ ...tunnelForm, sshPort: e.target.value.replace(/\D/g, "").slice(0, 5) })}
                        inputMode="numeric"
                        className="font-mono"
                      />
                    </Field>
                  </div>
                ) : (
                  <p className="rounded-xl bg-surface-2 px-3.5 py-3 text-sm leading-relaxed text-muted-foreground">
                    Connect a tailnet first in{" "}
                    <Link href="/integrations/tailscale" className="text-primary hover:underline">
                      Integrations, Tailscale
                    </Link>
                    . It takes an OAuth client and a tag for Serve&apos;s devices.
                  </p>
                ))}
              {reach === "tunnel" && (
                <div className="grid grid-cols-1 gap-4 sm:grid-cols-[minmax(0,1fr)_110px]">
                  <Field
                    label={<>This machine&apos;s address</>}
                    description={`The server connects out to it on TCP ${tunnel.port}: its public IP or a host name that is not behind Cloudflare's proxy.`}
                  >
                    <Input
                      value={tunnelForm.address}
                      onChange={(e) => setTunnelForm({ ...tunnelForm, address: e.target.value.trim() })}
                      placeholder="203.0.113.10"
                      className="font-mono"
                      autoComplete="off"
                      spellCheck={false}
                    />
                  </Field>
                  <Field label="Its SSH port" description="On the server itself.">
                    <Input
                      value={tunnelForm.sshPort}
                      onChange={(e) => setTunnelForm({ ...tunnelForm, sshPort: e.target.value.replace(/\D/g, "").slice(0, 5) })}
                      inputMode="numeric"
                      className="font-mono"
                    />
                  </Field>
                </div>
              )}
            </CardBody>
            <CardFooter className="justify-end">
              <Button
                type="submit"
                variant="primary"
                disabled={reach === "tunnel" ? !tunnelValid : reach === "tailscale" ? !tailscaleValid : !connectionValid}
                loading={reach !== "ssh" && busy}
              >
                {reach === "ssh" ? "Continue" : "Create join command"} <ArrowRight />
              </Button>
            </CardFooter>
          </Card>
        </form>
      )}

      {step === "key" && (
        <Card>
          <CardHeader title={<>How does it sign in?</>} description={<>It signs in with an SSH key. Authorize its public key on the server, then connect.</>} />
          <CardBody className="flex flex-col gap-4 py-5">
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-3" role="radiogroup" aria-label="SSH key">
              {(
                [
                  ["existing", "Saved key", `${keys.length} available`, KeyRound, keys.length === 0],
                  ["generate", "Generate new", "Made by Serve", Plus, false],
                  ["import", "Paste a key", "Your own private key", Download, false],
                ] as const
              ).map(([value, label, hint, Icon, disabled]) => (
                <button
                  key={value}
                  type="button"
                  role="radio"
                  aria-checked={keyMode === value}
                  disabled={disabled}
                  onClick={() => setKeyMode(value)}
                  className={cn(
                    "flex items-center gap-3 rounded-xl border px-3 py-2.5 text-left transition-[border-color,background-color,box-shadow] disabled:opacity-40",
                    keyMode === value ? "border-primary bg-primary-soft/50 ring-3 ring-[var(--ring)]/25" : "border-line bg-surface hover:bg-surface-2",
                  )}
                >
                  <Icon className={cn("size-4 flex-none", keyMode === value ? "text-primary" : "text-muted-foreground")} />
                  <span className="flex min-w-0 flex-col">
                    <span className="text-sm font-medium text-fg">{label}</span>
                    <span className="truncate text-xs text-muted-foreground">{hint}</span>
                  </span>
                </button>
              ))}
            </div>

            {keyMode === "existing" && (
              <>
                <div className="flex flex-col divide-y divide-line overflow-hidden rounded-xl border border-line">
                  {keys.map((k) => (
                    <label
                      key={k.id}
                      className={cn("flex cursor-pointer items-center gap-3 px-3.5 py-2.5 transition-colors", keyId === k.id ? "bg-primary-soft/40" : "hover:bg-surface-2")}
                    >
                      <input type="radio" name="key" className="accent-[var(--primary)]" checked={keyId === k.id} onChange={() => setKeyId(k.id)} />
                      <span className="flex min-w-0 flex-col">
                        <span className="truncate text-sm font-medium text-fg">{k.name}</span>
                        <span className="truncate font-mono text-xs text-muted-foreground">{k.fingerprint}</span>
                      </span>
                    </label>
                  ))}
                </div>
                {key && <SshPublicKey publicKey={key.publicKey} user={conn.username} />}
              </>
            )}
            {keyMode === "generate" && <KeyKindField value={kind} onChange={setKind} />}
            {keyMode === "import" && (
              <Field label="Private key" description="OpenSSH or PEM format, without a passphrase.">
                <Textarea
                  value={pem}
                  onChange={(e) => setPem(e.target.value)}
                  rows={6}
                  placeholder={"-----BEGIN OPENSSH PRIVATE KEY-----\n…\n-----END OPENSSH PRIVATE KEY-----"}
                  className="font-mono text-xs"
                  spellCheck={false}
                />
              </Field>
            )}
          </CardBody>
          <CardFooter className="justify-between">
            <Button variant="ghost" onClick={() => setStep("connection")}>
              <ArrowLeft /> Back
            </Button>
            {keyMode === "existing" ? (
              <Button variant="primary" disabled={!key} loading={busy} onClick={() => void connect()}>
                I added the key, connect <ArrowRight />
              </Button>
            ) : (
              <Button variant="primary" loading={busy} disabled={keyMode === "import" && !pem.trim()} onClick={() => void prepareKey()}>
                {keyMode === "import" ? "Import key" : "Generate key"}
              </Button>
            )}
          </CardFooter>
        </Card>
      )}

      {step === "connect" && serverId && <ConnectStep serverId={serverId} name={conn.name} onBack={() => setStep("key")} onFinished={onFinished} />}
      {step === "join" && joined && reach === "tailscale" && (
        <TailscaleJoinStep
          serverId={joined.id}
          name={conn.name}
          command={joined.command}
          expiresAt={joined.expiresAt}
          user={conn.username}
          tailnet={tailnet ?? { id: tailnetId ?? "", name: "the tailnet" }}
          onFinished={onFinished}
        />
      )}
      {step === "join" && joined && reach !== "tailscale" && (
        <JoinStep
          serverId={joined.id}
          name={conn.name}
          command={joined.command}
          expiresAt={joined.expiresAt}
          user={conn.username}
          address={tunnelForm.address}
          port={tunnel.port}
          onFinished={onFinished}
        />
      )}
    </div>
  );
}
