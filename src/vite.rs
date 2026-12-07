use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HOST, ORIGIN, SEC_WEBSOCKET_PROTOCOL, UPGRADE,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, Version};
use axum::response::{IntoResponse, Response};
use http_body::Frame;
use hyper::body::Incoming;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::{ClientConfig, RootCertStore};
use tokio::task::AbortHandle;

use crate::switch::Switch;

pub(crate) const UNSHARED_VITE: &str =
    "Vite isn't shared, so tunnel pages can't load their scripts.\nShare it with `cloudflared:enable --vite`.";
pub(crate) const VITE_SHARED: &str = "Vite's dev server is shared for hot reload.";
const VITE_PATHS: [&str; 3] = ["/@", "/node_modules/", "/resources/"];
const REWRITTEN: [&str; 3] = ["text/html", "javascript", "text/css"];
const FRESH: Duration = Duration::from_secs(1);

type Connector = HttpsConnector<HttpConnector>;

#[derive(Debug)]
struct Server {
    url: String,
    host: HeaderValue,
    origin: HeaderValue,
}

impl Server {
    fn parse(address: &str) -> Option<Self> {
        let url = address.trim().trim_end_matches('/');
        let host = HeaderValue::from_str(url.parse::<Uri>().ok()?.authority()?.as_str()).ok()?;
        Some(Self {
            url: url.to_owned(),
            host,
            origin: HeaderValue::from_str(url).ok()?,
        })
    }
}

#[derive(Debug, Clone)]
struct Look {
    at: Instant,
    shared: bool,
    running: bool,
    server: Option<Arc<Server>>,
}

#[derive(Debug)]
pub(crate) struct Route {
    server: Arc<Server>,
    public: Arc<str>,
}

#[derive(Debug)]
struct Inner {
    switch: Switch,
    hot_file: PathBuf,
    project: Vec<String>,
    client: OnceLock<Option<Client<Connector, Body>>>,
    look: Mutex<Option<Look>>,
    sockets: Mutex<Vec<AbortHandle>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        for socket in self.sockets.get_mut().unwrap_or_else(PoisonError::into_inner).drain(..) {
            socket.abort();
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Vite(Arc<Inner>);

impl Vite {
    pub(crate) fn new(switch: Switch, hot_file: PathBuf, project: &Path) -> Self {
        Self(Arc::new(Inner {
            switch,
            hot_file,
            project: project_prefixes(project),
            client: OnceLock::new(),
            look: Mutex::default(),
            sockets: Mutex::default(),
        }))
    }

    fn look(&self) -> Look {
        let mut last = self.0.look.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(look) = last.as_ref().filter(|look| look.at.elapsed() < FRESH) {
            return look.clone();
        }
        let look = self.look_now();
        *last = Some(look.clone());
        look
    }

    fn look_now(&self) -> Look {
        let hot = std::fs::read_to_string(&self.0.hot_file).ok();
        Look {
            at: Instant::now(),
            shared: self.0.switch.shares_vite(),
            running: hot.is_some(),
            server: hot.as_deref().and_then(Server::parse).map(Arc::new),
        }
    }

    pub(crate) fn is_running_unshared(&self) -> bool {
        let look = self.look();
        look.running && !look.shared
    }

    pub(crate) fn is_running_unshared_now(&self) -> bool {
        let look = self.look_now();
        look.running && !look.shared
    }

    pub(crate) fn route(&self, public: &Arc<str>) -> Option<Route> {
        let look = self.look();
        let server = look.server.filter(|_| look.shared)?;
        Some(Route {
            server,
            public: Arc::clone(public),
        })
    }

    pub(crate) fn is_socket(request: &Request) -> bool {
        request.headers().contains_key(UPGRADE)
            && request
                .headers()
                .get(SEC_WEBSOCKET_PROTOCOL)
                .and_then(|protocol| protocol.to_str().ok())
                .is_some_and(|protocol| protocol.contains("vite-hmr") || protocol.contains("vite-ping"))
    }

    pub(crate) fn offered(&self, request: &Request) -> Option<Parts> {
        let path = request.uri().path();
        let served = matches!(*request.method(), Method::GET | Method::HEAD)
            && (VITE_PATHS.iter().any(|prefix| path.starts_with(prefix))
                || self.0.project.iter().any(|prefix| path.starts_with(prefix)));
        served.then(|| {
            let (mut parts, ()) = Request::new(()).into_parts();
            parts.method = request.method().clone();
            parts.uri = request.uri().clone();
            parts.headers = request.headers().clone();
            parts
        })
    }

    pub(crate) async fn offer(&self, offered: Parts, route: &Route) -> Option<Response> {
        match self.send(offered, Body::empty(), route).await {
            Some(response) if response.status() == StatusCode::NOT_FOUND => None,
            Some(response) => Some(rewrite(response.map(Body::new), route)),
            None => Some(StatusCode::BAD_GATEWAY.into_response()),
        }
    }

    pub(crate) async fn connect(&self, mut request: Request, route: &Route, held: impl Send + 'static) -> Response {
        let visitor = hyper::upgrade::on(&mut request);
        let (parts, body) = request.into_parts();
        let Some(mut response) = self.send(parts, body, route).await else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        if response.status() != StatusCode::SWITCHING_PROTOCOLS {
            return rewrite(response.map(Body::new), route);
        }

        let vite = hyper::upgrade::on(&mut response);
        let socket = laravel::task::spawn(async move {
            let _held = held;
            if let (Ok(visitor), Ok(vite)) = tokio::join!(visitor, vite) {
                let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(visitor), &mut TokioIo::new(vite)).await;
            }
        });
        let mut sockets = self.0.sockets.lock().unwrap_or_else(PoisonError::into_inner);
        sockets.retain(|socket| !socket.is_finished());
        sockets.push(socket.abort_handle());
        response.map(Body::new)
    }

    async fn send(&self, mut parts: Parts, body: Body, route: &Route) -> Option<hyper::Response<Incoming>> {
        let server = &route.server;
        let path = parts.uri.path_and_query().map_or("/", |path| path.as_str());
        parts.uri = format!("{}{path}", server.url).parse().ok()?;
        parts.version = Version::HTTP_11;
        parts.headers.insert(HOST, server.host.clone());
        parts.headers.insert(ORIGIN, server.origin.clone());
        parts
            .headers
            .insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));

