use super::{Database, Event, Hub, Identity, MAX_MESSAGE, Peer, Receiver};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{
        Path, Request, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::json;
use std::{convert::Infallible, sync::Arc, time::Duration};

pub(super) fn routes(hub: Hub) -> Router<Database> {
    Router::new()
        .route("/api/ws", get(welcome))
        .route("/api/ws/", get(welcome))
        .route("/api/ws/info", get(info).options(preflight))
        .route("/api/ws/websocket", get(websocket))
        .route("/api/ws/{server}/{session}/websocket", get(websocket))
        .route(
            "/api/ws/{server}/{session}/xhr",
            post(receive).options(preflight),
        )
        .route(
            "/api/ws/{server}/{session}/xhr_streaming",
            post(receive).options(preflight),
        )
        .route("/api/ws/{server}/{session}/eventsource", get(receive))
        .route(
            "/api/ws/{server}/{session}/xhr_send",
            post(send).options(preflight),
        )
        .layer(middleware::from_fn(cors))
        .with_state(hub)
}

async fn welcome() -> &'static str {
    "Welcome to SockJS!\n"
}

async fn info() -> Response {
    let mut bytes = [0; 4];
    if SystemRandom::new().fill(&mut bytes).is_err() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(json!({"websocket":true,"origins":["*:*"],"cookie_needed":false,"entropy":u32::from_le_bytes(bytes)})).into_response()
}

async fn preflight(uri: Uri) -> impl IntoResponse {
    let methods = if uri.path().ends_with("/info") {
        "OPTIONS, GET"
    } else {
        "OPTIONS, POST"
    };
    (
        StatusCode::NO_CONTENT,
        [
            (header::ACCESS_CONTROL_ALLOW_METHODS, methods),
            (header::ACCESS_CONTROL_MAX_AGE, "31536000"),
        ],
    )
}

async fn cors(req: Request, next: Next) -> Response {
    let origin = req.headers().get(header::ORIGIN).cloned();
    let allow = req
        .headers()
        .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
        .cloned();
    let options = req.method() == Method::OPTIONS;
    let mut response = next.run(req).await;
    let h = response.headers_mut();
    h.insert(header::VARY, "Origin".parse().unwrap());
    h.insert(
        header::CACHE_CONTROL,
        "no-store, no-cache, must-revalidate, max-age=0"
            .parse()
            .unwrap(),
    );
    if origin.is_some() {
        h.insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            "true".parse().unwrap(),
        );
    }
    h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        origin.unwrap_or_else(|| "*".parse().unwrap()),
    );
    if options && let Some(value) = allow {
        h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, value);
    }
    response
}

fn frame(event: Event) -> String {
    match event {
        Event::Open => "o".into(),
        Event::Close(code) => format!("c[\"{code}\",\"Normal closure\"]"),
        Event::Message(msg) => format!("a{}", json!([msg.as_ref()])),
        Event::Heartbeat => "h".into(),
    }
}

async fn websocket(
    State(hub): State<Hub>,
    uri: Uri,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let identity = Identity::from_request(&uri, &headers);
    let raw = uri.path() == "/api/ws/websocket";
    upgrade
        .read_buffer_size(4096)
        .write_buffer_size(4096)
        .max_frame_size(MAX_MESSAGE)
        .max_message_size(MAX_MESSAGE)
        .on_upgrade(move |socket| run_websocket(socket, hub, identity, raw))
}

