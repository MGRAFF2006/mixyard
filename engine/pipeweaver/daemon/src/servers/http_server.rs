use crate::APP_NAME;
use crate::handler::packet::{
    Messenger, by_last_name, device_cut_ahead, handle_packet, needs_no_engine,
};
use crate::handler::pipewire::components::audio_filters::pwv::effects;
use crate::servers::http_guard::{loopback_guard, note_user};
use actix_cors::Cors;
use actix_web::dev::ServerHandle;
use actix_web::http::header::ContentType;
use actix_web::middleware::{Condition, from_fn};
use actix_web::web::Data;
use actix_web::{App, HttpRequest, HttpResponse, HttpServer, get, post, web};
use actix_ws::{AggregatedMessage, CloseCode, CloseReason, Session};
use anyhow::{Result, anyhow};
use futures_lite::StreamExt;
use include_dir::{Dir, include_dir};
use json_patch::Patch;
use log::{debug, error, info, warn};
use mime_guess::MimeGuess;
use pipeweaver_ipc::commands::DaemonCommand::SetMetering;
use pipeweaver_ipc::commands::{
    DaemonCommand, DaemonRequest, DaemonResponse, DaemonStatus, HttpSettings, WebsocketRequest,
    WebsocketResponse,
};
use pipeweaver_pipewire::DeviceCut;
use pipeweaver_shared::EffectLevels;
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::broadcast::{Receiver, Sender as BroadcastSender};
use tokio::sync::oneshot::Sender;
use tokio::sync::{Mutex, RwLock, mpsc, watch};
use ulid::Ulid;

const WEB_CONTENT: Dir = include_dir!("./daemon/web-content/");
/// Mixyard: held while the metering is switched, so that the switches come in the counter's order.
type ClientCounter = Arc<Mutex<usize>>;

/// Mixyard: how many requests of one WebSocket may wait for their reply.
const MAX_REQUESTS: usize = 1024;

/// Mixyard: requests only the user who runs the daemon may send, over its private socket
/// (web pages and proxies of the user can reach the HTTP API).
const SOCKET_ONLY: &str = "Stopping the daemon is accepted on its local socket only (mixyard stop)";

/// Mixyard: `handle_packet` for a request that came over HTTP or a WebSocket.
async fn handle_http_packet(
    request: DaemonRequest,
    messenger: &Messenger,
) -> Result<DaemonResponse> {
    if matches!(request, DaemonRequest::Daemon(DaemonCommand::Stop)) {
        return Err(anyhow!(SOCKET_ONLY));
    }
    handle_packet(request, messenger).await
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum MeterEvent {
    /// Of a strip or a mix.
    Level { id: Ulid, percent: u8 },
    /// Mixyard: of an effects rack, by its filter id.
    Effects { id: Ulid, effects: EffectLevels },
}

#[derive(Debug, Clone)]
pub struct PatchEvent {
    pub data: Patch,
}

#[derive(Serialize)]
struct WsResponse(WebsocketResponse);

struct AppData {
    messenger: Messenger,
    broadcast_tx: BroadcastSender<PatchEvent>,
    meter_tx: BroadcastSender<MeterEvent>,
    client_counter: ClientCounter,

    manager_alive: watch::Receiver<bool>,
}

pub async fn spawn_http_server(
    messenger: Messenger,
    handle_tx: Sender<Result<ServerHandle>>,
    broadcast_tx: tokio::sync::broadcast::Sender<PatchEvent>,
    meter_tx: tokio::sync::broadcast::Sender<MeterEvent>,
    manager_alive_rx: watch::Receiver<bool>,
    settings: HttpSettings,
) {
    let client_counter = Arc::new(Mutex::new(0));
    let server = HttpServer::new(move || {
        let cors = Cors::default()
            .allowed_origin_fn(|origin, _req_head| {
                origin.as_bytes().starts_with(b"http://127.0.0.1")
                    || origin.as_bytes().starts_with(b"http://localhost")
            })
            .allow_any_method()
            .allow_any_header()
            .max_age(300);
        App::new()
            .wrap(Condition::new(settings.cors_enabled, cors))
            // Registered last, so it runs first: nothing is served to a foreign Host or Origin.
            .wrap(from_fn(loopback_guard))
            .app_data(Data::new(RwLock::new(AppData {
                messenger: messenger.clone(),
                broadcast_tx: broadcast_tx.clone(),
                meter_tx: meter_tx.clone(),
                client_counter: client_counter.clone(),
                manager_alive: manager_alive_rx.clone(),
            })))
            .service(execute_command)
            .service(get_devices)
            .service(websocket)
            .service(websocket_meter)
            .service(effect_presets)
            .default_service(web::to(default))
    })
    .on_connect(note_user)
    .bind((settings.bind_address.clone(), settings.port))
    .and_then(|server| {
        // Mixyard: for a page opened at `[::1]`, or at a `localhost` that means it, which the
        // guard sends to the address above; it refuses all else there. Works without, too.
        match std::net::TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, settings.port)) {
            Ok(listener) => server.listen(listener),
            Err(e) => {
                debug!("[HTTP] Not on [::1]: {e}");
                Ok(server)
            }
        }
    })
    .map(HttpServer::run);

    let server = match server {
        Ok(server) => server,
        Err(e) => {
            let _ = handle_tx.send(Err(anyhow!(
                "Cannot serve the interface on {}:{}: {e}. Is another program using the port?",
                settings.bind_address,
                settings.port
            )));
            return;
        }
    };
    info!(
        "Started {} configuration interface at http://{}:{}/",
        APP_NAME,
        settings.bind_address.as_str(),
        settings.port,
    );

    let _ = handle_tx.send(Ok(server.handle()));

    if server.await.is_ok() {
        info!("[HTTP] Stopped");
    } else {
        warn!("[HTTP] Stopped with Error");
    }
}