        let client = self.0.client.get_or_init(client).as_ref()?;
        client
            .request(Request::from_parts(parts, body))
            .await
            .inspect_err(|error| tracing::warn!(%error, vite = %server.url, "couldn't reach Vite's dev server"))
            .ok()
    }
}

#[allow(
    deprecated,
    reason = "ring is the provider the framework already builds, and a local Vite dev server needs no post-quantum key exchange"
)]
fn client() -> Option<Client<Connector, Body>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let secured = match HttpsConnectorBuilder::new().with_provider_and_native_roots(Arc::clone(&provider)) {
        Ok(secured) => secured,
        Err(error) => {
            tracing::warn!(%error, "no trusted certificates were found, so only a Vite dev server on `http` is reachable");
            let config = ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .ok()?
                .with_root_certificates(RootCertStore::empty())
                .with_no_client_auth();
            HttpsConnectorBuilder::new().with_tls_config(config)
        }
    };
    let connector = secured.https_or_http().enable_http1().build();
    Some(Client::builder(TokioExecutor::new()).build(connector))
}

fn project_prefixes(project: &Path) -> Vec<String> {
    let mut prefixes: Vec<String> = [std::path::absolute(project), std::fs::canonicalize(project)]
        .into_iter()
        .flatten()
        .map(|directory| url_path(&directory.display().to_string()))
        .collect();
    if prefixes.is_empty() {
        prefixes.push(url_path(&project.display().to_string()));
    }
    prefixes.dedup();
    prefixes
}

fn url_path(directory: &str) -> String {
    let directory = directory.replace('\\', "/");
    let directory = directory.strip_prefix("//?/").unwrap_or(&directory);
    format!("/{}/", directory.trim_matches('/'))
}

pub(crate) fn accept_unencoded(request: &mut Request) {
    request.headers_mut().remove(ACCEPT_ENCODING);
}

