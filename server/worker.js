// Sonus accounts: a name, a password and the synced data (Cloudflare Worker + D1).
// The password never arrives here: the app sends a key derived from it (Argon2id), and the data is encrypted with a key this server never sees.
const MINUTE = 60_000, DAY = 86_400_000, YEAR = 365 * DAY;
const MAX_DOC = 1_400_000, MAX_USER = 30_000_000, MAX_DOCS = 3000, PAGE = 3_000_000;
const NAME = /^[\p{L}\p{N}][\p{L}\p{N} ._-]{1,22}[\p{L}\p{N}]$/u, KEY = /^[A-Za-z0-9+/]{43}=$/, BOX = /^[A-Za-z0-9+/=]{40,200}$/, DOC = /^[a-z]{1,12}(:[A-Za-z0-9:-]{1,60})?$/;

class Refusal extends Error { constructor(status, code, extra = {}) { super(code); this.status = status; this.extra = extra; } }
const hex = (bytes) => [...new Uint8Array(bytes)].map((byte) => byte.toString(16).padStart(2, "0")).join("");
const digest = async (text) => hex(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)));
const random = () => hex(crypto.getRandomValues(new Uint8Array(32)));
const plain = (name) => name.normalize("NFKC").toLowerCase();
const wanted = (value, shape, code = "bad_request") => { if (typeof value !== "string" || !shape.test(value)) throw new Refusal(400, code); return value; };
const equal = (first, second) => { let sum = first.length ^ second.length; for (let index = 0; index < first.length; index++) sum |= first.charCodeAt(index) ^ second.charCodeAt(index % second.length); return sum === 0; };

/** Counts tries: past `most` in the window everything is refused until it ends. */
async function limited(db, who, most, window) {
    const now = Date.now();
    const row = await db.prepare("INSERT INTO attempts (who, count, until) VALUES (?1, 1, ?2) ON CONFLICT(who) DO UPDATE SET count = CASE WHEN until < ?3 THEN 1 ELSE count + 1 END, until = CASE WHEN until < ?3 THEN ?2 ELSE until END RETURNING count, until").bind(who, now + window, now).first();
    if (row.count > most) throw new Refusal(429, "too_many", { wait: Math.ceil((row.until - now) / 1000) });
}
async function session(db, user) {
    const token = random();
    await db.prepare("INSERT INTO sessions (token, user, used) VALUES (?, ?, ?)").bind(await digest(token), user, Date.now()).run();
    return token;
}
async function signedIn(db, request) {
    const token = (request.headers.get("authorization") || "").replace(/^Bearer /, "");
    if (!/^[0-9a-f]{64}$/.test(token)) throw new Refusal(401, "signed_out");
    const hashed = await digest(token), now = Date.now();
    const row = await db.prepare("SELECT user, used FROM sessions WHERE token = ? AND used > ?").bind(hashed, now - YEAR).first();
    if (!row) throw new Refusal(401, "signed_out");
    if (now - row.used > DAY) await db.prepare("UPDATE sessions SET used = ? WHERE token = ?").bind(now, hashed).run();
    return { id: row.user, token: hashed };
}
/** The user whose `field` ("login" or "recovery") matches; unknown names and wrong keys look the same. */
async function proven(db, body, field, ip) {
    const name = plain(wanted(body.name, NAME, "wrong"));
    await limited(db, `try:${ip}`, 40, 15 * MINUTE);
    await limited(db, `try:${await digest(name)}:${ip}`, 10, 15 * MINUTE);
    await limited(db, `try:${await digest(name)}`, 60, 60 * MINUTE);
    const user = await db.prepare("SELECT * FROM users WHERE name = ?").bind(name).first();
    const given = await digest(`${user ? user.salt : "nobody"}:${wanted(body.key, KEY, "wrong")}`);
    if (!user || !equal(given, user[field])) throw new Refusal(403, "wrong");
    return user;
}

const actions = {
    async register(db, body, ip) {
        const shown = wanted(body.name, NAME, "bad_name").replace(/ +/g, " ");
        for (const key of ["key", "recovery"]) wanted(body[key], KEY);
        for (const box of ["box", "recoveryBox"]) wanted(body[box], BOX);
        await limited(db, `new:${ip}`, 8, DAY);
        const salt = random();
        const made = await db.prepare("INSERT INTO users (name, shown, salt, login, box, recovery, recoveryBox, created) VALUES (?,?,?,?,?,?,?,?) ON CONFLICT(name) DO NOTHING RETURNING id")
            .bind(plain(shown), shown, salt, await digest(`${salt}:${body.key}`), body.box, await digest(`${salt}:${body.recovery}`), body.recoveryBox, Date.now()).first();
        if (!made) throw new Refusal(409, "name_taken");
        return { token: await session(db, made.id), name: shown };
    },
    async login(db, body, ip) { const user = await proven(db, body, "login", ip); return { token: await session(db, user.id), name: user.shown, box: user.box }; },
    async recover(db, body, ip) { const user = await proven(db, body, "recovery", ip); return { name: user.shown, box: user.recoveryBox }; },
    /** New password and recovery code, proven with the old password or the old code. Every other device has to sign in again. */
    async renew(db, body, ip) {
        const user = await proven(db, body, body.with === "recovery" ? "recovery" : "login", ip);
        const next = body.next || {};
        for (const key of ["key", "recovery"]) wanted(next[key], KEY);
        for (const box of ["box", "recoveryBox"]) wanted(next[box], BOX);
        const salt = random();
        await db.batch([
            db.prepare("UPDATE users SET salt = ?, login = ?, box = ?, recovery = ?, recoveryBox = ? WHERE id = ?").bind(salt, await digest(`${salt}:${next.key}`), next.box, await digest(`${salt}:${next.recovery}`), next.recoveryBox, user.id),
            db.prepare("DELETE FROM sessions WHERE user = ?").bind(user.id),
        ]);
        return { token: await session(db, user.id), name: user.shown };
    },
    async erase(db, body, ip) {
        const user = await proven(db, body, "login", ip);
        await db.batch(["DELETE FROM docs WHERE user = ?", "DELETE FROM sessions WHERE user = ?", "DELETE FROM users WHERE id = ?"].map((text) => db.prepare(text).bind(user.id)));
        return {};
    },
};

