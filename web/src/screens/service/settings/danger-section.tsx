import * as React from "react";
import { toast } from "@/components/ui/toast";
import { useDeleteGuard } from "@/screens/account/confirm-identity";
import { useRouter } from "@/lib/navigation";
import { Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardBody, CardFooter, CardHeader } from "@/components/ui/misc";
import { Checkbox } from "@/components/ui/checkbox";
import { useConfirm } from "@/components/ui/confirm";
import { useAction } from "@/hooks/use-action";
import { deleteService } from "@/actions/services";
import type { Props } from "./service-settings";

export function DangerSection({ props }: { props: Props }) {
  const { service } = props;
  const confirm = useConfirm();
  const router = useRouter();
  const deleteGuard = useDeleteGuard();
  const remove = useAction((volumes: boolean, password: string | null) => deleteGuard.guard(() => deleteService(service.id, volumes, password)), {
    refresh: false,
    onSuccess: (d) => {
      if (d?.warning) toast.warning(`${service.name} deleted`, d.warning);
      router.replace(`/projects/${props.projectId}`);
    },
  });
  const [removeVolumes, setRemoveVolumes] = React.useState(true);
  return (
    <Card id="danger" className="scroll-mt-6 border-bad/30">
      <CardHeader title="Delete service" description="Stops and removes all containers, images, domains and backups on this server for this service. Backup copies in S3 stay." />
      <CardBody className="flex flex-col gap-3">
        <label className="flex items-center gap-2 text-sm text-fg-2">
          <Checkbox checked={removeVolumes} onCheckedChange={(c) => setRemoveVolumes(!!c)} />
          Also delete volumes and stored data
        </label>
      </CardBody>
      <CardFooter className="justify-end">
        <Button
          variant="danger"
          size="sm"
          loading={remove.pending}
          onClick={async () => {
            let password: string | null = null;
            if (
              await confirm({
                password: (p) => {
                  password = p;
                },
                title: `Delete ${service.name}?`,
                description: removeVolumes
                  ? "All data stored in volumes is permanently deleted. This cannot be undone."
                  : service.type === "database"
                    ? "The data is kept on the server. Start a new database from it on the New service page."
                    : "Volumes are kept on the server.",
                confirmLabel: "Delete service",
                danger: true,
                typeToConfirm: service.name,
              })
            )
              remove.run(removeVolumes, password);
          }}
        >
          <Trash2 /> Delete service
        </Button>
        {deleteGuard.dialog}
      </CardFooter>
    </Card>
  );
}
