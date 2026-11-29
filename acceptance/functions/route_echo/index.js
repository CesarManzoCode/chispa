// Answers with its `NAME` and the parsed `x-chispa-route-params` header,
// or null without it.
Deno.serve((req) => {
  const params = req.headers.get("x-chispa-route-params");
  return Response.json({
    fn: Deno.env.get("NAME"),
    params: params === null ? null : JSON.parse(params),
  });
});
