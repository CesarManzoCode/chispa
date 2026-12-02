// Waits 3000 ms on a timer, past its 1500 ms wall clock.
Deno.serve(async () => {
  await new Promise((resolve) => setTimeout(resolve, 3000));
  return new Response("too late");
});
