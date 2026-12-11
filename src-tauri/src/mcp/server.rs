//! The HTTP side of the agent endpoint: MCP Streamable HTTP on 127.0.0.1.
//!
//! One listener thread hands each request to its own thread, so a long
//! `muchai_generate` stream never holds up a `ping` or a cancel.

use crate::mcp::backend::Backend;
use crate::mcp::rpc::{self, Reply};
use crate::mcp::token::token_eq;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use tiny_http::{Method, Request, Server};

/// Largest request body accepted.
const MAX_BODY: usize = 1 << 20;

const UNAUTHORIZED_HINT: &str =
    "Invalid or missing token. Copy the current one from MuchAI → Preferences → Agents.";

/// Check a request's headers. `Err(403)` for anything a browser could send
/// (an `Origin`, or a `Host` that is not this machine: DNS rebinding), and
/// `Err(401)` for a missing or wrong token. Any port is accepted, so an
/// SSH-forwarded port still works.
pub fn authorize(
    host: Option<&str>,
    origin: Option<&str>,
    auth: Option<&str>,
    token: &str,
) -> Result<(), u16> {
    if origin.is_some() {
        return Err(403);
    }
    let hostname = host.map(|h| h.rsplit_once(':').map_or(h, |(name, _)| name));
    if !matches!(hostname, Some("127.0.0.1" | "localhost")) {
        return Err(403);
    }
    let presented = auth
        .and_then(|a| a.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, t)| t.trim());
    match presented {
        Some(t) if token_eq(token, t) => Ok(()),
        _ => Err(401),
    }
}

/// A running listener. Dropping it without `stop` leaves the thread running
/// until the process ends.
pub struct McpServer {
    server: Arc<Server>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    port: u16,
}

