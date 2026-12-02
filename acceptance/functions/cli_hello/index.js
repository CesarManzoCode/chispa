// One console line per invocation, for `chispa logs`.
Deno.serve(() => {
  console.log("hello from cli");
  return new Response("hello");
});
