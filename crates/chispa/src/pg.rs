//! `Chispa.pg.query(sql, params?)` (vault/CONTRACT.md §2 and §10): one
//! tokio-postgres connection per project, opened on first use with the
//! project's `DATABASE_URL` secret (a URL or `key=value` string;
//! `host=/dir` is a Unix socket directory), kept on the server's
//! multi-threaded runtime and shared by every isolate of the project. It is
//! opened again if it closed or if `DATABASE_URL` changed.
//!
//! Parameters are converted to the type Postgres infers for each `$n`; rows
//! come back as objects keyed by column name, with the types of §2:
//! int2/int4/float4/float8 → number, int8 → string, bool, text/varchar,
//! json/jsonb → value, timestamptz → ISO string (milliseconds, UTC), NULL →
//! null. Postgres errors reach JS as an `Error` with the server's message
//! and SQLSTATE.

use std::collections::HashMap;
use std::error::Error as StdError;
use std::future::Future;
use std::pin::Pin;
use std::pin::pin;
use std::sync::Arc;
use std::time::SystemTime;

use bytes::BytesMut;
use deno_error::JsErrorBox;
use futures_util::TryStreamExt as _;
use serde_json::Value;
use serde_json::json;
use tokio::runtime::Handle;
use tokio_postgres::Client;
use tokio_postgres::NoTls;
use tokio_postgres::types::FromSql;
use tokio_postgres::types::IsNull;
use tokio_postgres::types::ToSql;
use tokio_postgres::types::Type;
use tokio_postgres::types::to_sql_checked;

use crate::extension::PgQueryFn;
use crate::server::rfc3339;

/// Name of the project secret with the connection string.
pub const DATABASE_URL: &str = "DATABASE_URL";

type BoxError = Box<dyn StdError + Sync + Send>;

/// Connections of every project, by project: the `DATABASE_URL` each one
/// was opened with and its client.
#[derive(Default)]
pub struct Postgres {
    clients: tokio::sync::Mutex<HashMap<String, (String, Arc<Client>)>>,
}

impl Postgres {
    /// The `Chispa.pg.query` of an isolate of `project`, whose
    /// `DATABASE_URL` is `url`; queries run on `handle`.
    pub fn querier(
        self: Arc<Self>,
        handle: Handle,
        project: String,
        url: Option<String>,
    ) -> Box<PgQueryFn> {
        let pg = self;
        Box::new(
            move |sql: String,
                  params: Vec<Value>|
                  -> Pin<Box<dyn Future<Output = Result<Value, JsErrorBox>>>> {
                let pg = pg.clone();
                let handle = handle.clone();
                let project = project.clone();
                let url = url.clone();
                Box::pin(async move {
                    let url = url.ok_or_else(|| {
                        JsErrorBox::generic("Chispa.pg: the project has no DATABASE_URL secret")
                    })?;
                    handle
                        .spawn(async move { pg.query(&project, &url, &sql, params).await })
                        .await
                        .map_err(|e| JsErrorBox::generic(format!("Chispa.pg: {e}")))?
                        .map_err(JsErrorBox::generic)
                })
            },
        )
    }

    /// The project's client, opened again if it closed or `url` changed.
    async fn client(&self, project: &str, url: &str) -> Result<Arc<Client>, String> {
        let mut clients = self.clients.lock().await;
        if let Some((opened_with, client)) = clients.get(project)
            && opened_with == url
            && !client.is_closed()
        {
            return Ok(client.clone());
        }
        // The URL may hold a password: it is never quoted.
        let config: tokio_postgres::Config = url
            .parse()
            .map_err(|e| format!("Chispa.pg: invalid DATABASE_URL: {e}"))?;
        let (client, connection) = config
            .connect(NoTls)
            .await
            .map_err(|e| format!("Chispa.pg: connect: {}", pg_message(&e)))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let client = Arc::new(client);
        clients.insert(project.to_string(), (url.to_string(), client.clone()));
        Ok(client)
    }

