mod arrays;
mod backend;
mod extensions;
mod functions;
mod index;
mod json;
mod resp;
mod search;
use axum::{
    Json, Router,
    body::{Bytes, to_bytes},
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode as Code},
    middleware::{self, Next},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{get, post},
};
use backend::Backend;
use resp::Reply;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{convert::Infallible, env, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::{io::AsyncWriteExt, sync::Semaphore, time::timeout};

struct App {
    backend: Backend,
    token: [u8; 32],
    admin: bool,
    arrays: bool,
    vector: bool,
    search: bool,
    json: bool,
    streams: Arc<Semaphore>,
    requests: Semaphore,
    queue: Semaphore,
    deadline: Duration,
}

fn flag(key: &str) -> bool {
    match env::var(key).as_deref() {
        Ok("true") => true,
        Ok("false") | Err(env::VarError::NotPresent) => false,
        _ => panic!("{key} must be true or false"),
    }
}

fn error(code: Code, message: &str) -> Response {
    (code, Json(json!({"error":message}))).into_response()
}

async fn guard(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let mut auth = request.headers().get_all("authorization").iter();
    let Some(value) = auth
        .next()
        .and_then(|s| s.as_bytes().strip_prefix(b"Bearer "))
    else {
        return error(Code::UNAUTHORIZED, "unauthorized");
    };
    if auth.next().is_some() || !bool::from(app.token.ct_eq(&Sha256::digest(value))) {
        return error(Code::UNAUTHORIZED, "unauthorized");
    }
    let Ok(waiting) = app.queue.try_acquire() else {
        return error(Code::TOO_MANY_REQUESTS, "busy");
    };
    match timeout(app.deadline, async {
        let _permit = app.requests.acquire().await.unwrap();
        drop(waiting);
        next.run(request).await
    })
    .await
    {
        Ok(mut reply) => {
            // An acknowledged command has reached the only read target. Tokens
            // identify completions and never authorize a replica read.
            if reply.status().is_success() && !reply.headers().contains_key("upstash-sync-token") {
                use std::sync::atomic::{AtomicU64, Ordering};
                static SEQUENCE: AtomicU64 = AtomicU64::new(0);
                let n = SEQUENCE.fetch_add(1, Ordering::Relaxed);
                let token = format!(
                    "{:x}-{:x}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos(),
                    n
                );
                reply
                    .headers_mut()
                    .insert("upstash-sync-token", token.parse().unwrap());
            }
            reply
        }
        Err(_) => error(Code::GATEWAY_TIMEOUT, "deadline exceeded"),
    }
}

fn allowed(command: &[String], admin: bool) -> bool {
    let Some(name) = command.first() else {
        return false;
    };
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'.'))
    {
        return false;
    }
    let mut key = name.to_ascii_lowercase();
    if matches!(key.as_str(), "script" | "function" | "client" | "memory") {
        let Some(sub) = command.get(1) else {
            return false;
        };
        key.push('|');
        key.push_str(&sub.to_ascii_lowercase());
    }
    if !admin
        && matches!(
            key.as_str(),
            "flushall"
                | "flushdb"
                | "function|delete"
                | "function|load"
                | "function|flush"
                | "script|flush"
        )
    {
        return false;
    }
    include_str!("commands.txt").lines().any(|v| v == key)
}

