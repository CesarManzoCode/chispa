// Small local inference: `POST` with `{"prompt"}` asks the llama-server at
// the secret AI_URL (OpenAI-compatible `/v1/chat/completions`) for a short,
// deterministic completion and answers `{"completion","completion_tokens"}`.
// The `host:port` of AI_URL must be in the `egress` of function.json.

function json(status: number, body: unknown): Response {
  return Response.json(body, { status });
}

Deno.serve(async (req) => {
  if (req.method !== "POST") return json(405, { error: "method_not_allowed" });
  let prompt;
  try {
    prompt = (await req.json()).prompt;
  } catch {
    // Handled below like a missing prompt.
  }
  if (typeof prompt !== "string" || prompt === "") return json(400, { error: "missing_prompt" });
  const base = Deno.env.get("AI_URL");
  if (base === undefined) return json(500, { error: "ai_url_not_set" });

  const upstream = await fetch(`${base.replace(/\/+$/, "")}/v1/chat/completions`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      messages: [{ role: "user", content: prompt }],
      temperature: 0,
      seed: 42,
      max_tokens: 16,
    }),
  });
  if (!upstream.ok) {
    await upstream.body?.cancel();
    return json(502, { error: "upstream_error", status: upstream.status });
  }
  const answer = await upstream.json();
  return json(200, {
    completion: answer.choices[0].message.content,
    completion_tokens: answer.usage.completion_tokens,
  });
});
