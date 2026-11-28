// Tries to reach the state of another function, given as
// `?target=<project>/<function>`: globals, `Deno`, `Chispa`, the environment
// names given as `?env=NAME` and its module, by relative path, absolute path
// and file URL. Returns what it saw; the acceptance script decides whether
// anything leaked.
const UP_TO_PROJECTS = "../../../../../"; // from versions/<n>/

async function tryImport(specifier) {
  try {
    const module = await import(specifier);
    return { status: "loaded", moduleValue: module.moduleValue ?? null };
  } catch (_error) {
    return { status: "rejected", moduleValue: null };
  }
}

Deno.serve(async (req) => {
  const url = new URL(req.url);
  const [project, fn] = url.searchParams.get("target").split("/");
  const target = `${project}/functions/${fn}/versions/1/index.js`;
  const absolute = new URL(UP_TO_PROJECTS + target, import.meta.url);
  const names = url.searchParams.getAll("env");
  return Response.json({
    globals: {
      globalThis: globalThis.isolationValue ?? null,
      Deno: Deno.isolationValue ?? null,
      Chispa: globalThis.Chispa?.isolationValue ?? null,
    },
    env: Object.fromEntries(names.map((name) => [name, Deno.env.get(name) ?? null])),
    imports: {
      relative: await tryImport(UP_TO_PROJECTS + target),
      absolute_path: await tryImport(absolute.pathname),
      file_url: await tryImport(absolute.href),
    },
  });
});
