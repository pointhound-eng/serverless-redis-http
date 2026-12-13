// Keep admission in front of HTTP parsing. The command semaphore alone cannot
// account for slow headers, idle keep-alive sockets or streaming responses.
use axum::Router;
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use std::{sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, watch},
    task::JoinSet,
    time::{sleep, timeout},
};

pub async fn run(listener: TcpListener, app: Router, stop: watch::Sender<bool>) {
    let slots = Arc::new(Semaphore::new(crate::setting("SRH_MAX_CONNECTIONS", 2048)));
    let header_timeout =
        Duration::from_millis(crate::setting("SRH_HEADER_TIMEOUT_MS", 10000) as u64);
    let mut term =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
    let mut tasks = JoinSet::new();
    loop {
        let (socket, permit) = tokio::select! {
            _ = term.recv() => break,
            _ = tokio::signal::ctrl_c() => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => continue,
            result = async {
                let permit = slots.clone().acquire_owned().await.unwrap();
                listener.accept().await.map(|(socket, _)| (socket, permit))
            } => match result {
                Ok(pair) => pair,
                Err(_) => {
                    sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let mut stopping = stop.subscribe();
        let service = TowerToHyperService::new(app.clone());
        tasks.spawn(async move {
            let _permit = permit;
            let _ = socket.set_nodelay(true);
            let connection = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(header_timeout)
                .max_headers(64)
                .max_buf_size(32768)
                .serve_connection(TokioIo::new(socket), service);
            tokio::pin!(connection);
            tokio::select! {
                _ = &mut connection => (),
                _ = stopping.changed() => {
                    connection.as_mut().graceful_shutdown();
                    let _ = connection.await;
                },
            }
        });
    }
    drop(listener);
    stop.send_replace(true);
    // Leave time for the orchestrator to reap the process before its kill deadline.
    if timeout(Duration::from_secs(8), async {
        while tasks.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        eprintln!("shutdown deadline exceeded");
    }
}
