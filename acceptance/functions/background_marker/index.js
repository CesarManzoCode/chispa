// `?write=<marker>` answers at once and, in the background, writes the
// marker to Chispa.tmp 300 ms later; `?read` answers with the marker, or
// "missing".
const PATH = "/tmp/marker.txt";

Deno.serve(async (req) => {
  const params = new URL(req.url).searchParams;
  const marker = params.get("write");
  if (marker !== null) {
    EdgeRuntime.waitUntil((async () => {
      await new Promise((resolve) => setTimeout(resolve, 300));
      await Chispa.tmp.writeTextFile(PATH, marker);
    })());
    return new Response("scheduled");
  }
  try {
    return new Response(await Chispa.tmp.readTextFile(PATH));
  } catch {
    return new Response("missing");
  }
});