async fn run_websocket(mut socket: WebSocket, hub: Hub, identity: Identity, raw: bool) {
    let Ok(peer) = hub.connect(None, identity).await else {
        return;
    };
    let Some(mut rx) = peer.attach() else {
        return;
    };
    let mut pong_deadline = None;
    loop {
        let event = tokio::select! {
            biased;
            _ = tokio::time::sleep_until(pong_deadline.unwrap_or_else(tokio::time::Instant::now)),
                if pong_deadline.is_some() => {
                    let close = Message::text(r#"c[3000,"No response from heartbeat"]"#);
                    let _ = tokio::time::timeout(Duration::from_secs(1), socket.send(close)).await;
                    break;
                }
            event = rx.next() => event,
            message = socket.recv() => match message {
                Some(Ok(Message::Text(text))) if peer.active() => {
                    if raw {
                        peer.enqueue(text.as_str().into());
                    } else if let Ok(list) = serde_json::from_str::<Vec<String>>(&text) {
                        for item in list {
                            peer.enqueue(item.into());
                        }
                    } else if let Ok(item) = serde_json::from_str::<String>(&text) {
                        peer.enqueue(item.into());
                    } else {
                        break;
                    }
                    continue;
                }
                Some(Ok(Message::Pong(data))) if data.is_empty() => {
                    pong_deadline = None;
                    continue;
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                _ => break,
            },
        };
        let close = matches!(event, Event::Close(_));
        let msg = match event {
            Event::Heartbeat if !raw => {
                // SockJS uses an RFC 6455 control frame on modern WebSockets.
                // Only the HTTP transports use the text "h" heartbeat.
                pong_deadline = Some(tokio::time::Instant::now() + Duration::from_secs(10));
                Message::Ping(Default::default())
            }
            Event::Open | Event::Heartbeat if raw => continue,
            Event::Message(data) if raw => Message::text(data.as_ref().to_owned()),
            Event::Close(_) if raw => break,
            framed => Message::text(frame(framed)),
        };
        if !matches!(
            tokio::time::timeout(Duration::from_secs(5), socket.send(msg)).await,
            Ok(Ok(()))
        ) || close
        {
            break;
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.send(Message::Close(None))).await;
}

fn session_id(server: &str, name: &str) -> Result<(), StatusCode> {
    if [server, name]
        .iter()
        .any(|part| part.len() > 128 || part.contains(['.', '/']))
    {
        Err(StatusCode::NOT_FOUND)
    } else {
        Ok(())
    }
}

async fn send(
    State(hub): State<Hub>,
    Path((server, name)): Path<(String, String)>,
    req: Request,
) -> Result<Response, StatusCode> {
    session_id(&server, &name)?;
    let identity = Identity::from_request(req.uri(), req.headers());
    let peer = hub
        .find(&name)
        .filter(|p| p.identity == identity && p.active())
        .ok_or(StatusCode::NOT_FOUND)?;
    let payload = to_bytes(req.into_body(), MAX_MESSAGE)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let list = match serde_json::from_slice::<Vec<String>>(&payload) {
        Ok(list) => list,
        Err(err) => {
            let msg = if payload.is_empty() || err.is_data() {
                "Payload expected."
            } else {
                "Broken JSON encoding."
            };
            return Ok((StatusCode::INTERNAL_SERVER_ERROR, msg).into_response());
        }
    };
    for item in list {
        peer.enqueue(item.into());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn receive(
    State(hub): State<Hub>,
    Path((server, name)): Path<(String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    session_id(&server, &name)?;
    let identity = Identity::from_request(&uri, &headers);
    let peer = match hub.find(&name) {
        Some(p) => p,
        None => hub
            .connect(Some(name), identity.clone())
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
    };
    if peer.identity != identity {
        return Err(StatusCode::NOT_FOUND);
    }
    let format = if uri.path().ends_with("/xhr") {
        Format::Poll
    } else if uri.path().ends_with("/eventsource") {
        Format::Events
    } else {
        Format::Stream
    };
    Ok(stream(peer, format))
}

#[derive(Clone, Copy)]
enum Format {
    Poll,
    Stream,
    Events,
}

fn stream(peer: Arc<Peer>, format: Format) -> Response {
    let content = match format {
        Format::Events => "text/event-stream",
        _ => "application/javascript; charset=UTF-8",
    };
    let initial = match format {
        Format::Stream => Some("h".repeat(2048) + "\n"),
        Format::Events => Some("\r\n".to_owned()),
        Format::Poll => None,
    };
    let state = (peer.attach(), initial, 0);
    let body = futures_util::stream::unfold(
        state,
        move |(mut rx, initial, size): (Option<Receiver>, _, usize)| async move {
            if size >= MAX_MESSAGE {
                return None;
            }
            if let Some(preamble) = initial {
                return Some((Ok::<_, Infallible>(preamble), (rx, None, size)));
            }
            let (data, end) = if let Some(receiver) = &mut rx {
                let event = receiver.next().await;
                let close = matches!(event, Event::Close(_));
                (frame(event), close)
            } else {
                ("c[2010,\"Another connection still open\"]".into(), true)
            };
            let line = match format {
                Format::Events => format!("data: {data}\r\n\r\n"),
                _ => format!("{data}\n"),
            };
            let count = if end || matches!(format, Format::Poll) {
                MAX_MESSAGE
            } else {
                size + line.len()
            };
            Some((Ok(line), (rx, None, count)))
        },
    );
    ([(header::CONTENT_TYPE, content)], Body::from_stream(body)).into_response()
}
