// Streams one chunk and then spins inside the stream's pull: only the CPU
// limit, still in force while the stream is open, stops it.
const encoder = new TextEncoder();

Deno.serve(() => {
  let sent = false;
  const body = new ReadableStream({
    async pull(controller) {
      if (!sent) {
        sent = true;
        controller.enqueue(encoder.encode("chunk-0\n"));
        return;
      }
      // Lets the first chunk reach the socket before spinning.
      await new Promise((resolve) => setTimeout(resolve, 50));
      while (true) {}
    },
  });
  return new Response(body, { headers: { "content-type": "text/plain" } });
});