fn is_rewritten(headers: &HeaderMap) -> bool {
    !headers.contains_key(CONTENT_ENCODING)
        && headers
            .get(CONTENT_TYPE)
            .and_then(|kind| kind.to_str().ok())
            .is_some_and(|kind| REWRITTEN.iter().any(|text| kind.contains(text)))
}

pub(crate) fn rewrite(response: Response, route: &Route) -> Response {
    if !is_rewritten(response.headers()) {
        return response;
    }

    let (mut parts, body) = response.into_parts();
    parts.headers.remove(CONTENT_LENGTH);
    let rewritten = Rewritten {
        body,
        replacing: Replacing::new(&route.server.url, &route.public),
        trailers: None,
        ended: false,
    };
    Response::from_parts(parts, Body::new(rewritten))
}

#[derive(Debug)]
struct Replacing {
    from: Vec<u8>,
    to: Vec<u8>,
    held: Vec<u8>,
}

impl Replacing {
    fn new(from: &str, to: &str) -> Self {
        Self {
            from: from.as_bytes().to_vec(),
            to: to.as_bytes().to_vec(),
            held: Vec::new(),
        }
    }

    fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let mut text = std::mem::take(&mut self.held);
        text.extend_from_slice(chunk);

        let mut replaced = Vec::with_capacity(text.len());
        let mut rest = text.as_slice();
        while let Some(at) = rest.windows(self.from.len()).position(|window| window == self.from) {
            replaced.extend_from_slice(&rest[..at]);
            replaced.extend_from_slice(&self.to);
            rest = &rest[at + self.from.len()..];
        }

        let begun = (1..self.from.len().min(rest.len() + 1))
            .rev()
            .find(|length| rest.ends_with(&self.from[..*length]))
            .unwrap_or(0);
        let (finished, held) = rest.split_at(rest.len() - begun);
        replaced.extend_from_slice(finished);
        self.held = held.to_vec();
        replaced
    }

    fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.held)
    }
}

#[derive(Debug)]
struct Rewritten {
    body: Body,
    replacing: Replacing,
    trailers: Option<HeaderMap>,
    ended: bool,
}

impl Rewritten {
    fn end(&mut self, trailers: Option<HeaderMap>) -> Option<Frame<Bytes>> {
        self.ended = true;
        self.trailers = trailers;
        let held = self.replacing.finish();
        if held.is_empty() {
            self.trailers.take().map(Frame::trailers)
        } else {
            Some(Frame::data(held.into()))
        }
    }
}