impl McpServer {
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Stop accepting. Requests already being served (a generate stream) run
    /// to the end on their own threads.
    pub fn stop(mut self) {
        self.stopping.store(true, Ordering::Release);
        self.server.unblock();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let port = self.port;
        // Dropping the last `Arc<Server>` asks tiny_http to close, but its own
        // accept thread drops the socket a moment later, unjoined. Wait for
        // the port to come free, so "off" means refused at once and switching
        // straight back on does not find the port still taken.
        drop(self);
        for _ in 0..100 {
            if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// Shared by every request thread.
struct Ctx {
    token: Arc<Mutex<String>>,
    backend: Arc<dyn Backend>,
    /// JSON-RPC ids of `muchai_generate` calls still running, so
    /// `notifications/cancelled` can tell whose run it is stopping.
    inflight: Mutex<Vec<Value>>,
}

/// Listen on `127.0.0.1:port` (0 = any free port).
pub fn start(
    port: u16,
    token: Arc<Mutex<String>>,
    backend: Arc<dyn Backend>,
) -> Result<McpServer, String> {
    let server = Server::http(("127.0.0.1", port)).map_err(|e| {
        let in_use = e
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::AddrInUse);
        if in_use {
            format!("Port {port} is in use — choose another")
        } else {
            format!("Could not listen on port {port}: {e}")
        }
    })?;
    let bound = server.server_addr().to_ip().map_or(port, |a| a.port());
    let server = Arc::new(server);
    let stopping = Arc::new(AtomicBool::new(false));
    let ctx = Arc::new(Ctx { token, backend, inflight: Mutex::new(Vec::new()) });
    let (srv, stop) = (server.clone(), stopping.clone());
    let thread = std::thread::Builder::new()
        .name("mcp-listener".into())
        .spawn(move || loop {
            match srv.recv() {
                Ok(rq) => {
                    let ctx = ctx.clone();
                    let _ = std::thread::Builder::new()
                        .name("mcp-request".into())
                        .spawn(move || serve(&ctx, rq));
                }
                Err(_) if stop.load(Ordering::Acquire) => break,
                Err(_) => continue,
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(McpServer { server, stopping, thread: Some(thread), port: bound })
}

fn header<'a>(rq: &'a Request, name: &'static str) -> Option<&'a str> {
    rq.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str())
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        _ => "",
    }
}

/// Answer and close the connection. tiny_http would keep it alive, and a
/// kept-alive connection outlives the listener: a request sent on it after
/// the endpoint is switched off would wait forever for an answer. A fresh
/// connection per request costs nothing on 127.0.0.1.
fn send(mut rq: Request, status: u16, content_type: Option<&str>, body: &[u8], extra: &[(&str, &str)]) {
    // Consume whatever body is left (bounded), so closing does not reset the
    // connection before the client has read the answer.
    let _ = std::io::copy(&mut rq.as_reader().take(MAX_BODY as u64 + 1), &mut std::io::sink());
    let mut head = format!("HTTP/1.1 {status} {}\r\n", reason(status));
    if let Some(ct) = content_type {
        head.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", body.len()));
    let mut out = rq.into_writer();
    let _ = out.write_all(head.as_bytes()).and_then(|_| out.write_all(body)).and_then(|_| out.flush());
}

fn text(rq: Request, status: u16, body: &str) {
    send(rq, status, Some("text/plain; charset=utf-8"), body.as_bytes(), &[]);
}

fn json_reply(rq: Request, v: &Value, extra: &[(&str, &str)]) {
    send(rq, 200, Some("application/json"), v.to_string().as_bytes(), extra);
}

fn serve(ctx: &Ctx, mut rq: Request) {
    let token = ctx.token.lock().unwrap().clone();
    if let Err(code) = authorize(header(&rq, "Host"), header(&rq, "Origin"), header(&rq, "Authorization"), &token) {
        let body = if code == 401 { UNAUTHORIZED_HINT } else { "Forbidden." };
        return text(rq, code, body);
    }
    if rq.url().split('?').next() != Some("/mcp") {
        return text(rq, 404, "Not found. The endpoint is /mcp.");
    }
    if *rq.method() != Method::Post {
        return send(rq, 405, Some("text/plain; charset=utf-8"), b"Use POST.", &[("Allow", "POST")]);
    }
    if rq.body_length().is_some_and(|n| n > MAX_BODY) {
        return text(rq, 413, "Request too large.");
    }
    let mut body = Vec::new();
    if rq.as_reader().take(MAX_BODY as u64 + 1).read_to_end(&mut body).is_err() {
        return text(rq, 400, "Could not read the request.");
    }
    if body.len() > MAX_BODY {
        return text(rq, 413, "Request too large.");
    }
    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            let err = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error: the body is not JSON."}});
            return json_reply(rq, &err, &[]);
        }
    };
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");

    if method == "notifications/cancelled" {
        let id = msg.pointer("/params/requestId").cloned().unwrap_or(Value::Null);
        if ctx.inflight.lock().unwrap().contains(&id) {
            let _ = ctx.backend.cancel();
        }
        return send(rq, 202, None, b"", &[]);
    }

    let is_generate = method == "tools/call" && msg.pointer("/params/name") == Some(&json!("muchai_generate"));
    if is_generate {
        return stream_generate(ctx, rq, &msg);
    }
    match rpc::handle(ctx.backend.as_ref(), &msg, &|_, _| {}) {
        Reply::None => send(rq, 202, None, b"", &[]),
        Reply::Json(v) => {
            let session = uuid::Uuid::new_v4().simple().to_string();
            let extra: &[(&str, &str)] = if method == "initialize" { &[("Mcp-Session-Id", &session)] } else { &[] };
            json_reply(rq, &v, extra);
        }
    }
}

/// An SSE response written by hand, chunk by chunk, so each progress event
/// reaches the agent as it happens (tiny_http's own encoder buffers 8 KiB).
/// A write error (the agent went away) is remembered and later writes are
/// skipped; the run itself goes on and its images are saved.
struct Sse {
    out: Box<dyn Write + Send>,
    broken: bool,
}

impl Sse {
    fn event(&mut self, v: &Value) {
        if self.broken {
            return;
        }
        let data = format!("event: message\ndata: {v}\n\n");
        let chunk = format!("{:x}\r\n{data}\r\n", data.len());
        self.broken = self.out.write_all(chunk.as_bytes()).and_then(|_| self.out.flush()).is_err();
    }

    fn finish(&mut self) {
        if !self.broken {
            let _ = self.out.write_all(b"0\r\n\r\n").and_then(|_| self.out.flush());
        }
    }
}

fn stream_generate(ctx: &Ctx, rq: Request, msg: &Value) {
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let progress_token = msg.pointer("/params/_meta/progressToken").cloned();
    let mut out = rq.into_writer();
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    let ok = out.write_all(head.as_bytes()).and_then(|_| out.flush()).is_ok();
    let sse = Mutex::new(Sse { out, broken: !ok });

    ctx.inflight.lock().unwrap().push(id.clone());
    let progress = |step: u32, total: u32| {
        if let Some(t) = &progress_token {
            sse.lock().unwrap().event(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/progress",
                "params": {"progressToken": t, "progress": step, "total": total, "message": format!("step {step}/{total}")}
            }));
        }
    };
    let reply = rpc::handle(ctx.backend.as_ref(), msg, &progress);
    {
        let mut inflight = ctx.inflight.lock().unwrap();
        if let Some(i) = inflight.iter().position(|x| *x == id) {
            inflight.remove(i);
        }
    }
    let mut sse = sse.into_inner().unwrap();
    if let Reply::Json(v) = reply {
        sse.event(&v);
    }
    sse.finish();
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::backend::mock::MockBackend;
    use serde_json::{json, Value};
    use std::sync::atomic::Ordering;