#[get("/api/websocket")]
async fn websocket(
    app_data: Data<RwLock<AppData>>,
    req: HttpRequest,
    body: web::Payload,
) -> Result<HttpResponse, actix_web::Error> {
    let (response, mut session, msg_stream) = actix_ws::handle(&req, body)?;

    let data = app_data.read().await;
    let mut manager_alive = data.manager_alive.clone();
    if !*manager_alive.borrow_and_update() {
        actix_web::rt::spawn(async move {
            let _ = session
                .close(Some(CloseReason {
                    code: CloseCode::Restart,
                    description: Some("PipeWire manager is not running".to_string()),
                }))
                .await;
        });

        return Ok(response);
    }

    let usb_tx = data.messenger.clone();
    let mut broadcast_rx = data.broadcast_tx.subscribe();

    // Mixyard: requests are handled one after the other, in a task of their own, so that the loop
    // below goes on reading while one waits. What was read is handled even if the client goes away.
    let (requests, mut queue) =
        mpsc::channel::<(WebsocketRequest, Option<DeviceCut>)>(MAX_REQUESTS);
    let (status_due, mut status_wanted) = watch::channel(false);
    let mut replies = session.clone();
    actix_web::rt::spawn(async move {
        while let Some((request, _cut)) = queue.recv().await {
            let status = matches!(request.data, DaemonRequest::GetStatus);
            if status {
                let _ = status_due.send(true);
            }
            if let Err(reason) = answer(request, &usb_tx, &mut replies).await {
                let _ = replies.clone().close(reason).await;
            }
            if status {
                let _ = status_due.send(false);
            }
        }
    });

    actix_web::rt::spawn(async move {
        let mut msg_stream = msg_stream.aggregate_continuations();
        let close_reason = loop {
            // A status on its way comes before the patches that change it.
            let status_wanted_now = *status_wanted.borrow_and_update();
            tokio::select! {
                // Mixyard: any change, as a slow client can see only that the next engine is up,
                // and its first state comes in no patch.
                _ = manager_alive.changed() => {
                    break Some(CloseReason {
                        code: CloseCode::Restart,
                        description: Some("PipeWire manager stopped".to_string()),
                    });
                }

                Ok(()) = status_wanted.changed() => {}

                patch = broadcast_rx.recv(), if !status_wanted_now => {
                    // Mixyard: a client that missed a patch no longer has the state the next one
                    // changes. The UI connects again and reads all of it.
                    let Ok(patch) = patch else {
                        break Some(CloseReason {
                            code: CloseCode::Again,
                            description: Some("Too slow for the changes".to_string()),
                        });
                    };
                    let message = WsResponse(WebsocketResponse {
                        id: u64::MAX,
                        data: DaemonResponse::Patch(patch.data),
                    });
                    if let Err(e) = send_message(&message, &mut session).await {
                        break e;
                    }
                }
                Some(Ok(msg)) = msg_stream.next() => {
                    match msg {
                        AggregatedMessage::Ping(msg) => {
                            if let Err(e) = session.pong(&msg).await {
                                error!("Failed to send Pong: {}", e);
                                break Some(CloseReason {
                                    code: CloseCode::Error,
                                    description: Some(format!("Failed to Send Pong: {}", e)),
                                });
                            };
                        }
                        AggregatedMessage::Text(msg) => {
                            match serde_json::from_slice::<WebsocketRequest>(msg.as_ref()) {
                                Ok(mut request) => {
                                    // A revoke or disarm cuts its device off now, however long
                                    // the requests before it take (#160, #164).
                                    let mut cut = None;
                                    if let DaemonRequest::Pipewire(command) = request.data {
                                        let command = by_last_name(command);
                                        cut = device_cut_ahead(&command);
                                        request.data = DaemonRequest::Pipewire(command);
                                    }
                                    if requests.try_send((request, cut)).is_err() {
                                        break Some(CloseReason {
                                            code: CloseCode::Policy,
                                            description: Some("Too many unanswered requests".to_string()),
                                        });
                                    }
                                }
                                Err(error) => {
                                    // Ok, we weren't able to deserialise the request into a proper object, we
                                    // now need to confirm whether it was at least valid JSON with a request id
                                    warn!("Error Deserialising Request to Object: {}", error);
                                    warn!("Original Request: {}", msg);

                                    debug!("Attempting Low Level request Id Extraction..");
                                    let request: serde_json::Result<Value> = serde_json::from_str(msg.as_ref());
                                    match request {
                                        Ok(value) => {
                                            if let Some(request_id) = value["id"].as_u64() {
                                                let response = WsResponse(WebsocketResponse {
                                                    id: request_id,
                                                    data: DaemonResponse::Err(error.to_string()),
                                                });
                                                if let Err(e) = send_message(&response, &mut session).await {
                                                    break e;
                                                }
                                            } else {
                                                warn!("id missing, Cannot continue. Closing connection");
                                                let error = CloseReason {
                                                    code: CloseCode::Invalid,
                                                    description: Some(String::from(
                                                        "Missing or invalid Request ID",
                                                    )),
                                                };
                                                break Some(error);
                                            }
                                        }
                                        Err(error) => {
                                            warn!("JSON structure is invalid, closing connection.");
                                            let error = CloseReason {
                                                code: CloseCode::Invalid,
                                                description: Some(error.to_string()),
                                            };
                                            break Some(error);
                                        }
                                    }
                                }
                            }
                        }
                        AggregatedMessage::Binary(_) => {
                            error!("Received Binary Message, aborting!");
                            break Some(CloseReason {
                                code: CloseCode::Unsupported,
                                description: Some("Binary is not Supported".to_string()),
                            });
                        }
                        AggregatedMessage::Pong(_) => {}
                        AggregatedMessage::Close(reason) => {
                            break reason;
                        }
                    }
                }
                else => {
                    break None;
                }
            }
        };

        let _ = session.close(close_reason).await;
    });

    Ok(response)
}

