// Counts, in a module variable, the invocations that carry
// `x-chispa-trigger: schedule`; any other request gets `{"count": n}`.
let count = 0;

Deno.serve((req) => {
  if (req.headers.get("x-chispa-trigger") === "schedule") {
    count += 1;
    return new Response("tick");
  }
  return Response.json({ count });
});
