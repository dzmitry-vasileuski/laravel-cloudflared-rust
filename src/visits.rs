use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::header::{CONTENT_TYPE, HOST};
use axum::response::{IntoResponse, Response};
use http_body::{Frame, SizeHint};
use tower::{Layer, Service, ServiceExt};

use crate::announce;
use crate::sse;
use crate::supervisor::{NAME, PublicUrl};
use crate::vite::{self, UNSHARED_VITE, Vite};

const IN_FLIGHT_LIMIT: usize = 200;
const BUSY: usize = IN_FLIGHT_LIMIT * 4 / 5;
const CALM: usize = IN_FLIGHT_LIMIT / 2;

#[derive(Debug, Default)]
struct Limits {
    in_flight: AtomicUsize,
    warned_busy: AtomicBool,
    warned_vite: Mutex<Option<Arc<str>>>,
}

impl Limits {
    fn enter(self: &Arc<Self>) -> (Flight, Option<usize>) {
        let in_flight = self.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
        let busy = in_flight >= BUSY && !self.warned_busy.swap(true, Ordering::AcqRel);
        (Flight(Arc::clone(self)), busy.then_some(in_flight))
    }

    fn is_new_page_without_vite(&self, public: &Arc<str>) -> bool {
        let mut warned = self.warned_vite.lock().unwrap_or_else(PoisonError::into_inner);
        let new = warned.as_ref() != Some(public);
        *warned = Some(Arc::clone(public));
        new
    }
}

#[derive(Debug)]
struct Flight(Arc<Limits>);

impl Drop for Flight {
    fn drop(&mut self) {
        let left = self.0.in_flight.fetch_sub(1, Ordering::AcqRel) - 1;
        if left <= CALM {
            self.0.warned_busy.store(false, Ordering::Release);
        }
    }
}

#[derive(Debug)]
struct InFlight {
    body: Body,
    _flight: Flight,
}

impl http_body::Body for InFlight {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.body).poll_frame(context)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

fn in_flight(response: Response, flight: Flight) -> Response {
    response.map(|body| Body::new(InFlight { body, _flight: flight }))
}

fn is_of_type(response: &Response, kind: &str) -> bool {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with(kind))
}

#[derive(Debug, Clone)]
pub(crate) struct TunnelVisits {
    tunnel: PublicUrl,
    vite: Vite,
    streams_events: bool,
    limits: Arc<Limits>,
}

impl TunnelVisits {
    pub(crate) fn new(tunnel: PublicUrl, vite: Vite, streams_events: bool) -> Self {
        Self {
            tunnel,
            vite,
            streams_events,
            limits: Arc::default(),
        }
    }

    async fn handle<S>(self, mut request: Request, app: S) -> Response
    where
        S: Service<Request, Error = Infallible>,
        S::Response: IntoResponse,
    {
        let Some(public) = self.visited(&request) else {
            return serve(app, request).await;
        };
        let flight = self.enter();

        let route = self.vite.route(&public);
        if let Some(route) = &route {
            if Vite::is_socket(&request) {
                return self.vite.connect(request, route, flight).await;
            }
            if let Some(offered) = self.vite.offered(&request)
                && let Some(response) = self.vite.offer(offered, route).await
            {
                return in_flight(response, flight);
            }
            vite::accept_unencoded(&mut request);
        }

        let method = request.method().clone();
        let response = serve(app, request).await;
        let response = if let Some(route) = &route {
            vite::rewrite(response, route)
        } else {
            self.notice_unshared_vite(&response, &public);
            response
        };
        if self.streams_events && sse::is_held_back(&method, &response) {
            return in_flight(sse::keep_streaming(response), flight);
        }
        in_flight(response, flight)
    }

    fn visited(&self, request: &Request) -> Option<Arc<str>> {
        let public = self.tunnel.get()?;
        let host = request.headers().get(HOST)?.to_str().ok()?;
        host.eq_ignore_ascii_case(crate::dns::host(&public)).then_some(public)
    }

    fn enter(&self) -> Flight {
        let (flight, busy) = self.limits.enter();
        if let Some(in_flight) = busy {
            announce::warn(
                NAME,
                format!("{in_flight} requests in flight. Cloudflare answers 429 past {IN_FLIGHT_LIMIT}."),
            );
        }
        flight
    }

    fn notice_unshared_vite(&self, response: &Response, public: &Arc<str>) {
        if is_of_type(response, "text/html")
            && self.vite.is_running_unshared()
            && self.limits.is_new_page_without_vite(public)
        {
            announce::warn(NAME, UNSHARED_VITE);
        }
    }
}

async fn serve<S>(app: S, request: Request) -> Response
where
    S: Service<Request, Error = Infallible>,
    S::Response: IntoResponse,
{
    match app.oneshot(request).await {
        Ok(response) => response.into_response(),
        Err(never) => match never {},
    }
}

#[derive(Debug, Clone)]
pub(crate) struct TunnelVisitsService<S> {
    visits: TunnelVisits,
    app: S,
}

impl<S> Layer<S> for TunnelVisits {
    type Service = TunnelVisitsService<S>;

    fn layer(&self, app: S) -> Self::Service {
        TunnelVisitsService {
            visits: self.clone(),
            app,
        }
    }
}

impl<S> Service<Request> for TunnelVisitsService<S>
where
    S: Service<Request, Error = Infallible> + Clone + Send + 'static,
    S::Response: IntoResponse,
    S::Future: Send,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let visits = self.visits.clone();
        let app = self.app.clone();
        Box::pin(async move { Ok(visits.handle(request, app).await) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_tunnel_is_reported_once_until_it_calms_down() {
        let limits = Arc::new(Limits::default());
        let mut flights = Vec::new();
        let mut warnings = Vec::new();
        for _ in 0..IN_FLIGHT_LIMIT {
            let (flight, busy) = limits.enter();
            flights.push(flight);
            warnings.extend(busy);
        }
        assert_eq!(warnings, [BUSY]);

        flights.truncate(CALM);
        flights.extend((CALM..BUSY - 1).map(|_| limits.enter().0));
        assert_eq!(limits.enter().1, Some(BUSY));
    }

    #[test]
    fn a_response_stays_in_flight_until_its_body_is_dropped() {
        let limits = Arc::new(Limits::default());
        let response = in_flight(Response::new(Body::from("streamed")), limits.enter().0);
        assert_eq!(limits.in_flight.load(Ordering::Acquire), 1);

        drop(response);
        assert_eq!(limits.in_flight.load(Ordering::Acquire), 0);
    }
}
