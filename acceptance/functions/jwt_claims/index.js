// Answers with the `sub` and `role` of the claims verified by the host; a
// second `x-chispa-claims` value would make the JSON invalid.
Deno.serve((req) => {
  const raw = req.headers.get("x-chispa-claims");
  const claims = JSON.parse(raw);
  return Response.json({ sub: claims.sub, role: claims.role });
});
