// Echoes the request in a form that is the same on both tiers: the path
// without the `/<project>/<function>` prefix, whose function name differs.

// 32-bit FNV-1a of the bytes, in hex (there is no `crypto.subtle`).
function fnv1a(bytes: Uint8Array): string {
  let hash = 0x811c9dc5;
  for (const byte of bytes) {
    hash = Math.imul(hash ^ byte, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, "0");
}

Deno.serve(async (req: Request): Promise<Response> => {
  const url = new URL(req.url);
  const body = new Uint8Array(await req.arrayBuffer());
  return Response.json({
    method: req.method,
    path: "/" + url.pathname.split("/").slice(3).join("/"),
    query: url.search,
    greeting: Deno.env.get("PARITY_GREETING") ?? null,
    body_length: body.length,
    body_fnv1a: fnv1a(body),
  });
});
