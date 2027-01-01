import type * as React from "react";
import { KeysView } from "@/app/(app)/keys/ssh/keys-view";
import { usePage } from "../use-page";

export default function SshKeys() {
  const page = usePage<React.ComponentProps<typeof KeysView>>("/api/app/ssh-keys", "SSH keys");
  return page.data ? <KeysView {...page.data} /> : page.state;
}
