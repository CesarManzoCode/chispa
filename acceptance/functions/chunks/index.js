// Streams "chunk-0\n" .. "chunk-4\n", the first at once and then one every
// 200 ms.
const encoder = new TextEncoder();

Deno.serve(() => {
  let i = 0;
  const body = new ReadableStream({
    async pull(controller) {
      if (i > 0) {
        await new Promise((resolve) => setTimeout(resolve, 200));
      }
      if (i === 5) {
        controller.close();
        return;
      }
      controller.enqueue(encoder.encode(`chunk-${i++}\n`));
    },
  });
  return new Response(body, { headers: { "content-type": "text/plain" } });
});
