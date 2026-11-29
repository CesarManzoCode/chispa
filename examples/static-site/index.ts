// Serves the files of this directory under `/<project>/<function>/`: `/` is
// `index.html`, an unknown path is `404.html` with status 404. Every file has
// a strong `ETag`; a GET whose `If-None-Match` lists it gets 304.
import index from "./index.html" with { type: "text" };
import style from "./style.css" with { type: "text" };
import notFound from "./404.html" with { type: "text" };

const HTML = "text/html; charset=utf-8";

// FNV-1a over the UTF-8 bytes, plus the length: enough to tell versions apart.
function etag(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let hash = 0x811c9dc5;
  for (const byte of bytes) {
    hash ^= byte;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return `"${hash.toString(16).padStart(8, "0")}-${bytes.length.toString(16)}"`;
}

type Asset = { body: string; type: string; etag: string };

function file(body: string, type: string): Asset {
  return { body, type, etag: etag(body) };
}

const FILES: Record<string, Asset> = {
  "": file(index, HTML),
  "index.html": file(index, HTML),
  "style.css": file(style, "text/css; charset=utf-8"),
};
const NOT_FOUND = file(notFound, HTML);

// `If-None-Match` matches with the weak comparison of RFC 9110 §13.1.2.
function matches(header: string | null, tag: string): boolean {
  if (header === null) return false;
  return header.split(",").some((item) => {
    const candidate = item.trim();
    return candidate === "*" || candidate.replace(/^W\//, "") === tag;
  });
}

Deno.serve((req) => {
  if (req.method !== "GET" && req.method !== "HEAD") {
    return new Response(null, { status: 405, headers: { allow: "GET, HEAD" } });
  }
  // Drop `/<project>/<function>` from the path.
  const rest = new URL(req.url).pathname.split("/").slice(3).join("/");
  const found = FILES[rest];
  const served = found ?? NOT_FOUND;
  const headers = { etag: served.etag, "cache-control": "no-cache" };
  if (found && matches(req.headers.get("if-none-match"), served.etag)) {
    return new Response(null, { status: 304, headers });
  }
  return new Response(req.method === "HEAD" ? null : served.body, {
    status: found ? 200 : 404,
    headers: { ...headers, "content-type": served.type },
  });
});
