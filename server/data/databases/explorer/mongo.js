
const input = JSON.parse(Buffer.from((() => { const fs = require("fs"); const t = fs.readFileSync(process.env.SERVE_INPUT_FILE, "utf8"); fs.unlinkSync(process.env.SERVE_INPUT_FILE); return t; })(), "base64").toString("utf8"));
const ej = (s, fallback) => (s === undefined || s === null || String(s).trim() === "" ? fallback : EJSON.parse(String(s), { relaxed: false }));
const out = (d) => { const s = EJSON.stringify(d, { relaxed: false }); return s.length > 200000 ? EJSON.stringify({ _id: d && d._id, "(too large to show)": s.length + " characters" }, { relaxed: false }) : s; };
// A fingerprint of a document as stored (canonical Extended JSON, so types count): an edit is saved
// only over the document it was made from. A hash keeps the request small; it guards against
// mistakes, not against someone who can edit the collection anyway.
const version = (d) => {
  const s = EJSON.stringify(d, { relaxed: false });
  let h1 = 0xdeadbeef ^ s.length, h2 = 0x41c6ce57 ^ s.length;
  for (let i = 0; i < s.length; i++) { const ch = s.charCodeAt(i); h1 = Math.imul(h1 ^ ch, 2654435761); h2 = Math.imul(h2 ^ ch, 1597334677); }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507) ^ Math.imul(h2 ^ (h2 >>> 13), 3266489909);
  h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507) ^ Math.imul(h1 ^ (h1 >>> 13), 3266489909);
  return s.length.toString(16) + "-" + (h1 >>> 0).toString(16) + (h2 >>> 0).toString(16);
};
const take = (cursor, n) => { const docs = []; while (docs.length < n && cursor.hasNext()) docs.push(out(cursor.next())); return { docs, more: cursor.hasNext() }; };
const ms = input.timeoutMs;
const writes = (v) => Array.isArray(v) ? v.some(writes) : !!v && typeof v === "object" && Object.entries(v).some(([k, x]) => k === "$out" || k === "$merge" || writes(x));
let result;
try {
  // Checked by the server action too: read only runs reads, and pipelines without $out or $merge.
  if (input.readOnly && !["overview", "structure", "documents", "find", "aggregate", "count", "distinct"].includes(input.op)) throw new Error(input.op + " changes data, so it is not allowed in read only mode.");
  const d = db.getSiblingDB(input.db);
  const coll = () => d.getCollection(input.collection);
  switch (input.op) {
    case "overview": {
      const dbs = db.adminCommand({ listDatabases: 1 }).databases.map((x) => ({ name: x.name, size: Number(x.sizeOnDisk) }));
      const colls = d.getCollectionInfos({}, { nameOnly: false }).filter((c) => !c.name.startsWith("system.")).slice(0, 2000);
      const tables = colls.map((c, i) => {
        const kind = c.type === "view" ? "view" : c.type === "timeseries" ? "time series" : "collection";
        let rows = null, bytes = null;
        // Sizes of the first 300 only: each is a round trip.
        if (kind !== "view" && i < 300) try { const s = d.getCollection(c.name).aggregate([{ $collStats: { storageStats: {} } }]).toArray()[0].storageStats; rows = Number(s.count); bytes = Number(s.totalSize); } catch (e) {}
        return { name: c.name, kind, rows, bytes };
      });
      result = { databases: dbs, tables };
      break;
    }
    case "structure": {
      const exists = d.getCollectionInfos({ name: input.collection }).length > 0;
      if (!exists) { result = { found: false }; break; }
      let indexes = [];
      try { indexes = coll().getIndexes().map((i) => ({ name: i.name, key: out(i.key), unique: !!i.unique })); } catch (e) {}
      const fields = {};
      coll().find({}).limit(100).maxTimeMS(ms).forEach((doc) => {
        for (const [k, v] of Object.entries(doc)) {
          const t = v === null ? "null" : Array.isArray(v) ? "array" : v instanceof Date ? "date" : typeof v === "object" ? (v._bsontype || "object") : typeof v;
          (fields[k] = fields[k] || {})[t] = (fields[k][t] || 0) + 1;
        }
      });
      result = { found: true, indexes, fields };
      break;
    }
    case "documents": {
      const filter = ej(input.filter, {});
      const sort = ej(input.sort, null);
      let c = coll().find(filter).maxTimeMS(ms).skip(input.skip).limit(input.limit);
      if (sort) c = c.sort(sort);
      const found = c.toArray();
      const total = coll().countDocuments(filter, { limit: input.countCap + 1, maxTimeMS: ms });
      result = { docs: found.map(out), versions: found.map(version), total: Number(total) };
      break;
    }
    case "find": {
      result = take(coll().find(ej(input.query, {})).maxTimeMS(ms).limit(input.limit + 1), input.limit);
      break;
    }
    case "aggregate": {
      const pipeline = ej(input.query, []);
      if (!Array.isArray(pipeline)) throw new Error("A pipeline is a list of stages, like [{ \"$match\": {} }].");
      if (input.readOnly && writes(pipeline)) throw new Error("$out and $merge write to a collection, so they are not allowed in read only mode.");
      result = take(coll().aggregate(pipeline, { maxTimeMS: ms }), input.limit);
      break;
    }
    case "count": {
      result = { count: Number(coll().countDocuments(ej(input.query, {}), { maxTimeMS: ms })) };
      break;
    }
    case "distinct": {
      const values = coll().distinct(input.field, ej(input.query, {}), { maxTimeMS: ms });
      result = { docs: values.slice(0, input.limit).map((v) => out({ value: v })), more: values.length > input.limit };
      break;
    }
    case "insert": {
      const docs = ej(input.query, null);
      const list = Array.isArray(docs) ? docs : [docs];
      if (!list.length || list.some((x) => !x || typeof x !== "object" || Array.isArray(x))) throw new Error("Insert takes a document or a list of documents.");
      const n = Object.keys(coll().insertMany(list).insertedIds).length;
      result = { affected: n, message: n + (n === 1 ? " document" : " documents") + " inserted" };
      break;
    }
    case "update": {
      const q = ej(input.query, null);
      if (!q || typeof q !== "object" || !q.filter || !q.update) throw new Error("Update takes { \"filter\": {…}, \"update\": {…} }.");
      const r = coll().updateMany(q.filter, q.update);
      result = { affected: Number(r.modifiedCount), message: r.modifiedCount + " changed of " + r.matchedCount + " matched" };
      break;
    }
    case "replace": {
      const id = ej(input.id, undefined);
      const doc = ej(input.query, null);
      if (id === undefined) throw new Error("The document has no _id.");
      if (!doc || typeof doc !== "object" || Array.isArray(doc)) throw new Error("A document is an object, like { \"name\": \"Ada\" }.");
      if (doc._id !== undefined && EJSON.stringify(doc._id, { relaxed: false }) !== EJSON.stringify(id, { relaxed: false })) throw new Error("The _id of a document cannot change.");
      delete doc._id;
      if (!input.version) {
        // From the API without a version: saved over whatever the document holds now.
        const r = coll().replaceOne({ _id: id }, doc);
        result = { affected: Number(r.matchedCount), message: r.matchedCount ? "1 document saved" : "the document is gone" };
        break;
      }
      const current = coll().findOne({ _id: id });
      if (!current) { result = { affected: 0 }; break; }
      // Shown cut short, so the edit was made from the placeholder: saving it would lose the document.
      if (EJSON.stringify(current, { relaxed: false }).length > 200000) throw new Error("This document is too large to edit here. Change it in the Query tab.");
      if (version(current) !== input.version) { result = { affected: 0, stale: true }; break; }
      // The filter matches the document as just read, so a change between the read and the write is not overwritten.
      const r = coll().replaceOne({ _id: id, $expr: { $eq: ["$$ROOT", { $literal: current }] } }, doc);
      result = r.matchedCount ? { affected: 1, message: "1 document saved" } : { affected: 0, stale: true };
      break;
    }
    case "delete": {
      const r = coll().deleteMany(ej(input.query, {}));
      result = { affected: Number(r.deletedCount), message: r.deletedCount + (r.deletedCount === 1 ? " document" : " documents") + " deleted" };
      break;
    }
    default:
      throw new Error("Unknown operation");
  }
} catch (e) {
  result = { error: String((e && (e.errmsg || e.message)) || e) };
}
print("SERVE_JSON" + JSON.stringify(result));
