#![cfg(unix)]

mod common;

use axum::http::header::{ACCEPT_ENCODING, CONTENT_TYPE, HOST};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Html;
use common::{BINARY, TUNNEL_HOST, TUNNEL_URL, configure, open, staying_open};
use laravel::foundation::ApplicationBuilder;
use laravel::process;
use laravel::testing::prelude::*;

const CLOUDFLARE_WARNING: &str = "https://developers.cloudflare.com/workers/local-development/local-dev-tunnels/";

async fn page(headers: HeaderMap) -> Html<String> {
    let hot = std::fs::read_to_string(laravel::config().app.public_path("hot")).unwrap_or_default();
    let encodings = if headers.contains_key(ACCEPT_ENCODING) {
        "the visitor accepts encodings"
    } else {
        "the page stays unencoded"
    };
    Html(format!(
        r#"<script type="module" src="{}/@vite/client"></script><p>{encodings}</p>"#,
        hot.trim()
    ))
}

async fn events() -> axum::response::Response {
    axum::response::IntoResponse::into_response(([(CONTENT_TYPE, "text/event-stream")], "data: first\n\n"))
}

async fn profile() -> &'static str {
    "the profile of alice"
}

fn app_in(env: &str) -> ApplicationBuilder {
    let (binary, _) = staying_open();
    configure(&[("APP_ENV", env), (BINARY, &binary)]).with_routing(|routing, _| {
        routing.web(|route| {
            route.get("/", page);
            route.get("/@alice", profile);
            route.get("/events", events);
        });
    })
}

fn local() -> Application {
    app_in("local").create()
}

fn leaving_events_alone() -> Application {
    let (binary, _) = staying_open();
    configure(&[(BINARY, &binary), ("CLOUDFLARED_SSE", "false")])
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/events", events);
            });
        })
        .create()
}

async fn open_tunnel(app: &Application) {
    app.command("cloudflared:enable --vite")
        .expects_confirmation(SHARE_VITE, true)
        .await
        .assert_successful();
    open(app).await;
}

const SHARE_VITE: &str = "Share Vite's dev server through the tunnel for hot reload?";

async fn vite() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let url = format!("http://{}", listener.local_addr().expect("an address"));
    let own_url = url.clone();
    let router = axum::Router::new()
        .route(
            "/@vite/client",
            axum::routing::get(move |headers: HeaderMap| async move {
                let host = headers
                    .get(HOST)
                    .and_then(|host| host.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                (
                    [(CONTENT_TYPE, "text/javascript")],
                    format!("// served for {host}\nimport '{own_url}/@vite/env';"),
                )
            }),
        )
        .fallback(|uri: Uri| async move {
            if uri.path().contains("/resources/") {
                Ok((
                    [(CONTENT_TYPE, "text/javascript")],
                    format!("// vite module {}", uri.path()),
                ))
            } else {
                Err(StatusCode::NOT_FOUND)
            }
        });
    tokio::spawn(async move { axum::serve(listener, router).await });
    url
}

async fn stopped_vite() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    format!("http://{}", listener.local_addr().expect("an address"))
}

fn run_hot(url: &str) {
    std::fs::write(laravel::config().app.public_path("hot"), url).expect("the hot file");
}

#[laravel::test(app = local)]
async fn pages_through_the_tunnel_load_vite_from_the_tunnel(app: Application) {
    open_tunnel(&app).await;
    run_hot(&vite().await);

    app.get("/")
        .header("host", TUNNEL_HOST)
        .await
        .assert_ok()
        .assert_see_html(
            r#"<script type="module" src="https://brave-otter-lemon.trycloudflare.com/@vite/client"></script>"#,
        );
}

#[laravel::test(app = local)]
async fn vite_serves_its_files_through_the_tunnel(app: Application) {
    open_tunnel(&app).await;
    let vite = vite().await;
    run_hot(&vite);
    let vite_host = vite.trim_start_matches("http://");

    app.get("/@vite/client")
        .header("host", TUNNEL_HOST)
        .await
        .assert_ok()
        .assert_see(&format!("// served for {vite_host}"))
        .assert_see(&format!("import '{TUNNEL_URL}/@vite/env';"));
}

#[laravel::test(app = local)]
async fn hot_updates_of_project_files_reach_vite_through_the_tunnel(app: Application) {
    open_tunnel(&app).await;
    run_hot(&vite().await);
    let module = format!(
        "{}/resources/js/pages/Welcome.tsx",
        laravel::config().app.base_path.display()
    );

    app.get(format!("{module}?t=1796319565464"))
        .header("host", TUNNEL_HOST)
        .await
        .assert_ok()
        .assert_see(&format!("// vite module {module}"));
}

