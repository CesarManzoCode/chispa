// Returns the rows of `items` with `id >= ?min`, and the error of a query
// on a table that does not exist.
Deno.serve(async (req) => {
  const min = Number(new URL(req.url).searchParams.get("min"));
  const { rows, rowCount } = await Chispa.pg.query(
    "SELECT id, big, label, active, meta, created, note FROM items WHERE id >= $1 ORDER BY id",
    [min],
  );
  let error = null;
  try {
    await Chispa.pg.query("SELECT * FROM missing_table");
  } catch (e) {
    error = { name: e.constructor.name, message: e.message };
  }
  return Response.json({ rows, rowCount, error });
});
