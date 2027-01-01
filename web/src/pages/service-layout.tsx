import * as React from "react";
import { Outlet, useParams } from "react-router";
import useSWR from "swr";
import Skeleton from "@/app/(app)/projects/[projectId]/services/[serviceId]/loading";
import { ServiceHeader } from "@/app/(app)/projects/[projectId]/services/[serviceId]/service-header";
import type { ServiceLive } from "@/lib/api-types";
import { load } from "../api";
import { headerProps, type ServiceFrame, useServiceApi } from "../service-frame";
import { useShell } from "../shell-data";
import { LoadError } from "../states";

/** The header and menu around every page of a service. */
export default function ServiceLayout() {
  const { serviceId = "" } = useParams();
  const shell = useShell();
  const frame = useSWR<ServiceFrame>(useServiceApi("frame"), load, { keepPreviousData: false });
  const live = useSWR<ServiceLive>(`/api/services/${encodeURIComponent(serviceId)}/live`, load, { keepPreviousData: false });
  const error = frame.error ?? live.error;
  if (!frame.data || !live.data) return error ? <LoadError error={error} /> : <Skeleton />;
  return (
    <ServiceHeader key={serviceId} {...headerProps(frame.data, shell.access)} initialLive={live.data}>
      <React.Suspense fallback={<Skeleton />}>
        <Outlet context={{ shell, frame: frame.data }} />
      </React.Suspense>
    </ServiceHeader>
  );
}