#[laravel::test(app = local)]
async fn local_visits_are_left_alone(app: Application) {
    open_tunnel(&app).await;
    let vite = vite().await;
    run_hot(&vite);

    app.get("/")
        .header("host", "127.0.0.1:8765")
        .await
        .assert_see_html(&format!(r#"src="{vite}/@vite/client""#));
    app.get("/@vite/client")
        .header("host", "127.0.0.1:8765")
        .await
        .assert_not_found();
}

#[laravel::test(app = local)]
async fn without_vite_running_the_tunnel_serves_only_the_app(app: Application) {
    open_tunnel(&app).await;

    app.get("/@vite/client")
        .header("host", TUNNEL_HOST)
        .await
        .assert_not_found();
}

#[laravel::test(app = local)]
async fn application_routes_that_look_like_vite_paths_still_answer(app: Application) {
    open_tunnel(&app).await;
    run_hot(&vite().await);

    app.get("/@alice")
        .header("host", TUNNEL_HOST)
        .await
        .assert_ok()
        .assert_see("the profile of alice");
}

#[laravel::test(app = local)]
async fn pages_are_asked_for_unencoded_so_their_vite_addresses_can_be_rewritten(app: Application) {
    open_tunnel(&app).await;
    run_hot(&vite().await);

    app.get("/")
        .header("host", TUNNEL_HOST)
        .header("accept-encoding", "gzip, br")
        .await
        .assert_ok()
        .assert_see("the page stays unencoded")
        .assert_see_html(&format!(r#"src="{TUNNEL_URL}/@vite/client""#));
    app.get("/")
        .header("host", "127.0.0.1:8765")
        .header("accept-encoding", "gzip, br")
        .await
        .assert_see("the visitor accepts encodings");
}

#[laravel::test(app = local)]
async fn a_stopped_vite_server_is_a_bad_gateway(app: Application) {
    open_tunnel(&app).await;
    run_hot(&stopped_vite().await);

    app.get("/@vite/client")
        .header("host", TUNNEL_HOST)
        .await
        .assert_status(502);
}

#[laravel::test(app = local)]
async fn declining_the_confirmation_keeps_vite_private(app: Application) {
    run_hot(&vite().await);

    app.command("cloudflared:enable --vite")
        .expects_confirmation(SHARE_VITE, false)
        .await
        .assert_successful()
        .assert_error_output_contains(CLOUDFLARE_WARNING);
    open(&app).await;

    app.get("/@vite/client")
        .header("host", TUNNEL_HOST)
        .await
        .assert_not_found();
}

#[laravel::test(app = local)]
async fn agreeing_to_share_vite_opens_it_through_the_tunnel(app: Application) {
    run_hot(&vite().await);

    open_tunnel(&app).await;

    app.get("/@vite/client")
        .header("host", TUNNEL_HOST)
        .await
        .assert_ok()
        .assert_see("served for");
}

#[laravel::test(app = local)]
async fn enabling_without_vite_while_it_runs_explains_why_tunnel_pages_break(app: Application) {
    let _processes = process::fake();
    run_hot(&vite().await);

    app.command("cloudflared:enable")
        .await
        .assert_successful()
        .assert_error_output_missing(CLOUDFLARE_WARNING)
        .assert_error_output_contains("Vite isn't shared, so tunnel pages can't load their scripts.");
    app.command("cloudflared:status")
        .await
        .assert_error_output_contains("Share it with `cloudflared:enable --vite`.");
}

#[laravel::test(app = local)]
async fn a_shared_vite_raises_no_warning(app: Application) {
    let _processes = process::fake();
    run_hot(&vite().await);

    app.command("cloudflared:enable --vite")
        .expects_confirmation(SHARE_VITE, true)
        .await
        .assert_successful()
        .assert_error_output_missing("isn't shared");
    app.command("cloudflared:status")
        .await
        .assert_error_output_missing("isn't shared");
}

#[laravel::test(app = local)]
async fn sharing_vite_is_declined_when_nobody_can_be_asked(app: Application) {
    let _processes = process::fake();
    run_hot(&vite().await);

    app.command("cloudflared:enable --vite --no-interaction")
        .await
        .assert_successful();

    app.command("cloudflared:status")
        .await
        .assert_error_output_contains("Vite isn't shared");
}

#[laravel::test(app = local)]
async fn server_sent_events_are_gzipped_so_cloudflare_streams_them(app: Application) {
    app.command("cloudflared:enable").await.assert_successful();
    open(&app).await;

    app.get("/events")
        .header("host", TUNNEL_HOST)
        .await
        .assert_ok()
        .assert_header("content-encoding", "gzip");
    app.get("/events")
        .header("host", "127.0.0.1:8765")
        .await
        .assert_header_missing("content-encoding");
}

#[laravel::test(app = leaving_events_alone)]
async fn server_sent_events_are_left_alone_when_asked(app: Application) {
    app.command("cloudflared:enable").await.assert_successful();
    open(&app).await;

    app.get("/events")
        .header("host", TUNNEL_HOST)
        .await
        .assert_ok()
        .assert_header_missing("content-encoding");
}
