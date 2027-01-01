import { Outlet, useParams } from "react-router";
import useSWR from "swr";
import Skeleton from "@/screens/service/loading";
import { ServiceHeader } from "@/screens/service/service-header";
import type { ServiceLive } from "@/lib/api-types";
import { load } from "@/lib/page/load";
import { headerProps, type ServiceFrame, useServiceApi } from "@/frames/service";
import { useShell } from "@/frames/shell-data";
import { Framed, LoadError } from "@/lib/page/states";
import { useData } from "@/lib/page/use-page";

/** The header and menu around every page of a service. */
export default function ServiceLayout() {
  const { serviceId = "" } = useParams();
  const shell = useShell();
  const frame = useData<ServiceFrame>(useServiceApi("frame"), { keep: true });
  const live = useSWR<ServiceLive>(`/api/services/${encodeURIComponent(serviceId)}/live`, load, { keepPreviousData: false });
  const error = frame.error ?? live.error;
  if (!frame.data || !live.data) return error ? <LoadError error={error} /> : <Skeleton />;
  return (
    <ServiceHeader key={serviceId} {...headerProps(frame.data, shell.access)} initialLive={live.data}>
      <Framed>
        <Outlet context={{ shell, frame: frame.data }} />
      </Framed>
    </ServiceHeader>
  );
}