#[get("/api/websocket/meter")]
async fn websocket_meter(
    app_data: Data<RwLock<AppData>>,
    req: HttpRequest,
    body: web::Payload,
) -> Result<HttpResponse, actix_web::Error> {
    let (response, mut session, msg_stream) = actix_ws::handle(&req, body)?;
    let data = app_data.read().await;
    let mut manager_alive = data.manager_alive.clone();
    if !*manager_alive.borrow_and_update() {
        actix_web::rt::spawn(async move {
            let _ = session
                .close(Some(CloseReason {
                    code: CloseCode::Restart,
                    description: Some("PipeWire manager is not running".to_string()),
                }))
                .await;
        });

        return Ok(response);
    }

    let messenger = data.messenger.clone();
    let client_counter = data.client_counter.clone();
    let mut meter_rx = data.meter_tx.subscribe();

    actix_web::rt::spawn(async move {
        // Mixyard: every client asks for the metering, not only the first. After a restart of the
        // engine, clients of the old one can still be counted; it does nothing if it is on.
        {
            let mut clients = client_counter.lock().await;
            *clients += 1;
            let request = DaemonRequest::Daemon(SetMetering(true));
            let _ = handle_packet(request, &messenger).await;
        }

        let mut msg_stream = msg_stream.aggregate_continuations();
        let close_reason = loop {
            tokio::select! {
                // Mixyard: any change, as a slow client can see only that the next engine is up,
                // and that one starts without metering.
                _ = manager_alive.changed() => {
                    break Some(CloseReason {
                        code: CloseCode::Restart,
                        description: Some("PipeWire manager stopped".to_string()),
                    });
                }

                event = next_event(&mut meter_rx) => {
                    let Some(event) = event else {
                        break None;
                    };
                    if let Err(e) = send_message(&event, &mut session).await {
                        break e;
                    }
                }
                Some(Ok(msg)) = msg_stream.next() => {
                    match msg {
                        AggregatedMessage::Ping(msg) => {
                            if let Err(e) = session.pong(&msg).await {
                                error!("Failed to send Pong: {}", e);
                                break Some(CloseReason {
                                    code: CloseCode::Error,
                                    description: Some(format!("Failed to Send Pong: {}", e)),
                                });
                            };
                        }
                        AggregatedMessage::Text(_) => {
                            error!("Received Text Message, aborting!");
                            break Some(CloseReason {
                                code: CloseCode::Unsupported,
                                description: Some("This socket expects no input".to_string()),
                            });
                        }
                        AggregatedMessage::Binary(_) => {
                            error!("Received Binary Message, aborting!");
                            break Some(CloseReason {
                                code: CloseCode::Unsupported,
                                description: Some("Binary is not Supported".to_string()),
                            });
                        }
                        AggregatedMessage::Pong(_) => {}
                        AggregatedMessage::Close(reason) => {
                            break reason;
                        }
                    }
                }
                else => {
                    break None;
                }
            }
        };

        debug!("Session Disconnected: {:?}", close_reason);
        let _ = session.close(close_reason).await;

        // If we're metering, and this is the last client, stop metering
        let mut clients = client_counter.lock().await;
        *clients -= 1;
        if *clients == 0 {
            // Last client disconnected
            debug!("Last Client disconnected, stopping metering");
            let request = DaemonRequest::Daemon(SetMetering(false));
            let _ = handle_packet(request, &messenger).await;
        }
    });
    Ok(response)
}

