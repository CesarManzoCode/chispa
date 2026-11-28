// Fixed status and plain-text body.
Deno.serve(() =>
  new Response("created", {
    status: 201,
    headers: { "content-type": "text/plain" },
  })
);