    const TOKEN: &str = "t0k3n";

    #[test]
    fn authorize_accepts_localhost_any_port() {
        let bearer = format!("Bearer {TOKEN}");
        assert_eq!(authorize(Some("127.0.0.1:47860"), None, Some(&bearer), TOKEN), Ok(()));
        assert_eq!(authorize(Some("localhost:9999"), None, Some(&bearer), TOKEN), Ok(()));
        assert_eq!(authorize(Some("localhost"), None, Some(&bearer), TOKEN), Ok(()));
        assert_eq!(authorize(Some("127.0.0.1"), None, Some(&format!("bearer {TOKEN}")), TOKEN), Ok(()));
    }

    #[test]
    fn authorize_rejects_foreign_host() {
        let bearer = format!("Bearer {TOKEN}");
        assert_eq!(authorize(Some("evil.example:47860"), None, Some(&bearer), TOKEN), Err(403));
        assert_eq!(authorize(Some("localhost.evil.example"), None, Some(&bearer), TOKEN), Err(403));
        assert_eq!(authorize(None, None, Some(&bearer), TOKEN), Err(403));
    }

    #[test]
    fn authorize_rejects_any_origin() {
        let bearer = format!("Bearer {TOKEN}");
        assert_eq!(authorize(Some("127.0.0.1:47860"), Some("http://127.0.0.1:47860"), Some(&bearer), TOKEN), Err(403));
        assert_eq!(authorize(Some("127.0.0.1:47860"), Some("null"), Some(&bearer), TOKEN), Err(403));
    }

    #[test]
    fn authorize_rejects_missing_or_wrong_token() {
        assert_eq!(authorize(Some("127.0.0.1:1"), None, None, TOKEN), Err(401));
        assert_eq!(authorize(Some("127.0.0.1:1"), None, Some("Bearer nope"), TOKEN), Err(401));
        assert_eq!(authorize(Some("127.0.0.1:1"), None, Some(TOKEN), TOKEN), Err(401));
        assert_eq!(authorize(Some("127.0.0.1:1"), None, Some("Bearer "), ""), Err(401));
    }

