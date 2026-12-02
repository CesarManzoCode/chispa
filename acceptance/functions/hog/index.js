// Keeps allocating arrays: only the heap limit stops it.
Deno.serve(() => {
  const keep = [];
  while (true) {
    keep.push(new Array(100000).fill(keep.length));
  }
});
