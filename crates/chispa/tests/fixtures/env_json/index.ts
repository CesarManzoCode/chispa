type Loose = Record<string, unknown>;

Deno.serve((_req: Request): Response =>
  Response.json({ ok: true, env: Deno.env.get("X") }, {
    headers: {
      // Internals must not be reachable from function code.
      "x-internals": [
        typeof (Deno as unknown as Loose).core,
        typeof (globalThis as unknown as Loose).__bootstrap,
      ].join(","),
      "x-uuid": crypto.randomUUID(),
    },
  })
);
