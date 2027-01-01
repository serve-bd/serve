import type * as React from "react";
import { TokensView } from "@/screens/keys/api-tokens/tokens-view";
import { usePage } from "@/lib/page/use-page";

export default function ApiTokens() {
  const page = usePage<React.ComponentProps<typeof TokensView>>("/api/app/api-tokens", "API tokens");
  return page.data ? (
    <div className="max-w-4xl">
      <TokensView {...page.data} />
    </div>
  ) : (
    page.state
  );
}
