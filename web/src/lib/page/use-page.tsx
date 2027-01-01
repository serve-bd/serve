import * as React from "react";
import useSWR from "swr";
import { load, opened } from "./load";
import { LoadError, Loading } from "./states";
import { useTitle } from "./title";

/**
 * The data of a page or its frame. `keep`: it opens with what it showed last, while the new data loads. Only for what
 * has no form in it: a form copies its data once, so it has to open with the newest.
 */
export function useData<T>(url: string, { keep = false } = {}) {
  React.useEffect(() => opened(url, keep), [url, keep]);
  // Not the last address's data while this one loads: it may be another project's.
  return useSWR<T>(url, load, { keepPreviousData: false });
}

/** A page's data and title. Until the data is there, `state` is what the page shows. */
export function usePage<T>(url: string, title: string, options?: { keep?: boolean }): { data: T; state: null } | { data?: undefined; state: React.ReactNode } {
  useTitle(title);
  const { data, error } = useData<T>(url, options);
  if (data !== undefined) return { data, state: null };
  return { state: error ? <LoadError error={error} /> : <Loading title={title} /> };
}
