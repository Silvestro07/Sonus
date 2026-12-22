// The same server on this PC, for tests: deno run -A local.js [port] [database file]
import { DatabaseSync } from "node:sqlite";
import worker from "./worker.js";
const [port = "8787", file = ":memory:"] = Deno.args;
const sqlite = new DatabaseSync(file);
sqlite.exec(Deno.readTextFileSync(new URL("schema.sql", import.meta.url)));
const prepared = (text, values = []) => ({
    bind: (...given) => prepared(text, given),
    first: async () => sqlite.prepare(text).get(...values) ?? null,
    all: async () => ({ results: sqlite.prepare(text).all(...values) }),
    run: async () => ({ results: sqlite.prepare(text).all(...values) }),
});
const DB = { prepare: prepared, batch: async (list) => { sqlite.exec("BEGIN"); try { const done = []; for (const item of list) done.push(await item.all()); sqlite.exec("COMMIT"); return done; } catch (error) { sqlite.exec("ROLLBACK"); throw error; } } };
Deno.serve({ port: Number(port), hostname: "127.0.0.1" }, (request) => worker.fetch(request, { DB }));