    /// Runs `sql` with `params` and returns `{ rows, rowCount }`.
    pub async fn query(
        &self,
        project: &str,
        url: &str,
        sql: &str,
        params: Vec<Value>,
    ) -> Result<Value, String> {
        let client = self.client(project, url).await?;
        let statement = client.prepare(sql).await.map_err(|e| pg_message(&e))?;
        if statement.params().len() != params.len() {
            return Err(format!(
                "Chispa.pg: the query takes {} parameters, got {}",
                statement.params().len(),
                params.len()
            ));
        }
        let params: Vec<Param> = params.into_iter().map(Param).collect();
        let stream = client
            .query_raw(&statement, params.iter())
            .await
            .map_err(|e| pg_message(&e))?;
        let mut stream = pin!(stream);
        let mut rows = Vec::new();
        while let Some(row) = stream.try_next().await.map_err(|e| pg_message(&e))? {
            let mut object = serde_json::Map::new();
            for (index, column) in row.columns().iter().enumerate() {
                let cell: Cell = row.try_get(index).map_err(|e| pg_message(&e))?;
                object.insert(column.name().to_string(), cell.0);
            }
            rows.push(Value::Object(object));
        }
        let count = stream.rows_affected().unwrap_or(rows.len() as u64);
        Ok(json!({ "rows": rows, "rowCount": count }))
    }
}

/// The message of a Postgres error, with its SQLSTATE if the server sent
/// one, e.g. `relation "t" does not exist (42P01)`.
fn pg_message(error: &tokio_postgres::Error) -> String {
    match error.as_db_error() {
        Some(db) => format!("{} ({})", db.message(), db.code().code()),
        None => match error.source() {
            Some(source) => format!("{error}: {source}"),
            None => error.to_string(),
        },
    }
}

/// One column value as JSON.
struct Cell(Value);

impl<'a> FromSql<'a> for Cell {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Cell, BoxError> {
        let number = |n: f64| serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number);
        let value = match *ty {
            Type::INT2 => json!(i16::from_sql(ty, raw)?),
            Type::INT4 => json!(i32::from_sql(ty, raw)?),
            Type::INT8 => Value::String(i64::from_sql(ty, raw)?.to_string()),
            Type::FLOAT4 => number(f64::from(f32::from_sql(ty, raw)?)),
            Type::FLOAT8 => number(f64::from_sql(ty, raw)?),
            Type::BOOL => Value::Bool(bool::from_sql(ty, raw)?),
            Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME => {
                Value::String(String::from_sql(ty, raw)?)
            }
            Type::JSON => serde_json::from_slice(raw)?,
            Type::JSONB => match raw.split_first() {
                Some((&1, text)) => serde_json::from_slice(text)?,
                _ => return Err("unsupported jsonb version".into()),
            },
            Type::TIMESTAMPTZ => Value::String(rfc3339(SystemTime::from_sql(ty, raw)?)),
            _ => return Err(format!("unsupported column type {ty}").into()),
        };
        Ok(Cell(value))
    }

    fn from_sql_null(_: &Type) -> Result<Cell, BoxError> {
        Ok(Cell(Value::Null))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

/// One parameter, written as the type Postgres expects for it: numbers for
/// int2/int4/int8/float4/float8 (int8 also from a string of digits), bools,
/// strings for text/varchar, any value for json/jsonb; null is NULL.
#[derive(Debug)]
struct Param(Value);

impl ToSql for Param {
    fn to_sql(&self, ty: &Type, out: &mut BytesMut) -> Result<IsNull, BoxError> {
        let value = &self.0;
        if value.is_null() {
            return Ok(IsNull::Yes);
        }
        let wrong = || -> BoxError { format!("cannot pass {value} as {ty}").into() };
        let integer = || {
            value
                .as_i64()
                .or_else(|| {
                    value
                        .as_f64()
                        .filter(|n| n.fract() == 0.0)
                        .map(|n| n as i64)
                })
                .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
                .ok_or_else(wrong)
        };
        match *ty {
            Type::INT2 => i16::try_from(integer()?)
                .map_err(|_| wrong())?
                .to_sql(ty, out),
            Type::INT4 => i32::try_from(integer()?)
                .map_err(|_| wrong())?
                .to_sql(ty, out),
            Type::INT8 => integer()?.to_sql(ty, out),
            Type::FLOAT4 => (value.as_f64().ok_or_else(wrong)? as f32).to_sql(ty, out),
            Type::FLOAT8 => value.as_f64().ok_or_else(wrong)?.to_sql(ty, out),
            Type::BOOL => value.as_bool().ok_or_else(wrong)?.to_sql(ty, out),
            Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME => {
                value.as_str().ok_or_else(wrong)?.to_sql(ty, out)
            }
            Type::JSON => {
                out.extend_from_slice(value.to_string().as_bytes());
                Ok(IsNull::No)
            }
            Type::JSONB => {
                out.extend_from_slice(&[1]);
                out.extend_from_slice(value.to_string().as_bytes());
                Ok(IsNull::No)
            }
            _ => Err(format!("unsupported parameter type {ty}").into()),
        }
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    to_sql_checked!();
}