    struct Fixture {
        server: Option<McpServer>,
        token: Arc<Mutex<String>>,
        mock: Arc<MockBackend>,
        url: String,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Some(s) = self.server.take() {
                s.stop();
            }
        }
    }

    fn fixture() -> Fixture {
        let token = Arc::new(Mutex::new(TOKEN.to_string()));
        let mock = Arc::new(MockBackend::default());
        let server = start(0, token.clone(), mock.clone()).expect("start");
        let url = format!("http://127.0.0.1:{}/mcp", server.port());
        Fixture { server: Some(server), token, mock, url }
    }

    /// POST and return (status, content type, body), whatever the status.
    fn post(url: &str, token: Option<&str>, body: &str) -> (u16, String, String) {
        let mut rq = ureq::post(url)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json, text/event-stream");
        if let Some(t) = token {
            rq = rq.set("Authorization", &format!("Bearer {t}"));
        }
        let resp = match rq.send_string(body) {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(e) => panic!("transport error: {e}"),
        };
        let status = resp.status();
        let ctype = resp.header("Content-Type").unwrap_or("").to_string();
        (status, ctype, resp.into_string().unwrap_or_default())
    }

    fn sse_events(body: &str) -> Vec<Value> {
        body.lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .map(|d| serde_json::from_str(d).expect("event json"))
            .collect()
    }

    const PING: &str = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

    fn generate_body(id: u32) -> String {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": "muchai_generate", "_meta": {"progressToken": "p1"},
            "arguments": {"model_id": "flux3-klein-q4", "prompt": "an apple"}}})
        .to_string()
    }

    #[test]
    fn post_without_token_is_401_with_hint() {
        let f = fixture();
        let (status, _, body) = post(&f.url, None, PING);
        assert_eq!(status, 401);
        assert!(body.contains("Preferences → Agents"), "{body}");
        assert!(!body.contains(TOKEN));
    }

    #[test]
    fn ping_with_token_answers_json() {
        let f = fixture();
        let (status, ctype, body) = post(&f.url, Some(TOKEN), PING);
        assert_eq!(status, 200);
        assert!(ctype.starts_with("application/json"), "{ctype}");
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["result"], json!({}));
    }

    #[test]
    fn initialize_sets_a_session_id() {
        let f = fixture();
        let resp = ureq::post(&f.url)
            .set("Authorization", &format!("Bearer {TOKEN}"))
            .send_string(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#)
            .unwrap();
        assert!(resp.header("Mcp-Session-Id").is_some_and(|s| s.len() >= 32));
    }

    #[test]
    fn notifications_answer_202() {
        let f = fixture();
        let (status, _, _) = post(&f.url, Some(TOKEN), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        assert_eq!(status, 202);
    }

    #[test]
    fn get_is_405_and_other_paths_404() {
        let f = fixture();
        let get = ureq::get(&f.url).set("Authorization", &format!("Bearer {TOKEN}")).call();
        assert!(matches!(get, Err(ureq::Error::Status(405, _))));
        let other = f.url.replace("/mcp", "/other");
        let (status, _, _) = post(&other, Some(TOKEN), PING);
        assert_eq!(status, 404);
    }

    #[test]
    fn new_token_applies_without_restart() {
        let f = fixture();
        *f.token.lock().unwrap() = "fresh".into();
        assert_eq!(post(&f.url, Some(TOKEN), PING).0, 401);
        assert_eq!(post(&f.url, Some("fresh"), PING).0, 200);
    }

    #[test]
    fn malformed_json_is_parse_error() {
        let f = fixture();
        let (status, _, body) = post(&f.url, Some(TOKEN), "{not json");
        assert_eq!(status, 200);
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["error"]["code"], -32700);
        assert_eq!(post(&f.url, Some(TOKEN), PING).0, 200, "the server keeps serving");
    }

    #[test]
    fn oversized_body_is_413() {
        let f = fixture();
        let big = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"ping","params":{{"x":"{}"}}}}"#, "a".repeat(1 << 20));
        assert_eq!(post(&f.url, Some(TOKEN), &big).0, 413);
        assert_eq!(post(&f.url, Some(TOKEN), PING).0, 200, "the server keeps serving");
    }

    #[test]
    fn generate_streams_progress_then_result() {
        let f = fixture();
        let (status, ctype, body) = post(&f.url, Some(TOKEN), &generate_body(9));
        assert_eq!(status, 200);
        assert!(ctype.starts_with("text/event-stream"), "{ctype}");
        let events = sse_events(&body);
        assert_eq!(events.len(), 3, "{body}");
        assert_eq!(events[0]["method"], "notifications/progress");
        assert_eq!(events[0]["params"]["progressToken"], "p1");
        assert_eq!((events[1]["params"]["progress"].as_u64(), events[1]["params"]["total"].as_u64()), (Some(2), Some(2)));
        assert_eq!(events[2]["id"], 9);
        assert_eq!(events[2]["result"]["isError"], false);
    }

    fn wait_until(cond: impl Fn() -> bool) {
        for _ in 0..500 {
            if cond() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("condition never became true");
    }

    #[test]
    fn second_generate_while_busy_is_refused() {
        let f = fixture();
        let (tx, rx) = std::sync::mpsc::channel();
        *f.mock.gate.lock().unwrap() = Some(rx);
        let url = f.url.clone();
        let first = std::thread::spawn(move || post(&url, Some(TOKEN), &generate_body(1)));
        wait_until(|| f.mock.started.load(Ordering::Acquire));
        let (_, _, body) = post(&f.url, Some(TOKEN), &generate_body(2));
        let last = sse_events(&body).pop().unwrap();
        assert_eq!(last["result"]["isError"], true);
        assert!(last["result"]["content"][0]["text"].as_str().unwrap().contains("busy"));
        tx.send(()).unwrap();
        let (_, _, body) = first.join().unwrap();
        assert_eq!(sse_events(&body).pop().unwrap()["result"]["isError"], false);
    }

    #[test]
    fn cancelled_notification_cancels_the_inflight_run() {
        let f = fixture();
        let (tx, rx) = std::sync::mpsc::channel();
        *f.mock.gate.lock().unwrap() = Some(rx);
        let url = f.url.clone();
        let run = std::thread::spawn(move || post(&url, Some(TOKEN), &generate_body(5)));
        wait_until(|| f.mock.started.load(Ordering::Acquire));
        // A cancel for some other request leaves the run alone.
        let other = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":99}}"#;
        assert_eq!(post(&f.url, Some(TOKEN), other).0, 202);
        assert_eq!(f.mock.cancels.load(Ordering::Acquire), 0);
        let mine = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":5}}"#;
        assert_eq!(post(&f.url, Some(TOKEN), mine).0, 202);
        assert_eq!(f.mock.cancels.load(Ordering::Acquire), 1);
        tx.send(()).unwrap();
        run.join().unwrap();
    }

    #[test]
    fn every_response_closes_the_connection() {
        // A kept-alive connection outlives a listener restart (New token used
        // to restart it; switching off still does), and a request sent on it
        // afterwards would wait forever for an answer.
        let f = fixture();
        let ok = ureq::post(&f.url).set("Authorization", &format!("Bearer {TOKEN}")).send_string(PING).unwrap();
        assert_eq!(ok.header("Connection"), Some("close"));
        let (status, _, _) = post(&f.url, None, PING);
        assert_eq!(status, 401);
        let denied = match ureq::post(&f.url).send_string(PING) {
            Err(ureq::Error::Status(_, r)) => r,
            other => panic!("{other:?}"),
        };
        assert_eq!(denied.header("Connection"), Some("close"));
        let note = ureq::post(&f.url)
            .set("Authorization", &format!("Bearer {TOKEN}"))
            .send_string(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .unwrap();
        assert_eq!((note.status(), note.header("Connection")), (202, Some("close")));
    }

    #[test]
    fn a_request_after_stop_is_refused_not_left_hanging() {
        use std::io::{Read, Write};
        let mut f = fixture();
        let port = f.server.as_ref().unwrap().port();
        // A client that keeps its connection open after the first answer.
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let rq = format!("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{PING}", PING.len());
        s.write_all(rq.as_bytes()).unwrap();
        let mut buf = vec![0u8; 4096];
        let n = s.read(&mut buf).expect("an answer");
        let head = String::from_utf8_lossy(&buf[..n]).to_string();
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(head.contains("Connection: close"), "the client is told not to reuse it: {head}");
        drop(s); // as a client that honours Connection: close does
        f.server.take().unwrap().stop();
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err(), "stopped means refused");
    }

    #[test]
    fn port_in_use_is_reported() {
        let f = fixture();
        let port = f.server.as_ref().unwrap().port();
        let err = start(port, f.token.clone(), f.mock.clone()).err().expect("second bind must fail");
        assert_eq!(err, format!("Port {port} is in use — choose another"));
    }

    #[test]
    fn stop_closes_the_listener() {
        let mut f = fixture();
        let url = f.url.clone();
        f.server.take().unwrap().stop();
        assert!(matches!(ureq::post(&url).send_string(PING), Err(ureq::Error::Transport(_))));
    }
}
