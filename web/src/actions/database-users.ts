import { type ActionResult, callAction } from "@/lib/call-action";
import type { DatabaseUserAccess, DatabaseUserRow } from "@/lib/api-types";

/** The logins inside a database, with the access Serve gave the ones it made. */
export const listDatabaseUsers = (serviceId: string) =>
  callAction<
    ActionResult<{
      users: DatabaseUserRow[];
      databases: string[];
      mainDatabase: string;
    }>
  >("database-users/listDatabaseUsers", [serviceId]);

export const createDatabaseUser = (
  serviceId: string,
  input: {
    username: string;
    password?: string;
    access: DatabaseUserAccess;
    databases: string[];
  },
) =>
  callAction<
    ActionResult<{
      password: string;
      privateUrl: string;
      publicUrl: string | null;
      username: string;
    }>
  >("database-users/createDatabaseUser", [serviceId, input]);

export const changeDatabaseUserPassword = (serviceId: string, rawName: string, rawPassword?: string) =>
  callAction<
    ActionResult<{
      password: string;
      privateUrl: string;
      publicUrl: string | null;
      username: string;
    }>
  >("database-users/changeDatabaseUserPassword", [serviceId, rawName, rawPassword]);

export const setDatabaseUserAccess = (serviceId: string, rawName: string, rawAccess: DatabaseUserAccess, chosen: string[]) =>
  callAction<ActionResult>("database-users/setDatabaseUserAccess", [serviceId, rawName, rawAccess, chosen]);

export const deleteDatabaseUser = (serviceId: string, rawName: string) => callAction<ActionResult>("database-users/deleteDatabaseUser", [serviceId, rawName]);

/** Connection URLs of a login Serve made, with the password it stored. */
export const databaseUserUrls = (serviceId: string, rawName: string) =>
  callAction<
    ActionResult<{
      password: string;
      privateUrl: string;
      publicUrl: string | null;
      username: string;
    }>
  >("database-users/databaseUserUrls", [serviceId, rawName]);
