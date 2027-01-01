// mongosh throws on a failed command (at the top level only: it awaits there), and the error's
// code is what tells "not started yet".
let status;
try { status = db.adminCommand({ replSetGetStatus: 1 }); } catch (e) { status = { ok: 0, code: e.code, errmsg: e.message }; }
if (status.code === 94) {
  db.adminCommand({ replSetInitiate: { _id: want.set, members: [{ _id: 0, host: want.self }] } });
  print("initiated");
} else {
  const conf = db.adminCommand({ replSetGetConfig: 1 }).config;
  const me = conf.members.find((m) => m.host === want.self);
  if (!me || status.myState === 10) {
    // Not in its own set (it was a replica): it becomes the only member, under the database's name.
    const keep = me ?? conf.members.find((m) => m.self) ?? conf.members[0];
    conf.members = [{ _id: keep._id, host: want.self, priority: 1, votes: 1 }];
    conf.version++;
    db.adminCommand({ replSetReconfig: conf, force: true });
    print("repaired");
  }
}
for (let i = 0; i < 60 && !db.hello().isWritablePrimary; i++) sleep(1000);
if (!db.hello().isWritablePrimary) throw new Error("the database did not become the replica set's primary");
let conf = db.adminCommand({ replSetGetConfig: 1 }).config;
const hosts = conf.members.map((m) => m.host);
const extra = conf.members.filter((m) => m.host !== want.self && !want.members.includes(m.host));
const missing = want.members.filter((h) => !hosts.includes(h));
if (extra.length || missing.length) {
  let next = Math.max(...conf.members.map((m) => m._id)) + 1;
  conf.members = conf.members.filter((m) => !extra.includes(m));
  for (const host of missing) conf.members.push({ _id: next++, host, priority: 0, votes: 0 });
  conf.version++;
  const res = db.adminCommand({ replSetReconfig: conf });
  if (!res.ok) throw new Error(res.errmsg);
  print("members " + (missing.length ? "+" + missing.length : "") + (extra.length ? " -" + extra.length : ""));
}
