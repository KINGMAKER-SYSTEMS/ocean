//! One row for each request to a model.
//!
//! Every request leaves through [`crate::stream_simple`], which measures it here
//! when the caller put a [`Meter`] into the options. The row goes to the sink of
//! that meter once the reply ends, fails or is dropped, also when it is dropped
//! before it began. A sink must not wait: it is called between two parts of a reply.

use std::future::Future;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::StreamExt;
use ocean_core::usage::{Asker, LimitReading, Login, ModelRequest, RequestFailure, Tokens};
use reqwest::header::HeaderMap;

use crate::{
    failure, limits, now_ms, AssistantMessageEvent, AssistantMessageEventStream, Error,
    FailureClass, Model, Result, StopReason, StreamOptions, Usage,
};

/// Where the rows go.
#[derive(Clone)]
pub struct MeterSink(Arc<dyn Fn(ModelRequest) + Send + Sync>);

impl MeterSink {
    pub fn new(sink: impl Fn(ModelRequest) + Send + Sync + 'static) -> Self {
        Self(Arc::new(sink))
    }

    pub fn send(&self, row: ModelRequest) {
        (self.0)(row);
    }
}

impl std::fmt::Debug for MeterSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MeterSink")
    }
}

/// Who sends the request, with which login, and where its row goes.
#[derive(Clone, Debug)]
pub struct Meter {
    pub sink: MeterSink,
    pub asker: Asker,
    pub login: Login,
}

tokio::task_local! {
    /// The request that the providers send in this task.
    static WIRE: Arc<Wire>;
}

/// What only the code that sends a request sees of it.
#[derive(Default)]
struct Wire {
    tries: AtomicU32,
    said: Mutex<Said>,
}

/// What the headers of the answers say.
#[derive(Default)]
struct Said {
    /// Of the last answer.
    request_id: Option<String>,
    /// Of the last answer that had any.
    limits: Option<LimitReading>,
}

impl Wire {
    fn said(&self) -> std::sync::MutexGuard<'_, Said> {
        self.said.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A provider sends the request, for the first time or again.
pub(crate) fn sending() {
    let _ = WIRE.try_with(|wire| wire.tries.fetch_add(1, Relaxed));
}

/// A provider answered it, with a reply or a refusal.
pub(crate) fn answered(headers: &HeaderMap) {
    let id = ["request-id", "x-request-id"]
        .iter()
        .find_map(|name| headers.get(*name)?.to_str().ok());
    let _ = WIRE.try_with(|wire| {
        let mut said = wire.said();
        said.request_id = id.map(str::to_owned);
        if let Some(limits) = limits::read(headers) {
            said.limits = Some(limits);
        }
    });
}

/// Send `request` and measure it, if `options` have a meter.
pub(crate) async fn measure(
    model: &Model,
    options: &StreamOptions,
    request: impl Future<Output = Result<AssistantMessageEventStream>>,
) -> Result<AssistantMessageEventStream> {
    let Some(meter) = &options.meter else {
        return request.await;
    };
    let mut reading = Reading::new(meter.clone(), model, options.api_key.clone());
    let mut stream = match WIRE.scope(reading.wire.clone(), request).await {
        Ok(stream) => stream,
        Err(error) => {
            reading.end(None, Some(reading.failure(&error)));
            return Err(error);
        }
    };
    // A CLI starts only with the stream, so nobody has counted it.
    let _ = reading.wire.tries.compare_exchange(0, 1, Relaxed, Relaxed);
    Ok(Box::pin(async_stream::stream! {
        while let Some(event) = stream.next().await {
            reading.see(&event);
            yield event;
        }
        reading.end(None, Some(stopped(FailureClass::Interrupted)));
    }))
}

/// A request under way.
struct Reading {
    meter: Meter,
    /// `None` once the row is sent.
    row: Option<ModelRequest>,
    started: Instant,
    wire: Arc<Wire>,
    /// Kept to be sure that no row holds it.
    secret: Option<String>,
}

impl Reading {
    fn new(meter: Meter, model: &Model, secret: Option<String>) -> Self {
        let row = ModelRequest {
            at_ms: now_ms(),
            asker: meter.asker.clone(),
            login: meter.login.clone(),
            api: model.api.clone(),
            model: model.id.clone(),
            tokens: None,
            first_token_ms: None,
            total_ms: 0,
            tries: 0,
            cost: None,
            failure: None,
            request_id: None,
            limits: None,
        };
        Self {
            meter,
            row: Some(row),
            started: Instant::now(),
            wire: Arc::default(),
            secret: secret.filter(|secret| !secret.is_empty()),
        }
    }

    fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn see(&mut self, event: &Result<AssistantMessageEvent>) {
        match event {
            Ok(AssistantMessageEvent::Done { message, .. }) => {
                self.end(tokens(&message.usage), None);
            }
            Ok(AssistantMessageEvent::Error { reason, error }) => {
                let class = match reason {
                    StopReason::Aborted => FailureClass::Cancelled,
                    _ => FailureClass::Other,
                };
                self.end(tokens(&error.usage), Some(stopped(class)));
            }
            Ok(event) if is_reply(event) => {
                let elapsed = self.elapsed_ms();
                if let Some(row) = &mut self.row {
                    row.first_token_ms.get_or_insert(elapsed);
                }
            }
            Ok(_) => {}
            Err(error) => self.end(None, Some(self.failure(error))),
        }
    }

    fn failure(&self, error: &Error) -> RequestFailure {
        let failure = error.failure();
        let code = failure::provider_code(error);
        RequestFailure {
            class: failure.class.as_str(),
            status: error.http_status(),
            code: code.and_then(|code| self.name(&code)),
            resets_at_ms: failure.resets_in.map(|wait: Duration| {
                let wait = i64::try_from(wait.as_millis()).unwrap_or(i64::MAX);
                now_ms().saturating_add(wait)
            }),
        }
    }

    /// `text` from a provider if it can only be a name: short, one word and
    /// without the key of the request.
    fn name(&self, text: &str) -> Option<String> {
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.:/".contains(&byte);
        let one_word = (1..=128).contains(&text.len()) && text.bytes().all(plain);
        let secret = self.secret.as_deref();
        let clean = one_word && !secret.is_some_and(|secret| text.contains(secret));
        clean.then(|| text.to_owned())
    }

    /// Send the row. Only the first end counts.
    fn end(&mut self, tokens: Option<Tokens>, failure: Option<RequestFailure>) {
        let Some(row) = self.row.take() else {
            return;
        };
        let Said { request_id, limits } = std::mem::take(&mut *self.wire.said());
        self.meter.sink.send(ModelRequest {
            tokens,
            total_ms: self.elapsed_ms(),
            tries: self.wire.tries.load(Relaxed),
            failure,
            request_id: request_id.and_then(|id| self.name(&id)),
            limits,
            ..row
        });
    }
}

impl Drop for Reading {
    /// Whoever asked does not want the reply any more.
    fn drop(&mut self) {
        self.end(None, Some(stopped(FailureClass::Cancelled)));
    }
}

fn stopped(class: FailureClass) -> RequestFailure {
    RequestFailure {
        class: class.as_str(),
        status: None,
        code: None,
        resets_at_ms: None,
    }
}

/// Whether the model has begun to answer with `event`.
fn is_reply(event: &AssistantMessageEvent) -> bool {
    use AssistantMessageEvent::{NativeProgress, NativeToolStart, Start};
    match event {
        Start | NativeProgress { .. } => false,
        // Ocean's own note that it starts the CLI.
        NativeToolStart { id, .. } => id != "native-cli",
        _ => true,
    }
}

/// `None` when the provider did not say what the request used.
fn tokens(usage: &Usage) -> Option<Tokens> {
    let cache = usage.cache_read + usage.cache_write;
    if usage.input + usage.output + cache == 0 {
        return None;
    }
    // Anthropic and the CLIs count cached tokens beside `input`, the others in it.
    // The total tells which.
    let beside = usage.total_tokens == usage.input + usage.output + cache;
    Some(Tokens {
        fresh: if beside {
            usage.input
        } else {
            usage.input.saturating_sub(cache)
        },
        cached: usage.cache_read,
        written: usage.cache_write,
        output: usage.output,
        reasoning: usage.reasoning,
    })
}
