import { loadServer } from "../_lib/load";
import { ImageScanCard } from "./image-scan-card";

export const metadata = { title: "Image scans" };

export default async function ServerSecurityPage(props: PageProps<"/servers/[serverId]/security">) {
  const { serverId } = await props.params;
  const { row } = await loadServer(serverId);
  return <ImageScanCard serverId={row.id} enabled={row.imageScan} />;
}
