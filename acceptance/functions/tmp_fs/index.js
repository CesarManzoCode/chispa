// `?step=write` writes and reads back /tmp/note.txt and tries two paths
// outside /tmp/; `?step=check` says whether /tmp/note.txt exists in this
// isolate.
const PATH = "/tmp/note.txt";

async function errorName(action) {
  try {
    await action();
    return "none";
  } catch (error) {
    return error.constructor.name;
  }
}

Deno.serve(async (req) => {
  const step = new URL(req.url).searchParams.get("step");
  if (step === "write") {
    await Chispa.tmp.writeTextFile(PATH, "hola-tmp");
    return Response.json({
      read: await Chispa.tmp.readTextFile(PATH),
      etc_passwd: await errorName(() => Chispa.tmp.readTextFile("/etc/passwd")),
      dotdot: await errorName(() => Chispa.tmp.writeTextFile("/tmp/../x", "x")),
    });
  }
  let exists = true;
  try {
    await Chispa.tmp.readTextFile(PATH);
  } catch {
    exists = false;
  }
  return Response.json({ exists });
});