fn parse(body: Bytes, batch: bool, admin: bool) -> Result<Vec<Vec<String>>, Code> {
    let rows: Vec<Vec<Value>> = if batch {
        serde_json::from_slice(&body)
    } else {
        serde_json::from_slice(&body).map(|v| vec![v])
    }
    .map_err(|_| Code::BAD_REQUEST)?;
    if rows.is_empty() || rows.len() > 4096 {
        return Err(Code::BAD_REQUEST);
    }
    rows.into_iter()
        .map(|row| {
            let limit = match row.first().and_then(Value::as_str) {
                Some(s)
                    if s.eq_ignore_ascii_case("VECTOR.ADD")
                        || s.eq_ignore_ascii_case("VECTOR.QUERY") =>
                {
                    32776
                }
                _ => 16384,
            };
            if row.is_empty() || row.len() > limit {
                return Err(Code::BAD_REQUEST);
            }
            let args = row
                .into_iter()
                .map(|v| match v {
                    Value::String(s) => Ok(s),
                    Value::Bool(_) | Value::Number(_) => Ok(v.to_string()),
                    _ => Err(Code::BAD_REQUEST),
                })
                .collect::<Result<Vec<_>, _>>()?;
            if !allowed(&args, admin) {
                return Err(Code::FORBIDDEN);
            }
            Ok(args)
        })
        .collect()
}

fn has_stat(fields: &[Reply], name: &[u8], expected: i64) -> bool {
    fields
        .as_chunks::<2>()
        .0
        .iter()
        .any(|pair| matches!(pair,[Reply::Data(k),Reply::Integer(v)] if k==name && *v==expected))
}

