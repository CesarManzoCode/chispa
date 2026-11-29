// Injectable faults: `?delay=<ms>` waits that long before answering and
// `?fail=1` throws.
Deno.serve(async (req) => {
  const query = new URL(req.url).searchParams;
  const delay = Number(query.get("delay") ?? 0);
  if (delay > 0) {
    await new Promise((resolve) => setTimeout(resolve, delay));
  }
  if (query.get("fail") === "1") {
    throw new Error("injected failure");
  }
  return new Response("ok");
});