/// Mixyard: the effects' presets, which never change while the daemon runs.
#[get("/api/effect-presets")]
async fn effect_presets() -> HttpResponse {
    HttpResponse::Ok().json(effects::presets())
}

// So, fun note, according to the actix manual, web::Json uses serde_json to deserialise, good
// news everybody! So do we.. :)
#[post("/api/command")]
async fn execute_command(
    request: web::Json<DaemonRequest>,
    app_data: Data<RwLock<AppData>>,
) -> HttpResponse {
    let data = app_data.read().await;

    if !*data.manager_alive.borrow() && !needs_no_engine(&request.0) {
        return HttpResponse::ServiceUnavailable().json(DaemonResponse::Err(
            "PipeWire manager is not running".to_string(),
        ));
    }

    // Errors propagate weirdly in the javascript world, so send all as OK, and handle there.
    match handle_http_packet(request.0, &data.messenger).await {
        Ok(result) => HttpResponse::Ok().json(result),
        Err(error) => HttpResponse::Ok().json(DaemonResponse::Err(error.to_string())),
    }
}

#[get("/api/get-devices")]
async fn get_devices(app_data: Data<RwLock<AppData>>) -> HttpResponse {
    {
        let data = app_data.read().await;
        if !*data.manager_alive.borrow() {
            return HttpResponse::ServiceUnavailable().finish();
        }
    }

    if let Ok(response) = get_status(app_data).await {
        return HttpResponse::Ok().json(&response);
    }
    HttpResponse::InternalServerError().finish()
}