async fn handle(State(app): State<Arc<App>>, request: Request) -> Response {
    let batch = request.uri().path() != "/";
    let atomic = request.uri().path() == "/multi-exec";
    let encoded = request
        .headers()
        .get("upstash-encoding")
        .is_some_and(|s| s.as_bytes().eq_ignore_ascii_case(b"base64"));
    let Ok(body) = to_bytes(request.into_body(), 1 << 20).await else {
        return error(Code::PAYLOAD_TOO_LARGE, "body exceeds limit");
    };
    let commands = match parse(body, batch, app.admin) {
        Ok(c) => c,
        Err(status) => {
            return error(
                status,
                if status == Code::FORBIDDEN {
                    "command disabled"
                } else {
                    "invalid command payload"
                },
            );
        }
    };
    let stable_functions = app.admin
        && !commands.iter().any(|cmd| {
            cmd[0].eq_ignore_ascii_case("FUNCTION")
                && matches!(
                    cmd[1].to_ascii_lowercase().as_str(),
                    "load" | "delete" | "flush"
                )
        });
    let mut translated = Vec::with_capacity(commands.len());
    let mut indices = Vec::new();
    let mut documents = Vec::new();
    let mut greps = Vec::new();
    let mut adapters = 0;
    for args in commands {
        let name = args[0].to_ascii_uppercase();
        let wire = if name == "FCALL_RO" && stable_functions {
            functions::prepare(&app.backend, args).await
        } else if name == "BITOP"
            && args.get(1).is_some_and(|op| {
                matches!(
                    op.to_ascii_uppercase().as_str(),
                    "DIFF" | "DIFF1" | "ANDOR" | "ONE"
                )
            })
        {
            let op = args[1].to_ascii_uppercase();
            if args.len() < if op == "ONE" { 4 } else { 5 } || args.len() > 259 {
                return error(Code::BAD_REQUEST, "invalid bitmap arguments");
            }
            let mut cmd = vec![
                "EVAL".into(),
                include_str!("bitop.lua").into(),
                (args.len() - 2).to_string(),
            ];
            cmd.extend(args.into_iter().skip(2));
            cmd.push(op);
            Ok(cmd)
        } else if name == "XAUTOCLAIM"
            && matches!(args.len(), 8 | 9)
            && args[6].eq_ignore_ascii_case("COUNT")
            && args[7] == "0"
        {
            Ok(vec![
                "EVAL_RO".into(),
                "redis.call('XPENDING',KEYS[1],ARGV[1]); return {ARGV[2],{},{}}".into(),
                "1".into(),
                args[1].clone(),
                args[2].clone(),
                args[5].clone(),
            ])
        } else if app.json
            && name.starts_with("JSON.")
            && let Some(cmd) = json::translate(&args)
        {
            documents.push((translated.len(), args));
            Ok(cmd)
        } else if app.search && (name.starts_with("SEARCH.") || index::listing(&args)) {
            indices.push((translated.len(), args.clone()));
            index::prepare(&app.backend, args).await
        } else if app.arrays && name.starts_with("AR") {
            if name == "ARGREP" {
                match arrays::Grep::parse(&args) {
                    Ok(grep) => greps.push((translated.len(), grep)),
                    Err(msg) => return error(Code::BAD_REQUEST, msg),
                }
            }
            Ok(arrays::translate(args))
        } else if app.vector && name.starts_with("VECTOR.") {
            extensions::vector(args)
        } else if name == "SCAN"
            && args.len() % 2 == 1
            && args.last().unwrap().eq_ignore_ascii_case("WITHTYPE")
        {
            extensions::scan(args)
        } else {
            translated.push(args);
            continue;
        };
        adapters += 1;
        if adapters > 16 {
            return error(Code::BAD_REQUEST, "too many translated commands");
        }
        match wire {
            Ok(cmd) => translated.push(cmd),
            Err(msg) => return error(Code::BAD_REQUEST, msg),
        }
    }
    let Ok(mut replies) = app.backend.execute(&translated, atomic).await else {
        return error(Code::BAD_GATEWAY, "backend unavailable or reply too large");
    };
    for (i, grep) in greps {
        let reply = std::mem::replace(&mut replies[i], Reply::Null);
        replies[i] = grep.convert(reply);
    }
    for (i, original) in documents {
        let reply = std::mem::replace(&mut replies[i], Reply::Null);
        replies[i] = json::convert(&original, reply);
    }
    for (i, original) in indices {
        let reply = std::mem::replace(&mut replies[i], Reply::Null);
        replies[i] = index::finish(&app.backend, &original, &translated[i], reply).await;
    }
    for (cmd, reply) in translated.iter().zip(&mut replies) {
        if cmd[0].eq_ignore_ascii_case("COPY")
            && cmd.len() >= 3
            && cmd[1] == cmd[2]
            && matches!(reply,Reply::Error(e) if e.contains("source and destination objects are the same"))
        {
            *reply = Reply::Integer(0);
        }
        if cmd[0].eq_ignore_ascii_case("XINFO")
            && cmd
                .get(1)
                .is_some_and(|s| s.eq_ignore_ascii_case("CONSUMERS"))
            && let Reply::Array(rows) = reply
        {
            // Valkey tracks a NOACK reader even if it has never acknowledged a message.
            rows.retain(|row| !matches!(row, Reply::Array(fields) if has_stat(fields,b"pending",0) && has_stat(fields,b"inactive",-1)));
        }
    }
    let mut result = replies.into_iter().map(|r| r.envelope(encoded));
    if batch {
        Json(result.collect::<Vec<_>>()).into_response()
    } else {
        let reply = result.next().unwrap();
        let code = if reply.get("error").is_some() {
            Code::BAD_REQUEST
        } else {
            Code::OK
        };
        (code, Json(reply)).into_response()
    }
}

