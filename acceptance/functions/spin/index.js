// Spins forever: only the CPU limit stops it.
Deno.serve(() => {
  while (true) {}
});
