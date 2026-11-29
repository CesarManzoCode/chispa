"""postgres.py: `Chispa.pg.query` against a temporary Postgres (§2 and §10).

The harness starts PostgreSQL on a Unix socket only; `items` gets three
rows covering int4, int8, text, bool, jsonb, timestamptz and NULL, plus a
fourth (`id` 0) that the `$1` parameter filters out. The project secret
`DATABASE_URL` points at the socket directory, and `pg_rows` returns the
rows of `SELECT ... WHERE id >= $1` with `$1 = 1`, plus the error of a
query on a missing table. Writes `target/acceptance/postgres/result.json`
with `{"expected","observed"}` and exits 0 only if they match exactly.
"""

import sys

import harness

NAME = "postgres"

SCHEMA = """
CREATE TABLE items (
  id int4 PRIMARY KEY,
  big int8,
  label text,
  active bool,
  meta jsonb,
  created timestamptz,
  note text
);
INSERT INTO items VALUES
  (1, 9007199254740993, 'uno', true, '{"a": 1, "tags": ["x"]}',
   '2026-11-28T10:00:00.123Z', NULL),
  (2, -5, 'dos', false, '[1, 2.5, "tres"]', '2026-01-01T00:00:00Z', 'nota'),
  (3, NULL, 'tres', NULL, '"hola"', NULL, NULL),
  (0, 0, 'filtrada', true, 'null', '1999-12-31T23:59:59Z', NULL);
"""


def main():
    with harness.Postgres(NAME) as pg, harness.Server(NAME) as server:
        pg.psql(SCHEMA)
        server.set_secrets("db", {"DATABASE_URL": pg.url})
        server.deploy("db", "pg_rows", "pg_rows")
        response = server.request("GET", "/db/pg_rows?min=1")
        observed = {"status": response.status, "body": response.json()}

    expected = {
        "status": 200,
        "body": {
            "rows": [
                {
                    "id": 1,
                    "big": "9007199254740993",
                    "label": "uno",
                    "active": True,
                    "meta": {"a": 1, "tags": ["x"]},
                    "created": "2026-11-28T10:00:00.123Z",
                    "note": None,
                },
                {
                    "id": 2,
                    "big": "-5",
                    "label": "dos",
                    "active": False,
                    "meta": [1, 2.5, "tres"],
                    "created": "2026-01-01T00:00:00.000Z",
                    "note": "nota",
                },
                {
                    "id": 3,
                    "big": None,
                    "label": "tres",
                    "active": None,
                    "meta": "hola",
                    "created": None,
                    "note": None,
                },
            ],
            "rowCount": 3,
            "error": {
                "name": "Error",
                "message": 'relation "missing_table" does not exist (42P01)',
            },
        },
    }
    harness.write_json(
        harness.artifacts_dir(NAME) / "result.json",
        {"expected": expected, "observed": observed},
    )
    ok = expected == observed
    print(f"{'ok  ' if ok else 'FAIL'} postgres: observed={observed}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
