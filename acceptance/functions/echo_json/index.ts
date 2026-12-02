// Echoes what the router handed to the function.
Deno.serve((req: Request): Response => {
  const url = new URL(req.url);
  return Response.json({
    method: req.method,
    path: url.pathname,
    query: url.search,
  });
});
