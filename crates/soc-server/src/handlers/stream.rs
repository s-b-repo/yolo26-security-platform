use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::State;
use axum::http::header::{self, HeaderName, HeaderValue};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_core::Stream;
use soc_core::{SocStore, SseMessage};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

use crate::state::AppState;

const X_ACCEL_BUFFERING_HEADER: HeaderName = HeaderName::from_static("x-accel-buffering");
const SSE_KEEP_ALIVE_SECS: u64 = 15;
const SSE_CLIENT_RETRY_SECS: u64 = 3;

type BroadcastRecvFut = Pin<
    Box<
        dyn Future<Output = (Result<SseMessage, RecvError>, broadcast::Receiver<SseMessage>)>
            + Send,
    >,
>;

fn next_recv_fut(mut rx: broadcast::Receiver<SseMessage>) -> BroadcastRecvFut {
    Box::pin(async move {
        let res = rx.recv().await;
        (res, rx)
    })
}

/// Zero-task custom [`Stream`] wrapping a `tokio::sync::broadcast::Receiver<SseMessage>`.
///
/// Emits an initial connection comment with retry hint, converts every `SseMessage` to a named
/// SSE event (`event: <type>` + JSON payload), and handles `RecvError::Lagged(n)` gracefully by
/// emitting a lightweight `lagged` notice and continuing without dropping the client.
struct BroadcastSseStream {
    sent_initial: bool,
    fut: Option<BroadcastRecvFut>,
}

impl BroadcastSseStream {
    fn new(rx: broadcast::Receiver<SseMessage>) -> Self {
        Self {
            sent_initial: false,
            fut: Some(next_recv_fut(rx)),
        }
    }
}

impl Stream for BroadcastSseStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if !self.sent_initial {
            self.sent_initial = true;
            let init = Event::default()
                .retry(Duration::from_secs(SSE_CLIENT_RETRY_SECS))
                .comment("connected");
            return Poll::Ready(Some(Ok(init)));
        }

        let Some(fut) = self.fut.as_mut() else {
            return Poll::Ready(None);
        };

        match fut.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready((Ok(msg), rx)) => {
                self.fut = Some(next_recv_fut(rx));
                let event = match Event::default().event(msg.event_name()).json_data(&msg) {
                    Ok(ev) => ev,
                    Err(_) => Event::default()
                        .event(msg.event_name())
                        .data("{}"),
                };
                Poll::Ready(Some(Ok(event)))
            }
            Poll::Ready((Err(RecvError::Lagged(skipped)), rx)) => {
                self.fut = Some(next_recv_fut(rx));
                let lagged = Event::default()
                    .event("lagged")
                    .data(format!(r#"{{"type":"lagged","skipped":{skipped}}}"#));
                Poll::Ready(Some(Ok(lagged)))
            }
            Poll::Ready((Err(RecvError::Closed), _rx)) => {
                self.fut = None;
                Poll::Ready(None)
            }
        }
    }
}

/// `GET /api/stream` (Basic Auth protected real-time Server-Sent Events feed)
pub async fn event_stream<S: SocStore + 'static>(State(state): State<AppState<S>>) -> Response {
    let stream = BroadcastSseStream::new(state.subscribe_sse());
    let mut res = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(SSE_KEEP_ALIVE_SECS))
                .text("keep-alive"),
        )
        .into_response();

    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store"),
    );
    res.headers_mut().insert(
        X_ACCEL_BUFFERING_HEADER,
        HeaderValue::from_static("no"),
    );
    res
}
