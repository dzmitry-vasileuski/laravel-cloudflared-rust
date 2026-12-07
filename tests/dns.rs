#![cfg(unix)]

mod common;

use cloudflared::{TICK, TunnelOpened};
use common::{BINARY, DOMAIN, configure, enable_while_the_server_runs, eventually, state, staying_open_at};
use laravel::event;
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;

fn opened_in(domain: &str, enable_wait: &str) -> Application {
    let (binary, _) = staying_open_at(&format!("tunnel.{domain}"));
    configure(&[
        (BINARY, &binary),
        (DOMAIN, domain),
        ("CLOUDFLARED_DNS_CHECK", "true"),
        ("CLOUDFLARED_DNS_WAIT_SECONDS", "1"),
        ("CLOUDFLARED_ENABLE_WAIT_SECONDS", enable_wait),
    ])
    .create()
}

fn resolvable() -> Application {
    opened_in("localhost", "10")
}

fn stale() -> Application {
    opened_in("invalid", "10")
}

fn reopening() -> Application {
    opened_in("invalid", "0")
}

fn without_nameservers() -> client::HttpFake {
    client::fake().with("cloudflare-dns.com/*", json!({ "Status": 3 }))
}

#[laravel::test(app = resolvable)]
async fn the_tunnel_opens_once_its_address_resolves(app: Application) {
    let _resolver = without_nameservers();
    let events = event::fake();

    enable_while_the_server_runs(&app)
        .await
        .assert_successful()
        .assert_output_contains("https://tunnel.localhost")
        .assert_error_output_missing("resolve");

    assert!(eventually(|| !events.dispatched::<TunnelOpened>().is_empty()).await);
    events.assert_dispatched_where::<TunnelOpened>(|opened| opened.url == "https://tunnel.localhost");
}

#[laravel::test(app = stale)]
async fn an_address_this_machine_cannot_resolve_yet_is_explained(app: Application) {
    let _resolver = without_nameservers();

    enable_while_the_server_runs(&app)
        .await
        .assert_successful()
        .assert_error_output_contains("`tunnel.invalid` doesn't resolve on this machine yet.");
    app.command("cloudflared:status")
        .await
        .assert_successful()
        .assert_output_contains("https://tunnel.invalid")
        .assert_error_output_contains("Give it a minute or two. Other devices can already open the link.")
        .assert_error_output_contains("flush the DNS cache with `");
}

fn is_resolving() -> bool {
    std::fs::read_to_string(state("status")).is_ok_and(|status| status.contains(r#""phase":"resolving""#))
}

#[laravel::test(app = reopening)]
async fn an_address_that_is_still_resolving_is_not_handed_out(app: Application) {
    let _resolver = without_nameservers();
    let tunnel = app.resolve::<cloudflared::Tunnel>().await;

    app.command("cloudflared:enable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel starts");
    assert!(eventually(is_resolving).await, "the DNS check never started");

    assert_eq!(tunnel.url(), None);
    app.command("cloudflared:status")
        .await
        .assert_exit_code(1)
        .assert_output_missing("https://tunnel.invalid")
        .assert_error_output_contains("Waiting for `tunnel.invalid` to resolve.");
    app.command("cloudflared:share").await.assert_failed();
    assert!(eventually(|| tunnel.url().is_some()).await, "the tunnel never opened");
}

#[laravel::test(app = reopening)]
async fn a_tunnel_reopened_while_its_address_resolves_is_announced_once(app: Application) {
    let _resolver = without_nameservers();
    let events = event::fake();

    app.command("cloudflared:enable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel starts");
    assert!(eventually(is_resolving).await, "the DNS check never started");
    app.command("cloudflared:disable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel closes");
    app.command("cloudflared:enable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel reopens");

    assert!(eventually(|| !events.dispatched::<TunnelOpened>().is_empty()).await);
    assert_eq!(events.dispatched::<TunnelOpened>().len(), 1);
}