async function pull(db, user, since) {
    const { results } = await db.prepare("SELECT id, version, seq, size FROM docs WHERE user = ? AND seq > ? ORDER BY seq LIMIT 200").bind(user, since).all();
    let total = 0;
    const part = results.filter((row) => (total += row.size) <= PAGE || total === row.size);
    if (!part.length) return { docs: [], more: false };
    const last = part[part.length - 1].seq;
    const { results: docs } = await db.prepare("SELECT id, version, seq, data FROM docs WHERE user = ? AND seq > ? AND seq <= ? ORDER BY seq").bind(user, since, last).all();
    return { docs, more: part.length < results.length || results.length === 200 };
}
async function put(db, user, id, body) {
    wanted(id, DOC);
    if (typeof body.data !== "string" || !Number.isInteger(body.version) || body.version < 0) throw new Refusal(400, "bad_request");
    const size = body.data.length;
    if (size > MAX_DOC) throw new Refusal(413, "too_big");
    const used = await db.prepare("SELECT COALESCE(SUM(size), 0) AS size, COUNT(*) AS docs FROM docs WHERE user = ? AND id <> ?").bind(user, id).first();
    if (used.size + size > MAX_USER || used.docs >= MAX_DOCS) throw new Refusal(413, "full");
    const write = body.version === 0
        ? db.prepare("INSERT INTO docs (user, id, version, seq, size, data) VALUES (?1, ?2, 1, (SELECT seq + 1 FROM users WHERE id = ?1), ?3, ?4) ON CONFLICT DO NOTHING RETURNING version").bind(user, id, size, body.data)
        : db.prepare("UPDATE docs SET version = version + 1, seq = (SELECT seq + 1 FROM users WHERE id = ?1), size = ?3, data = ?4 WHERE user = ?1 AND id = ?2 AND version = ?5 RETURNING version").bind(user, id, size, body.data, body.version);
    const [written] = await db.batch([write, db.prepare("UPDATE users SET seq = seq + 1 WHERE id = ?").bind(user)]);
    if (!written.results.length) throw new Refusal(409, "changed");
    return { version: written.results[0].version };
}

async function answer(request, db) {
    const url = new URL(request.url), [, first, ...rest] = url.pathname.split("/"), method = request.method;
    if (method === "GET" && first === "") return { sonus: "accounts", version: 1 };
    if (Number(request.headers.get("content-length") || 0) > MAX_DOC + 10_000) throw new Refusal(413, "too_big");
    const body = method === "GET" ? {} : await request.json().catch(() => { throw new Refusal(400, "bad_request"); });
    if (!body || typeof body !== "object") throw new Refusal(400, "bad_request");
    if (method === "POST" && Object.hasOwn(actions, first)) {
        // Addresses are only kept as a daily hash, to count tries
        const ip = (await digest(`${request.headers.get("cf-connecting-ip") || "local"}|${Math.floor(Date.now() / DAY)}`)).slice(0, 24);
        return actions[first](db, body, ip);
    }
    const user = await signedIn(db, request);
    if (method === "POST" && first === "logout") { await db.prepare("DELETE FROM sessions WHERE token = ?").bind(user.token).run(); return {}; }
    if (method === "GET" && first === "docs") return pull(db, user.id, Number(url.searchParams.get("since")) || 0);
    if (method === "PUT" && first === "docs") return put(db, user.id, decodeURIComponent(rest.join("/")), body);
    throw new Refusal(404, "not_found");
}

export default {
    async fetch(request, env) {
        const reply = (status, body) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json", "cache-control": "no-store" } });
        try { return reply(200, await answer(request, env.DB)); } catch (error) {
            if (error instanceof Refusal) return reply(error.status, { error: error.message, ...error.extra });
            console.error(error.message);
            return reply(500, { error: "server" });
        }
    },
    /** Once a day: old sessions and counters go away. */
    async scheduled(_event, env) {
        await env.DB.batch([env.DB.prepare("DELETE FROM attempts WHERE until < ?").bind(Date.now()), env.DB.prepare("DELETE FROM sessions WHERE used < ?").bind(Date.now() - YEAR)]);
    },
};
