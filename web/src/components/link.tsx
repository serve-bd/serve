import * as React from "react";
import { Link as RouterLink } from "react-router";
import { isInside } from "@/lib/navigation";

type Props = Omit<React.AnchorHTMLAttributes<HTMLAnchorElement>, "href"> & { href: string; replace?: boolean; scroll?: boolean };

/** A page of the dashboard opens in place; a file, the API or another site as a normal link. */
const Link = React.forwardRef<HTMLAnchorElement, Props>(function Link({ href, replace, scroll, ...props }, ref) {
  if (!isInside(href)) return <a ref={ref} href={href} {...props} />;
  return <RouterLink ref={ref} to={href} replace={replace} preventScrollReset={scroll === false} {...props} />;
});

export default Link;
