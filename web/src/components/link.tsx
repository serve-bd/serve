import * as React from "react";
import { Link as RouterLink } from "react-router";
import { isInside } from "@/lib/navigation";
import { prepare } from "@/lib/page/early";

/** How long a mouse rests on a link before its page is made ready, in ms. */
const HOVER = 60;

type Props = Omit<React.AnchorHTMLAttributes<HTMLAnchorElement>, "href"> & { href: string; replace?: boolean; scroll?: boolean };

/** A page of the dashboard opens in place, and gets ready when it may be opened; a file, the API or another site is a normal link. */
const Link = React.forwardRef<HTMLAnchorElement, Props>(function Link({ href, replace, scroll, ...props }, ref) {
  const timer = React.useRef<ReturnType<typeof setTimeout>>(undefined);
  React.useEffect(() => () => clearTimeout(timer.current), []);
  if (!isInside(href)) return <a ref={ref} href={href} {...props} />;
  return (
    <RouterLink
      ref={ref}
      to={href}
      replace={replace}
      preventScrollReset={scroll === false}
      {...props}
      onPointerEnter={(e) => {
        props.onPointerEnter?.(e);
        // A mouse that only passes by asks for nothing. A finger comes here when it is about to open the page.
        clearTimeout(timer.current);
        timer.current = setTimeout(prepare, e.pointerType === "mouse" ? HOVER : 0, href);
      }}
      onPointerLeave={(e) => {
        props.onPointerLeave?.(e);
        if (e.pointerType === "mouse") clearTimeout(timer.current);
      }}
      onPointerDown={(e) => {
        props.onPointerDown?.(e);
        // The mouse may have been here for long.
        prepare(href);
      }}
      onFocus={(e) => {
        props.onFocus?.(e);
        if (e.currentTarget.matches(":focus-visible")) prepare(href);
      }}
    />
  );
});

export default Link;
