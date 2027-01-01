import { type ActionResult, callAction } from "@/lib/call-action";
import type { DocumentsPage, ExplorerOverview, ExplorerQueryResult, KeyInfo, KeyValue, RowsPage, Structure } from "@/lib/api-types";

/** Databases (or Redis database numbers) and the tables or collections of one of them. */
export const explorerOverview = (serviceId: string, database?: string | null) =>
  callAction<ActionResult<ExplorerOverview>>("database-explorer/explorerOverview", [serviceId, database]);

/** Columns and indexes of a table (for MongoDB, the fields seen in its first documents). */
export const explorerStructure = (
  serviceId: string,
  input: {
    database: string;
    table: string;
    schema?: string | null;
  },
) => callAction<ActionResult<Structure>>("database-explorer/explorerStructure", [serviceId, input]);

/** A page of rows, sorted and filtered (for MongoDB, documents as Extended JSON). */
export const explorerRows = (
  serviceId: string,
  input: {
    database: string;
    table: string;
    schema?: string | null;
    page?: number;
    sort?: {
      column: string;
      desc: boolean;
    } | null;
    filter?: {
      column: string;
      op: string;
      value?: string;
    } | null;
    /** The order without a sort: the primary key, so pages stay put. */
    order?: string[];
    /** MongoDB: a filter and a sort as Extended JSON. */
    mongoFilter?: string;
    mongoSort?: string;
  },
) => callAction<ActionResult<DocumentsPage | RowsPage>>("database-explorer/explorerRows", [serviceId, input]);

/** Redis / Valkey keys matching a pattern, a page at a time (cursor "0" starts; "0" back means the end). */
export const explorerKeys = (
  serviceId: string,
  input: {
    database: string;
    pattern?: string;
    cursor?: string;
  },
) =>
  callAction<
    ActionResult<{
      cursor: string;
      keys: KeyInfo[];
    }>
  >("database-explorer/explorerKeys", [serviceId, input]);

/** One key: its type, TTL, size and a page of its value. */
export const explorerKey = (
  serviceId: string,
  input: {
    database: string;
    key: string;
    at?: string;
  },
) => callAction<ActionResult<KeyValue>>("database-explorer/explorerKey", [serviceId, input]);

/**
 * Runs a query (SQL, a Redis command, or a MongoDB operation). Errors of the database come back as
 * `error`, with the time taken; read only mode is enforced by the database where it can be.
 */
export const explorerQuery = (
  serviceId: string,
  input: {
    database: string;
    query: string;
    /** On unless turned off: the query runs where it cannot change data. */
    readOnly?: boolean;
    /** MongoDB: the collection, the operation and (for distinct) the field. */
    collection?: string;
    operation?: "find" | "insert" | "update" | "count" | "delete" | "aggregate" | "distinct";
    field?: string;
  },
) => callAction<ActionResult<ExplorerQueryResult>>("database-explorer/explorerQuery", [serviceId, input]);

/**
 * Saves edits, new rows and deleted rows of one table together, in one transaction: all of
 * them or, when one row changed or went since it was shown, none.
 */
export const explorerSaveChanges = (
  serviceId: string,
  input: {
    database: string;
    table: string;
    schema?: string | null;
    updates?: {
      key: {
        column: string;
        value: string;
      }[];
      values: Record<string, string | null>;
      original?: Record<string, string | null>;
    }[];
    inserts?: {
      values: Record<string, string | null>;
    }[];
    deletes?: {
      key: {
        column: string;
        value: string;
      }[];
      original?: Record<string, string | null>;
    }[];
  },
) =>
  callAction<
    ActionResult<{
      updated: number;
      inserted: number;
      deleted: number;
    }>
  >("database-explorer/explorerSaveChanges", [serviceId, input]);

/** Replaces one MongoDB document (found by its _id) with an edited one. */
export const explorerEditDocument = (
  serviceId: string,
  input: {
    database: string;
    collection: string;
    id: string;
    document: string;
    /** The version of the document as it was shown (from explorerRows): a document changed since is not overwritten. */
    version?: string;
  },
) => callAction<ActionResult>("database-explorer/explorerEditDocument", [serviceId, input]);
