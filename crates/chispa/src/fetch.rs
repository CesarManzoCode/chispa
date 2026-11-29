//! Outbound `fetch` (vault/CONTRACT.md §2): plain HTTP/1.1 with a hyper 1.x
//! client, one connection per request, and only to the `host:port` entries
//! of the `egress` list of `function.json`. Any other destination, and any
//! scheme but `http:`, is a `TypeError` before connecting.
//!
//! The request runs on the server's multi-threaded runtime, so a worker
//! busy with another isolate does not stall it; the isolate only waits for
//! its head and for each chunk of its body, and waiting is not CPU time.
//! Redirects are not followed: a 3xx reaches the function as is.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use deno_error::JsErrorBox;
use http_body_util::BodyExt as _;
use http_body_util::Full;
use hyper::Uri;
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::extension::BodyReadFn;
use crate::extension::FetchFn;
use crate::extension::FetchRequest;
use crate::extension::FetchResponse;

/// Where an allowed request goes.
#[derive(Debug, PartialEq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    /// `host:port`, as listed in `egress`.
    pub authority: String,
    pub path_and_query: String,
}

/// Checks `url` against `egress` (`host:port` entries, hosts compared
/// without case; the port defaults to 80).
pub fn check(egress: &[String], url: &str) -> Result<Target, String> {
    let uri: Uri = url
        .parse()
        .map_err(|e| format!("fetch: invalid URL {url:?}: {e}"))?;
    if uri.scheme_str() != Some("http") {
        return Err(format!("fetch: only http:// is supported: {url}"));
    }
    let host = uri
        .host()
        .ok_or_else(|| format!("fetch: URL without host: {url}"))?
        .to_ascii_lowercase();
    let port = uri.port_u16().unwrap_or(80);
    let authority = format!("{host}:{port}");
    if !egress.iter().any(|e| e.eq_ignore_ascii_case(&authority)) {
        return Err(format!("fetch: {authority} is not in the egress list"));
    }
    let path_and_query = uri.path_and_query().map_or("/", |pq| pq.as_str());
    Ok(Target {
        host: host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string(),
        port,
        authority,
        path_and_query: path_and_query.to_string(),
    })
}

/// Head of a response, with its body arriving on `body`: chunks, an error
/// if it broke, and the channel closing at its end.
struct Head {
    status: u16,
    status_text: String,
    headers: Vec<(String, String)>,
    body: mpsc::Receiver<Result<Vec<u8>, String>>,
}

/// A future of the worker thread, as the extension's callbacks return.
type Local<T> = Pin<Box<dyn Future<Output = T>>>;

/// The `fetch` of an isolate bound to a version with `egress`; requests run
/// on `handle`.
pub fn fetcher(handle: Handle, egress: Arc<[String]>) -> Box<FetchFn> {
    Box::new(
        move |request: FetchRequest| -> Local<Result<FetchResponse, JsErrorBox>> {
            let handle = handle.clone();
            let egress = egress.clone();
            Box::pin(async move {
                let target = check(&egress, &request.url).map_err(JsErrorBox::type_error)?;
                let head = handle
                    .spawn(send(target, request))
                    .await
                    .map_err(|e| JsErrorBox::type_error(format!("fetch failed: {e}")))?
                    .map_err(JsErrorBox::type_error)?;
                let body = Rc::new(RefCell::new(head.body));
                let read: Rc<BodyReadFn> =
                    Rc::new(move || -> Local<Result<Option<Vec<u8>>, JsErrorBox>> {
                        let body = body.clone();
                        Box::pin(async move {
                            let next = std::future::poll_fn(|cx| body.borrow_mut().poll_recv(cx));
                            match next.await {
                                Some(Ok(chunk)) => Ok(Some(chunk)),
                                Some(Err(message)) => Err(JsErrorBox::type_error(message)),
                                None => Ok(None),
                            }
                        })
                    });
                Ok(FetchResponse {
                    status: head.status,
                    status_text: head.status_text,
                    headers: head.headers,
                    body: read,
                })
            })
        },
    )
}

async fn send(target: Target, request: FetchRequest) -> Result<Head, String> {
    let failed = |e: &dyn std::fmt::Display| format!("fetch {}: {e}", request.url);
    let stream = TcpStream::connect((target.host.as_str(), target.port))
        .await
        .map_err(|e| failed(&e))?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| failed(&e))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut builder = hyper::Request::builder()
        .method(request.method.as_str())
        .uri(target.path_and_query.as_str());
    let mut has_host = false;
    for (name, value) in &request.headers {
        has_host |= name.eq_ignore_ascii_case("host");
        builder = builder.header(name.as_str(), value.as_str());
    }
    if !has_host {
        builder = builder.header(hyper::header::HOST, target.authority.as_str());
    }
    let outbound = builder
        .body(Full::new(Bytes::from(request.body)))
        .map_err(|e| failed(&e))?;
    let response = sender
        .send_request(outbound)
        .await
        .map_err(|e| failed(&e))?;
    let status = response.status();
    // Header values are bytes; as in the Fetch standard, each one is a char.
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            let value = value.as_bytes().iter().map(|&b| char::from(b)).collect();
            (name.as_str().to_string(), value)
        })
        .collect();
    let (chunks, body) = mpsc::channel(4);
    let mut incoming = response.into_body();
    tokio::spawn(async move {
        loop {
            let chunk = match incoming.frame().await {
                Some(Ok(frame)) => match frame.into_data() {
                    Ok(data) if !data.is_empty() => Ok(data.to_vec()),
                    _ => continue,
                },
                Some(Err(e)) => Err(format!("fetch body: {e}")),
                None => return,
            };
            let broken = chunk.is_err();
            // The isolate dropped the body: stop reading it.
            if chunks.send(chunk).await.is_err() || broken {
                return;
            }
        }
    });
    Ok(Head {
        status: status.as_u16(),
        status_text: status.canonical_reason().unwrap_or("").to_string(),
        headers,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn egress_allows_only_listed_destinations() {
        let egress = ["127.0.0.1:9800".to_string(), "api.local:80".to_string()];
        let target = check(&egress, "http://127.0.0.1:9800/storage/v1?x=1").unwrap();
        assert_eq!(target.authority, "127.0.0.1:9800");
        assert_eq!(target.path_and_query, "/storage/v1?x=1");
        assert_eq!(check(&egress, "http://API.local/").unwrap().port, 80);
        for rejected in [
            "http://127.0.0.1:9801/",
            "http://127.0.0.2:9800/",
            "https://127.0.0.1:9800/",
            "http://localhost:9800/",
        ] {
            assert!(check(&egress, rejected).is_err(), "{rejected}");
        }
    }
}
