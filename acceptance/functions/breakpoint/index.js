// inspector.py sets its breakpoint on the line of `const greeting`.
Deno.serve(() => {
  const greeting = "resumed";
  return new Response(greeting);
});