async fn subscribe(
    State(app): State<Arc<App>>,
    Path((mode, channel)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !matches!(mode.as_str(), "subscribe" | "psubscribe")
        || channel.contains([',', '\r', '\n'])
        || channel.is_empty()
        || headers
            .get("accept")
            .is_none_or(|v| v != "text/event-stream")
    {
        return error(Code::BAD_REQUEST, "invalid subscription");
    }
    let Ok(permit) = app.streams.clone().try_acquire_owned() else {
        return error(Code::TOO_MANY_REQUESTS, "stream limit reached");
    };
    let mut bytes = Vec::new();
    resp::pack(&mut bytes, &[mode, channel]);
    let Ok(mut socket) = app.backend.connect().await else {
        return error(Code::BAD_GATEWAY, "backend unavailable");
    };
    if socket.write_all(&bytes).await.is_err() {
        return error(Code::BAD_GATEWAY, "subscription failed");
    }
    let Ok(first @ Reply::Array(_)) = resp::read(&mut socket, &mut 65536, 0).await else {
        return error(Code::BAD_GATEWAY, "subscription rejected");
    };
    let events = async_stream::stream! {
        let _permit=permit;
        let mut next=Ok(first);
        while let Ok(Reply::Array(items))=next {
            let mut fields=Vec::new();
            for item in items {
                match item {
                    Reply::Data(v)=>fields.push(String::from_utf8_lossy(&v).into_owned()),
                    Reply::Integer(i)=>fields.push(i.to_string()),
                    _=>return,
                }
            }
            let line=fields.join(",");
            if !line.contains(['\r','\n']) {yield Ok::<_,Infallible>(Event::default().data(line));}
            next=resp::read(&mut socket,&mut 1048576,0).await;
        }
    };
    Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response()
}

async fn ready(State(app): State<Arc<App>>) -> Code {
    match timeout(
        Duration::from_secs(2),
        app.backend.execute(&[vec!["PING".into()]], false),
    )
    .await
    {
        Ok(Ok(replies)) if matches!(replies.as_slice(),[Reply::Data(s)] if s==b"PONG") => Code::OK,
        _ => Code::SERVICE_UNAVAILABLE,
    }
}

fn setting(key: &str, default: usize) -> usize {
    let n = env::var(key)
        .map(|s| s.parse().expect("invalid number"))
        .unwrap_or(default);
    assert!((1..=65535).contains(&n), "{key} out of range");
    n
}

#[tokio::main]
async fn main() {
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("TLS provider");
    let secret = env::var("SRH_TOKEN").expect("missing SRH_TOKEN");
    assert!(
        secret.len() >= 32 && secret.bytes().all(|c| c.is_ascii_graphic()),
        "use a random token of at least 32 printable ASCII bytes"
    );
    let size = setting("SRH_POOL_SIZE", 16);
    let state = Arc::new(App {
        token: Sha256::digest(secret).into(),
        admin: flag("SRH_ALLOW_ADMIN"),
        arrays: flag("SRH_ARRAYS"),
        vector: flag("SRH_VECTOR"),
        search: flag("SRH_SEARCH"),
        json: flag("SRH_JSON"),
        backend: Backend::new(size),
        requests: Semaphore::new(size * 2),
        queue: Semaphore::new(1024),
        streams: Arc::new(Semaphore::new(setting("SRH_STREAMS", 8))),
        deadline: Duration::from_millis(setting("SRH_TIMEOUT_MS", 5000) as u64),
    });
    let router = Router::new()
        .route("/", post(handle))
        .route("/pipeline", post(handle))
        .route("/multi-exec", post(handle))
        .route("/{mode}/{channel}", post(subscribe))
        .route_layer(middleware::from_fn_with_state(state.clone(), guard))
        .route("/healthz", get(|| async { Code::OK }))
        .route("/readyz", get(ready))
        .layer(tower_http::timeout::TimeoutLayer::with_status_code(
            Code::REQUEST_TIMEOUT,
            Duration::from_secs(70),
        ))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", setting("PORT", 8080) as u16))
        .await
        .unwrap();
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
            tokio::select! {_=term.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
        })
        .await
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preflight_entire_batch() {
        for name in [
            "CONFIG",
            "aUth",
            "CLIENT",
            "client|setinfo",
            "select",
            "watch",
            "MULTI",
            "SUBSCRIBE",
            "flushdb",
            "get\u{0}",
        ] {
            let bytes = Bytes::from(json!([["set", "k", "v"], [name, "x"]]).to_string());
            assert_eq!(parse(bytes, true, false), Err(Code::FORBIDDEN));
        }
        assert!(!allowed(&["script".into(), "flush".into()], false));
        assert!(allowed(&["script".into(), "flush".into()], true));
        assert!(allowed(&["eval_ro".into()], false));
    }
}
