import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "./styles.css";
import * as React from "react";
import { createRoot } from "react-dom/client";
import { StatusView } from "@/components/status-page/status-view";

/** A public status page. The server puts its data in the page, so it is there from the first paint. */
type Data = Omit<React.ComponentProps<typeof StatusView>, "live" | "refresh">;

function StatusPage({ first }: { first: Data }) {
  const [data, setData] = React.useState(first);
  const refresh = React.useCallback(async () => {
    const res = await fetch(`${first.base}/data.json`, { cache: "no-store" }).catch(() => null);
    // No connection, or Serve starts again: what is shown stays, and the next minute tries again.
    if (res?.ok) setData(await res.json());
    else if (res && res.status < 500) location.reload();
  }, [first.base]);
  return <StatusView {...data} live refresh={refresh} />;
}

const boot = document.getElementById("boot")?.textContent;
const root = document.getElementById("root");
if (boot && root)
  createRoot(root).render(
    <React.StrictMode>
      <StatusPage first={JSON.parse(boot)} />
    </React.StrictMode>,
  );
