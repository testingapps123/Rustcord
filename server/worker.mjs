// Cloudflare Worker entry: the registry with its rows in a D1 database
// (binding `DB`, table from schema.sql). See README.md for deploying it.

import { handle } from "./registry.mjs";

function d1Store(db) {
  return {
    async hello(key, now) {
      await db
        .prepare("INSERT INTO users (k, joined, seen, hidden) VALUES (?1, ?2, ?2, 0) ON CONFLICT(k) DO UPDATE SET seen = ?2, hidden = 0")
        .bind(key, now)
        .run();
    },
    async hide(key) {
      await db.prepare("UPDATE users SET hidden = 1 WHERE k = ?1").bind(key).run();
    },
    async lookup(keys) {
      const marks = keys.map((_, i) => `?${i + 1}`).join(", ");
      const { results } = await db.prepare(`SELECT k, joined, seen FROM users WHERE hidden = 0 AND k IN (${marks})`).bind(...keys).all();
      const users = {};
      for (const row of results) users[row.k] = [row.joined, row.seen];
      return users;
    },
  };
}

export default {
  async fetch(request, env) {
    try {
      return await handle(request, d1Store(env.DB));
    } catch (e) {
      console.error(e);
      return new Response(JSON.stringify({ error: "server error" }), { status: 500, headers: { "content-type": "application/json" } });
    }
  },
};
