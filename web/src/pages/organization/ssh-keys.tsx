import type * as React from "react";
import { KeysView } from "@/screens/keys/ssh/keys-view";
import { usePage } from "@/lib/page/use-page";

export default function SshKeys() {
  const page = usePage<React.ComponentProps<typeof KeysView>>("/api/app/ssh-keys", "SSH keys");
  return page.data ? <KeysView {...page.data} /> : page.state;
}
