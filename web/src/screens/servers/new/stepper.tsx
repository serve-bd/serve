import { Check } from "lucide-react";
import { cn } from "@/lib/utils";

export type Step = "connection" | "key" | "connect" | "join";

export const STEPS: { id: Step; label: string }[] = [
  { id: "connection", label: "Connection" },
  { id: "key", label: "SSH key" },
  { id: "connect", label: "Connect" },
];

/** A server without a public IP: details, then it runs the join command and gets set up. */
export const TUNNEL_STEPS: { id: Step; label: string }[] = [
  { id: "connection", label: "Details" },
  { id: "join", label: "Connect" },
];

export function Stepper({ step, steps: STEPS }: { step: Step; steps: { id: Step; label: string }[] }) {
  const index = STEPS.findIndex((s) => s.id === step);
  return (
    <ol className="flex items-center gap-2" aria-label="Progress">
      {STEPS.map((s, i) => (
        <li key={s.id} className={cn("flex min-w-0 items-center gap-2", i < STEPS.length - 1 && "flex-1")}>
          <span
            className={cn(
              "flex size-6 flex-none items-center justify-center rounded-full text-xs font-medium transition-colors",
              i < index ? "bg-primary text-primary-foreground" : i === index ? "bg-fg text-bg" : "bg-surface-2 text-muted-foreground ring-1 ring-line",
            )}
            aria-current={i === index ? "step" : undefined}
          >
            {i < index ? <Check className="size-3.5" /> : i + 1}
          </span>
          <span className={cn("truncate text-sm font-medium", i === index ? "text-fg" : "hidden text-muted-foreground sm:inline")}>{s.label}</span>
          {i < STEPS.length - 1 && <span className={cn("h-px min-w-3 flex-1", i < index ? "bg-primary/60" : "bg-line")} />}
        </li>
      ))}
    </ol>
  );
}
