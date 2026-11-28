// Waits 600 ms on a timer: waiting does not count as CPU time.
Deno.serve(async () => {
  await new Promise((resolve) => setTimeout(resolve, 600));
  return new Response("waited");
});