/// Handles a request that came over a websocket and sends its reply.
async fn answer(
    request: WebsocketRequest,
    messenger: &Messenger,
    session: &mut Session,
) -> Result<(), Option<CloseReason>> {
    let data = match handle_http_packet(request.data, messenger).await {
        Ok(
            data @ (DaemonResponse::Ok
            | DaemonResponse::Err(_)
            | DaemonResponse::Status(_)
            | DaemonResponse::Pipewire(_)
            | DaemonResponse::PipewireAt(..)
            | DaemonResponse::ProfileChanged),
        ) => data,
        Ok(_) => {
            // This should never fucking happen
            return Err(Some(CloseReason {
                code: CloseCode::Abnormal,
                description: Some("Unexpected Message Type".to_string()),
            }));
        }
        Err(error) => DaemonResponse::Err(error.to_string()),
    };
    let id = request.id;
    send_message(&WsResponse(WebsocketResponse { id, data }), session).await
}

/// Mixyard: the next event, past those that came too fast for this receiver; none once there are
/// no more. `Ok(event) = receiver.recv()` in a `select!` would wait for its other branches after
/// missing one: a meter that stands still for good.
pub(crate) async fn next_event<T: Clone>(receiver: &mut Receiver<T>) -> Option<T> {
    loop {
        match receiver.recv().await {
            Ok(event) => return Some(event),
            Err(RecvError::Lagged(missed)) => debug!("Missed {missed} event(s)"),
            Err(RecvError::Closed) => return None,
        }
    }
}

/// Serialises a serialisable into a JSON mess, and send to websocket
async fn send_message<T>(value: &T, session: &mut Session) -> Result<(), Option<CloseReason>>
where
    T: Serialize,
{
    match serde_json::to_string(value) {
        Ok(text) => {
            if let Err(e) = session.text(text).await {
                error!("Failed to send message: {}", e);
                return Err(Some(CloseReason {
                    code: CloseCode::Error,
                    description: Some(e.to_string()),
                }));
            }
        }
        Err(e) => {
            error!("Failed to serialize message: {}", e);
            return Err(Some(CloseReason {
                code: CloseCode::Error,
                description: Some(format!("Serialization Error: {}", e)),
            }));
        }
    }
    Ok(())
}

async fn default(req: HttpRequest) -> HttpResponse {
    let path = if req.path() == "/" || req.path() == "" {
        "/index.html"
    } else {
        req.path()
    };
    let path_part = &path[1..path.len()];
    let file = WEB_CONTENT.get_file(path_part);
    if let Some(file) = file {
        let mime_type = MimeGuess::from_path(path).first_or_octet_stream();
        let mut builder = HttpResponse::Ok();
        builder.insert_header(ContentType(mime_type));
        builder.body(file.contents())
    } else {
        HttpResponse::NotFound().finish()
    }
}

async fn get_status(app_data: Data<RwLock<AppData>>) -> Result<DaemonStatus> {
    let data = app_data.read().await;
    let request = DaemonRequest::GetStatus;

    let result = handle_packet(request, &data.messenger).await?;
    match result {
        DaemonResponse::Status(status) => Ok(status),
        _ => Err(anyhow!("Unexpected Daemon Status Result: {:?}", result)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn events_go_on_after_missed_ones() {
        let (sender, mut receiver) = tokio::sync::broadcast::channel(2);
        for n in 0..5 {
            sender.send(n).unwrap();
        }
        assert_eq!(next_event(&mut receiver).await, Some(3));
        assert_eq!(next_event(&mut receiver).await, Some(4));
        drop(sender);
        assert_eq!(next_event(&mut receiver).await, None);
    }
}
