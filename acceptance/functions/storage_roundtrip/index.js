// Uploads, lists, downloads and deletes one object in the Storage of
// `chispa services` (STORAGE_URL and SERVICE_KEY are project secrets), and
// tries a destination outside its egress list.
Deno.serve(async () => {
  const base = `${Deno.env.get("STORAGE_URL")}/storage/v1/object`;
  const auth = { authorization: `Bearer ${Deno.env.get("SERVICE_KEY")}` };
  const object = `${base}/media/notes/hola.txt`;

  const upload = await fetch(object, {
    method: "POST",
    headers: { ...auth, "content-type": "text/plain" },
    body: "hola storage",
  });
  const list = await fetch(`${base}/list/media`, {
    method: "POST",
    headers: { ...auth, "content-type": "application/json" },
    body: JSON.stringify({ prefix: "notes" }),
  });
  const download = await fetch(object, { headers: auth });
  const remove = await fetch(object, { method: "DELETE", headers: auth });
  const after = await fetch(object, { headers: auth });
  await after.body.cancel();

  let blocked = null;
  try {
    await fetch("http://127.0.0.1:1/");
  } catch (e) {
    blocked = e.constructor.name;
  }
  return Response.json({
    upload: { status: upload.status, body: await upload.json() },
    list: { status: list.status, body: await list.json() },
    download: { status: download.status, body: await download.text() },
    remove: remove.status,
    after_remove: after.status,
    blocked,
  });
});
