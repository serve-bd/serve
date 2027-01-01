import * as React from "react";
import { useProductName } from "@/components/brand";

/** The tab's title. Only sign-in pages carry the product's name with it. */
export function useTitle(title: string, withName = false) {
  const name = useProductName();
  React.useEffect(() => {
    if (title) document.title = withName ? `${title} · ${name}` : title;
  }, [title, name, withName]);
}
