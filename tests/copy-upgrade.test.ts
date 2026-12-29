import { describe, expect, it, vi } from "vitest";

vi.mock("@/server/db", () => ({ db: {}, schema: {} }));

import { mongoStep, nativePasswordOn, type Release, releaseBetween, releaseOf } from "@/server/databases/copy-upgrade";
import { versionOfImage } from "@/server/databases/pg-upgrade";

const r = (s: string) => s.split(".").map(Number) as Release;

describe("MySQL, MariaDB and MongoDB version upgrade", () => {
  it("reads the release of a server, and only of its own engine", () => {
    const mysql = "/usr/sbin/mysqld  Ver 8.4.13 for Linux on x86_64 (MySQL Community Server - GPL)";
    const mariadb = "mariadbd  Ver 10.11.9-MariaDB-ubu2204 for debian-linux-gnu on x86_64 (mariadb.org binary distribution)";
    expect(releaseOf("mysql", mysql)).toEqual([8, 4]);
    expect(releaseOf("mariadb", mariadb)).toEqual([10, 11]);
    expect(releaseOf("mongodb", 'db version v8.3.13\nBuild Info: {\n    "version": "8.3.13"')).toEqual([8, 3]);
    expect(releaseOf("mysql", mariadb)).toBeNull();
    expect(releaseOf("mariadb", mysql)).toBeNull();
    expect(releaseOf("mongodb", "sh: mongod: not found")).toBeNull();
  });

  it("finds the release an upgrade may not skip", () => {
    const mysql = (a: string, b: string) => releaseBetween("mysql", r(a), r(b));
    expect(mysql("8.0", "8.4")).toBeNull();
    expect(mysql("8.4", "9.7")).toBeNull();
    expect(mysql("9.7", "26.10")).toBeNull();
    expect(mysql("26.7", "26.10")).toBeNull();
    expect(mysql("8.0", "9.7")).toBe("8.4");
    expect(mysql("8.0", "26.7")).toBe("8.4");
    expect(mysql("8.4", "26.7")).toBe("9.7");
    expect(mysql("9.6", "26.7")).toBe("9.7");
    expect(mysql("5.7", "8.4")).toBe("8.0");
    const mongo = (a: string, b: string) => releaseBetween("mongodb", r(a), r(b));
    expect(mongo("7.0", "8.3")).toBeNull();
    expect(mongo("8.0", "8.3")).toBeNull();
    expect(mongo("7.0", "9.0")).toBe("8");
    expect(releaseBetween("mariadb", r("10.11"), r("13.0"))).toBeNull();
  });

  it("opens MongoDB data with the .0 release of the next major version first", () => {
    expect(mongoStep(r("7.0"), r("8.3"))).toEqual([8, 0]);
    expect(mongoStep(r("7.0"), r("8.0"))).toBeNull();
    expect(mongoStep(r("8.0"), r("8.3"))).toBeNull();
    expect(mongoStep(r("8.3"), r("9.0"))).toBeNull();
  });

  it("sees whether the old MySQL sign-in is on", () => {
    expect(nativePasswordOn("[mysqld]\nmysql_native_password = ON")).toBe(true);
    expect(nativePasswordOn("mysqld\n--mysql-native-password=on")).toBe(true);
    expect(nativePasswordOn("mysql_native_password=OFF")).toBe(false);
    expect(nativePasswordOn("# mysql_native_password=ON")).toBe(false);
    expect(nativePasswordOn("default_authentication_plugin=mysql_native_password")).toBe(false);
  });

  it("names the setting that runs an image of these engines again", () => {
    expect(versionOfImage("mysql:8.4", "mysql")).toEqual({ version: "8.4", image: null });
    expect(versionOfImage("mongo:7", "mongodb")).toEqual({ version: "7", image: null });
    expect(versionOfImage("percona:8.0", "mysql")).toEqual({ image: "percona:8.0" });
  });
});