impl http_body::Body for Rewritten {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = &mut *self;
        loop {
            if this.ended {
                return Poll::Ready(this.trailers.take().map(|trailers| Ok(Frame::trailers(trailers))));
            }
            match ready!(Pin::new(&mut this.body).poll_frame(context)) {
                Some(Ok(frame)) => match frame.into_data() {
                    Ok(chunk) => {
                        let replaced = this.replacing.push(&chunk);
                        if !replaced.is_empty() {
                            return Poll::Ready(Some(Ok(Frame::data(replaced.into()))));
                        }
                    }
                    Err(frame) => return Poll::Ready(this.end(frame.into_trailers().ok()).map(Ok)),
                },
                Some(Err(error)) => return Poll::Ready(Some(Err(error))),
                None => return Poll::Ready(this.end(None).map(Ok)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_project_directory_is_matched_by_its_absolute_path() {
        let current = std::env::current_dir().expect("a working directory");

        assert!(project_prefixes(Path::new(".")).contains(&url_path(&current.display().to_string())));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_project_directory_is_matched_by_both_of_its_paths() {
        let root = std::env::temp_dir().join(format!("cloudflared-project-{}", std::process::id()));
        let (real, link) = (root.join("real"), root.join("link"));
        std::fs::create_dir_all(&real).expect("a project directory");
        std::os::unix::fs::symlink(&real, &link).expect("a link to the project directory");
        let canonical = std::fs::canonicalize(&real).expect("the real project directory");

        let prefixes = project_prefixes(&link);
        std::fs::remove_dir_all(&root).expect("the directories are removed");

        assert!(prefixes.contains(&url_path(&link.display().to_string())));
        assert!(prefixes.contains(&url_path(&canonical.display().to_string())));
    }

    #[test]
    fn project_directories_become_url_paths_on_every_platform() {
        assert_eq!(url_path("/home/dev/app"), "/home/dev/app/");
        assert_eq!(url_path(r"C:\Users\dev\app"), "/C:/Users/dev/app/");
        assert_eq!(url_path(r"\\?\C:\Users\dev\app\"), "/C:/Users/dev/app/");
    }

    #[test]
    fn an_address_split_between_chunks_is_still_replaced() {
        let mut replacing = Replacing::new("http://localhost:5173", "https://a.trycloudflare.com");
        let mut page = Vec::new();
        for chunk in [
            "<script src=\"http://local",
            "host:5173/@vite/client\"></script> http:",
            "//x http://localhost:517",
        ] {
            page.extend(replacing.push(chunk.as_bytes()));
        }
        page.extend(replacing.finish());

        assert_eq!(
            String::from_utf8(page).expect("text"),
            "<script src=\"https://a.trycloudflare.com/@vite/client\"></script> http://x http://localhost:517"
        );
    }

    #[test]
    fn text_without_the_address_passes_through_at_once() {
        let mut replacing = Replacing::new("http://localhost:5173", "https://a.trycloudflare.com");

        assert_eq!(replacing.push(b"<p>plain</p>"), b"<p>plain</p>");
        assert_eq!(replacing.finish(), b"");
    }

    fn bare() -> laravel::Application {
        let base = std::env::temp_dir().join(format!("laravel-cloudflared-socket-{}", std::process::id()));
        laravel::Application::configure().for_testing(base).create()
    }

    async fn echoing_vite() -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
        let url = format!("http://{}", listener.local_addr().expect("an address"));
        tokio::spawn(async move {
            let (mut visitor, _) = listener.accept().await.expect("a visitor");
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(visitor.read_u8().await.expect("a request"));
            }
            visitor
                .write_all(b"HTTP/1.1 101 Switching Protocols\r\nconnection: upgrade\r\nupgrade: websocket\r\n\r\n")
                .await
                .expect("an upgrade");
            let mut message = [0u8; 4];
            visitor.read_exact(&mut message).await.expect("a message");
            visitor.write_all(&message).await.expect("an echo");
        });
        url
    }

    #[laravel::test(app = bare)]
    async fn a_hot_reload_socket_is_carried_both_ways(app: laravel::Application) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let state = std::env::temp_dir().join(format!("laravel-cloudflared-socket-state-{}", std::process::id()));
        let switch = Switch::new(crate::store::Store::new(state.clone()));
        switch
            .enable(&crate::switch::Settings {
                vite: true,
                allowed: Vec::new(),
            })
            .expect("an enabled tunnel");
        std::fs::write(state.join("hot"), echoing_vite().await).expect("a hot file");
        let vite = Vite::new(switch, state.join("hot"), Path::new("."));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
        let address = listener.local_addr().expect("an address");
        let through_tunnel = axum::Router::new().fallback(move |request: Request| {
            let vite = vite.clone();
            let app = app.clone();
            async move {
                assert!(Vite::is_socket(&request));
                let route = vite
                    .route(&Arc::from("https://a.trycloudflare.com"))
                    .expect("a shared Vite");
                app.scope(async || vite.connect(request, &route, ()).await).await
            }
        });
        tokio::spawn(async move { axum::serve(listener, through_tunnel).await });

        let mut visitor = tokio::net::TcpStream::connect(address).await.expect("the server");
        visitor
            .write_all(
                b"GET / HTTP/1.1\r\nhost: a.trycloudflare.com\r\nconnection: upgrade\r\nupgrade: websocket\r\nsec-websocket-protocol: vite-hmr\r\n\r\n",
            )
            .await
            .expect("an upgrade request");
        let mut answer = Vec::new();
        while !answer.ends_with(b"\r\n\r\n") {
            answer.push(visitor.read_u8().await.expect("an answer"));
        }
        assert!(
            answer.starts_with(b"HTTP/1.1 101"),
            "{}",
            String::from_utf8_lossy(&answer)
        );

        visitor.write_all(b"ping").await.expect("a message");
        let mut echoed = [0u8; 4];
        visitor.read_exact(&mut echoed).await.expect("an echo");
        assert_eq!(&echoed, b"ping");
    }
}
