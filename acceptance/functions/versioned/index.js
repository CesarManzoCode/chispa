// hot_deploy.py rewrites VERSION before each deploy.
const VERSION = 1;

// Takes about 50 ms, so requests are in flight while a deploy lands.
Deno.serve(async () => {
  await new Promise((resolve) => setTimeout(resolve, 50));
  return new Response(JSON.stringify({ version: VERSION }), {
    headers: { "content-type": "application/json" },
  });
});
