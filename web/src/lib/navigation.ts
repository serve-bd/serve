import * as React from "react";
import { useLocation, useNavigate, useSearchParams as useRouterSearchParams } from "react-router";
import { useSWRConfig } from "swr";

export { useParams } from "react-router";

/** Opens a page with a full load. */
export const leaveTo = (url: string) => window.location.assign(url);

/** Whether an address is a page of the dashboard: not another site ("//host" too), a place on this page, the API or a file. */
export const isInside = (href: string) => /^\/(?!\/|api\/|schema\/)/.test(href);

/**
 * Whether going there can stay in this tab's app. Signing in or out starts it anew: data kept in
 * memory belongs to the person who loaded it.
 */
const staysInApp = (to: string) => isInside(to) && isSignIn(to) === isSignIn(window.location.pathname);
const isSignIn = (href: string) => /^\/(?:login|setup|invite|forgot-password|reset-password|no-organization)(?:[/?#]|$)/.test(href);

/** refresh() loads the data of the open page again. */
export function useRouter() {
  const navigate = useNavigate();
  const { mutate } = useSWRConfig();
  return React.useMemo(
    () => ({
      push: (to: string, o?: { scroll?: boolean }) => (staysInApp(to) ? void navigate(to, { preventScrollReset: o?.scroll === false }) : leaveTo(to)),
      replace: (to: string, o?: { scroll?: boolean }) =>
        staysInApp(to) ? void navigate(to, { replace: true, preventScrollReset: o?.scroll === false }) : window.location.replace(to),
      back: () => void navigate(-1),
      forward: () => void navigate(1),
      refresh: () => void mutate(() => true),
    }),
    [navigate, mutate],
  );
}

export const usePathname = () => useLocation().pathname;

export const useSearchParams = () => useRouterSearchParams()[0];
