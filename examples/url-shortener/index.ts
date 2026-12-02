// URL shortener on the project's Postgres (`Chispa.pg`, secret
// DATABASE_URL, table in schema.sql). `POST` with `{"url"}` stores a new
// code and answers 201 `{"code"}`; a GET through the custom route
// `/s/:code` answers 302 to the stored URL, or 404 if the code is unknown.

const CODE_LENGTH = 8;

function json(status: number, body: unknown): Response {
  return Response.json(body, { status });
}

function newCode(): string {
  return crypto.randomUUID().replaceAll("-", "").slice(0, CODE_LENGTH);
}

async function create(req: Request): Promise<Response> {
  let url: URL;
  try {
    const body = await req.json();
    url = new URL(body.url);
  } catch {
    return json(400, { error: "invalid_url" });
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") {
    return json(400, { error: "invalid_url" });
  }
  // A collision on the primary key just draws another code.
  for (;;) {
    const code = newCode();
    try {
      await Chispa.pg.query("INSERT INTO links (code, url) VALUES ($1, $2)", [code, url.href]);
      return json(201, { code });
    } catch (e) {
      if (!(e instanceof Error) || !e.message.endsWith("(23505)")) throw e;
    }
  }
}

async function follow(code: string): Promise<Response> {
  const { rows } = await Chispa.pg.query("SELECT url FROM links WHERE code = $1", [code]);
  if (rows.length === 0) return json(404, { error: "not_found" });
  return Response.redirect(rows[0].url, 302);
}

Deno.serve((req) => {
  if (req.method === "POST") return create(req);
  const params = req.headers.get("x-chispa-route-params");
  const code = params === null ? undefined : JSON.parse(params).code;
  if (req.method === "GET" && typeof code === "string") return follow(code);
  return json(404, { error: "not_found" });
});
