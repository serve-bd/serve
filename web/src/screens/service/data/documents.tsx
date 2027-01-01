import * as React from "react";
import { Pencil, RotateCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { CodeEditor } from "@/components/code-editor";
import { Dialog, DialogBody, DialogContent, DialogError, DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { CopyButton } from "@/components/ui/misc";
import { cn } from "@/lib/utils";
import { explorerEditDocument, explorerRows } from "@/actions/database-explorer";
import type { DocumentsPage, RowsPage } from "@/lib/api-types";
import { useRead, ErrorBox, TableSkeleton, Pager } from "./data-parts";

export function DocumentsView({ serviceId, reference, readOnly }: { serviceId: string; reference: { database: string; schema: string | null; table: string }; readOnly: boolean }) {
  const [editing, setEditing] = React.useState<{ document: string; version: string } | null>(null);
  const [page, setPage] = React.useState(0);
  const [applied, setApplied] = React.useState({ filter: "", sort: "" });
  const [draft, setDraft] = React.useState({ filter: "", sort: "" });
  const [docs, loadDocs] = useRead<RowsPage | DocumentsPage>();
  const [reload, setReload] = React.useState(0);

  React.useEffect(() => {
    void reload;
    void loadDocs(() => explorerRows(serviceId, { ...reference, page, mongoFilter: applied.filter, mongoSort: applied.sort }));
  }, [serviceId, reference, page, applied, loadDocs, reload]);

  const data = docs.data && "documents" in docs.data ? docs.data : null;
  return (
    <div className="flex min-w-0 flex-col gap-3 p-4 sm:p-5">
      <form
        className="flex flex-wrap items-center gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          setPage(0);
          setApplied(draft);
        }}
      >
        <Input
          value={draft.filter}
          onChange={(e) => setDraft((d) => ({ ...d, filter: e.target.value }))}
          placeholder='Filter, like { "status": "active" }'
          className="h-8 min-w-48 flex-[2] font-mono text-xs"
          aria-label="Filter"
        />
        <Input
          value={draft.sort}
          onChange={(e) => setDraft((d) => ({ ...d, sort: e.target.value }))}
          placeholder='Sort, like { "_id": -1 }'
          className="h-8 min-w-36 flex-1 font-mono text-xs"
          aria-label="Sort"
        />
        <Button size="sm" type="submit">
          Find
        </Button>
        <Button size="icon-sm" variant="ghost" onClick={() => setReload((n) => n + 1)} aria-label="Refresh the documents" title="Refresh">
          <RotateCw className={cn(docs.loading && "animate-spin")} />
        </Button>
      </form>
      {docs.error ? (
        <ErrorBox message={docs.error} />
      ) : !data ? (
        <TableSkeleton />
      ) : (
        <>
          <DocumentList
            documents={data.documents}
            loading={docs.loading}
            empty={applied.filter ? "No documents match the filter." : "This collection has no documents."}
            onEdit={readOnly ? undefined : (document, i) => setEditing({ document, version: data.versions[i] })}
          />
          <Pager page={page} shown={data.documents.length} total={data.total} capped={data.totalCapped} loading={docs.loading} onPage={setPage} noun="documents" />
        </>
      )}
      {editing !== null && (
        <DocumentDialog
          document={editing.document}
          onClose={() => setEditing(null)}
          onSave={async (text) => {
            let id: unknown;
            try {
              id = (JSON.parse(editing.document) as { _id?: unknown })._id;
            } catch {}
            if (id === undefined) return "This document has no _id, so it cannot be found again to save it.";
            const res = await explorerEditDocument(serviceId, {
              database: reference.database,
              collection: reference.table,
              id: JSON.stringify(id),
              document: text,
              version: editing.version,
            }).catch((e: Error) => ({ ok: false as const, error: e.message }));
            if (!res.ok) return res.error;
            setEditing(null);
            setReload((n) => n + 1);
            return null;
          }}
        />
      )}
    </div>
  );
}

function DocumentDialog({ document, onClose, onSave }: { document: string; onClose: () => void; onSave: (text: string) => Promise<string | null> }) {
  const [text, setText] = React.useState(document);
  const [error, setError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);
  return (
    <Dialog open onOpenChange={(o) => !o && !saving && onClose()}>
      <DialogContent size="lg">
        <form
          onSubmit={async (e) => {
            e.preventDefault();
            setSaving(true);
            setError(await onSave(text));
            setSaving(false);
          }}
        >
          <DialogHeader title="Edit document" description="The whole document is replaced with this one. Its _id stays the same." />
          <DialogBody>
            <CodeEditor value={text} onChange={setText} language="json" minRows={10} maxHeight="60vh" aria-label="Document" />
          </DialogBody>
          <DialogFooter>
            <DialogError message={error} className="mr-auto" />
            <Button variant="ghost" onClick={onClose} disabled={saving}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" loading={saving}>
              Save document
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

export function DocumentList({ documents, loading, empty, onEdit }: { documents: string[]; loading?: boolean; empty: string; onEdit?: (document: string, index: number) => void }) {
  if (!documents.length) return <p className="rounded-lg border border-line px-3 py-6 text-center text-sm text-muted-foreground">{empty}</p>;
  return (
    <ul className={cn("flex flex-col gap-2 transition-opacity", loading && "opacity-60")}>
      {documents.map((d, i) => (
        <li key={i} className="group relative">
          <pre className="scrollbar-thin max-h-80 overflow-auto rounded-lg border border-line bg-sunken/60 p-3 font-mono text-xs leading-relaxed whitespace-pre text-fg">{d}</pre>
          <span className="absolute top-2 right-2 flex items-center gap-1 opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100 [@media(hover:none)]:opacity-100">
            {onEdit && (
              <Button size="icon-sm" variant="ghost" onClick={() => onEdit(d, i)} aria-label="Edit the document" title="Edit">
                <Pencil />
              </Button>
            )}
            <CopyButton value={d} label="Copy the document" />
          </span>
        </li>
      ))}
    </ul>
  );
}
