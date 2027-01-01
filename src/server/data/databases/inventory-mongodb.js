const digest = (x) => require("crypto").createHash("sha256").update(EJSON.stringify(x)).digest("hex").slice(0, 8);
for (const { name } of a.adminCommand({ listDatabases: 1, nameOnly: true }).databases) {
  if (name === "local" || name === "config") continue;
  const d = db.getSiblingDB(name);
  for (const c of d.getCollectionInfos()) {
    if (/^system\./.test(c.name) && c.name !== "system.js") continue;
    const at = JSON.stringify(name + "." + c.name);
    print(c.type + " " + at);
    if (c.type === "view") continue;
    for (const i of d.getCollection(c.name).getIndexes()) print("index " + at + " " + JSON.stringify(i.name) + " " + EJSON.stringify(i.key));
    print("rows " + at + " " + d.getCollection(c.name).countDocuments({}));
  }
}
for (const u of a.getCollection("system.users").find()) print("user " + JSON.stringify(u._id) + " " + digest([u.credentials, u.roles]));
for (const r of a.getCollection("system.roles").find()) print("role " + JSON.stringify(r._id) + " " + digest([r.privileges, r.roles]));