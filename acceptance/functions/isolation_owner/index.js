// Keeps the project secret OWNER_SECRET in every place another function
// might try to read: a global, a module variable (exported), `Deno` and
// `Chispa`. Answers with the secret's length only.
const secret = Deno.env.get("OWNER_SECRET");
export let moduleValue = null;

Deno.serve(() => {
  moduleValue = secret;
  globalThis.isolationValue = secret;
  Deno.isolationValue = secret;
  globalThis.Chispa ??= {};
  globalThis.Chispa.isolationValue = secret;
  return Response.json({ secret_length: secret?.length ?? null });
});
