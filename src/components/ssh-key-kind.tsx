"use client";

import { Field } from "@/components/ui/field";
import { Select } from "@/components/ui/select";

export type KeyKind = "ed25519" | "quantum-safe";
export const isQuantumSafe = (publicKey: string) => publicKey.startsWith("ssh-mldsa44-ed25519 ");

/** Which kind of key to make, with what the servers need for it. */
export function KeyKindField({ value, onChange }: { value: KeyKind; onChange: (kind: KeyKind) => void }) {
  return (
    <Field label="Type" description={value === "quantum-safe" ? "Every server that uses it needs OpenSSH 10.6 or newer." : undefined}>
      <Select
        value={value}
        onValueChange={(v) => onChange(v as KeyKind)}
        options={[
          { value: "ed25519", label: "Ed25519", description: "Works on every server" },
          { value: "quantum-safe", label: "Quantum-safe", description: "ML-DSA-44 with Ed25519" },
        ]}
      />
    </Field>
  );
}
