import type * as React from "react";
import useSWR from "swr";
import { load } from "./load";
import { LoadError, Loading } from "./states";
import { useTitle } from "./title";

/** A page's data and title. Until the data is there, `state` is what the page shows. */
export function usePage<T>(url: string, title: string): { data: T; state: null } | { data?: undefined; state: React.ReactNode } {
  useTitle(title);
  // Not the last address's data while this one loads: it may be another project's.
  const { data, error } = useSWR<T>(url, load, { keepPreviousData: false });
  if (data !== undefined) return { data, state: null };
  return { state: error ? <LoadError error={error} /> : <Loading /> };
}
