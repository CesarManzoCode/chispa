// Does everything a careless function could do with a secret: prints it
// with every console level, throws it in an error (`?throw=1`) and puts it
// in its response.
Deno.serve((req) => {
  const secret = Deno.env.get("LEAK_SECRET");
  console.log("secret:", secret);
  console.info({ secret });
  console.warn(`warn ${secret}`);
  console.error(new Error(`error ${secret}`));
  if (new URL(req.url).searchParams.get("throw") === "1") {
    throw new Error(`thrown ${secret}`);
  }
  return new Response(`value=${secret}`);
});
