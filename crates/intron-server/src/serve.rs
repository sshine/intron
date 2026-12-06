//! JSONL server over a Unix socket or stdin/stdout.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::mpsc;

use intron_core::error::Result;
use intron_core::session_index::SessionIndex;
use intron_protocol::{Command, Response, decode_command, read_value};

use crate::Worker;

/// Serve one connection until EOF. Returns when the peer closes or asks to
/// shut the process down.
pub async fn serve_connection<S>(stream: S, worker: Worker, shutdown: Arc<AtomicBool>) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let mut events = worker.subscribe();

    let event_tx = out_tx.clone();
    let event_task = tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    if let Ok(value) = serde_json::to_value(&event)
                        && event_tx.send(value).is_err()
                    {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let writer_task = tokio::spawn(async move {
        while let Some(value) = out_rx.recv().await {
            let mut line = serde_json::to_string(&value).unwrap_or_else(|_| "{}".into());
            line.push('\n');
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            let _ = writer.flush().await;
        }
    });

    loop {
        let value = match read_value(&mut reader).await {
            Ok(Some(value)) => value,
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(%error, "bad protocol line");
                break;
            }
        };
        let command = match decode_command(value) {
            Ok(command) => command,
            Err(error) => {
                let _ = out_tx.send(json!({"type": "error", "error": error.to_string()}));
                continue;
            }
        };
        let response = dispatch(&worker, &command, &shutdown).await;
        let _ = out_tx.send(serde_json::to_value(response)?);
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
    }

    event_task.abort();
    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}

async fn dispatch(worker: &Worker, command: &Command, shutdown: &AtomicBool) -> Response {
    let data = &command.data;
    match command.kind.as_str() {
        "ping" => Response::ok(
            command,
            json!({"pong": true, "version": intron_core::config::VERSION}),
        ),
        "shutdown" => {
            shutdown.store(true, Ordering::Relaxed);
            Response::ok(command, json!({"stopping": true}))
        }
        "get_state" => Response::ok(command, worker.state_json()),
        "get_messages" => Response::ok(command, json!({"messages": worker.messages()})),
        "get_entries" => Response::ok(command, json!({"entries": worker.entries_json()})),
        "get_models" => match worker.list_models().await {
            Ok(models) => Response::ok(command, json!({"models": models})),
            Err(error) => Response::error(command, error.to_string()),
        },
        "list_sessions" => match SessionIndex::load() {
            Ok(index) => {
                let sessions: Vec<Value> = index
                    .list()
                    .into_iter()
                    .map(|info| serde_json::to_value(info).unwrap_or(Value::Null))
                    .collect();
                Response::ok(command, json!({"sessions": sessions}))
            }
            Err(error) => Response::error(command, error.to_string()),
        },
        "prompt" | "steer" | "follow_up" => {
            let Some(message) = data.get("message").and_then(|value| value.as_str()) else {
                return Response::error(command, "missing message");
            };
            let message = message.to_string();
            let worker = worker.clone();
            let kind = command.kind.clone();
            tokio::spawn(async move {
                match kind.as_str() {
                    "prompt" => {
                        let _ = worker.prompt(message).await;
                    }
                    "steer" => {
                        worker.steer(message);
                    }
                    _ => {
                        worker.follow_up(message);
                    }
                }
            });
            Response::ok(command, json!({"disposition": "started"}))
        }
        "abort" => {
            worker.abort();
            Response::ok(command, json!({"aborting": worker.is_busy()}))
        }
        "set_model" => {
            let Some(model) = data.get("model").and_then(|value| value.as_str()) else {
                return Response::error(command, "missing model");
            };
            match worker.select_model(model) {
                Ok(selection) => Response::ok(
                    command,
                    json!({
                        "model": selection.model,
                        "provider": selection.provider,
                        "effort": selection.effort,
                    }),
                ),
                Err(error) => Response::error(command, error.to_string()),
            }
        }
        "eval" => {
            let Some(source) = data.get("source").and_then(|value| value.as_str()) else {
                return Response::error(command, "missing source");
            };
            let result = worker.eval(source).await;
            Response::ok(
                command,
                json!({
                    "ok": result.ok,
                    "repr": result.repr,
                    "output": result.output,
                    "changed": result.changed,
                    "persisted": result.persisted,
                    "error": result.error,
                }),
            )
        }
        other => Response::error(command, format!("unknown command: {other}")),
    }
}

/// Accept clients until the shutdown flag is set. Only the process that bound
/// the socket unlinks it.
pub async fn serve_unix(
    listener: UnixListener,
    worker: Worker,
    shutdown: Arc<AtomicBool>,
    path: std::path::PathBuf,
) {
    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {
                if shutdown.load(Ordering::Relaxed) { break; }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let worker = worker.clone();
                        let shutdown = shutdown.clone();
                        tokio::spawn(async move {
                            if let Err(error) = serve_connection(stream, worker, shutdown).await {
                                tracing::debug!(%error, "client disconnected");
                            }
                        });
                    }
                    Err(error) => {
                        tracing::warn!(%error, "accept failed");
                        break;
                    }
                }
            }
        }
    }
    let _ = std::fs::remove_file(path);
}

pub async fn serve_stdio(worker: Worker, shutdown: Arc<AtomicBool>) -> Result<()> {
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    serve_connection(tokio::io::join(stdin, stdout), worker, shutdown).await
}
