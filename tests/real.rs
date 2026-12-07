#![cfg(unix)]

mod common;

use std::net::TcpListener;
use std::sync::Mutex;
use std::time::Duration;

use cloudflared::{TICK, Tunnel};
use common::{configure, within};
use laravel::http::client;
use laravel::testing::prelude::*;

const ANSWER: &str = "through the real tunnel";

static ORIGIN: Mutex<Option<TcpListener>> = Mutex::new(None);

fn with_a_listening_origin() -> Application {
    let origin = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = origin.local_addr().expect("an address").port().to_string();
    *ORIGIN.lock().expect("the origin") = Some(origin);
    configure(&[
        ("SERVER_PORT", &port),
        ("CLOUDFLARED_DNS_CHECK", "true"),
        ("CLOUDFLARED_DNS_WAIT_SECONDS", "30"),
    ])
    .create()
}

fn serve_the_origin() {
    let origin = ORIGIN.lock().expect("the origin").take().expect("a bound origin");
    origin.set_nonblocking(true).expect("a non-blocking origin");
    let origin = tokio::net::TcpListener::from_std(origin).expect("an origin");
    tokio::spawn(async move { axum::serve(origin, axum::Router::new().fallback(async || ANSWER)).await });
}

#[laravel::test(app = with_a_listening_origin)]
#[ignore = "opens a real Cloudflare Quick Tunnel; run it with `cargo test --test real -- --ignored`"]
async fn the_installed_cloudflared_opens_a_tunnel_that_reaches_the_origin(app: Application) {
    serve_the_origin();
    let tunnel = app.resolve::<Tunnel>().await;

    app.command("cloudflared:enable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel starts");
    assert!(
        within(Duration::from_secs(90), || tunnel.url().is_some()).await,
        "the real cloudflared never reported an open tunnel"
    );
    let url = tunnel.url().expect("an open tunnel");
    assert!(url.ends_with(".trycloudflare.com"), "{url}");

    let mut answer = String::new();
    for _ in 0..30 {
        if let Ok(response) = client::get(&url).await
            && response.successful()
        {
            answer = response.text().into_owned();
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    app.tick("cloudflared:close").await.expect("the tunnel closes");

    assert_eq!(answer, ANSWER);
    assert!(!tunnel.is_running());
}
