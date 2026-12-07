#![cfg(unix)]

mod common;

use cloudflared::{TICK, Tunnel, TunnelClosed, TunnelOpened};
use common::{
    BINARY, RATE_LIMITED, REGISTERED, TUNNEL_HOST, TUNNEL_URL, banner, cloudflared, configure, eventually, open,
    staying_open,
};
use laravel::event;
use laravel::testing::prelude::*;

fn opening() -> Application {
    let (binary, _) = staying_open();
    configure(&[(BINARY, &binary)]).create()
}

#[laravel::test(app = opening)]
async fn listeners_hear_where_the_tunnel_opened(app: Application) {
    let events = event::fake();

    app.command("cloudflared:enable").await.assert_successful();
    open(&app).await;

    assert!(eventually(|| !events.dispatched::<TunnelOpened>().is_empty()).await);
    events.assert_dispatched_where::<TunnelOpened>(|opened| opened.url == TUNNEL_URL);
}

fn closing_by_itself() -> Application {
    let (binary, _) = cloudflared(&format!(
        "echo '{}' >&2\necho '{REGISTERED}' >&2\nsleep 0.5",
        banner(TUNNEL_HOST)
    ));
    configure(&[(BINARY, &binary)]).create()
}

fn never_opening() -> Application {
    let (binary, _) = cloudflared(&format!("echo '{RATE_LIMITED}' >&2\nexit 1"));
    configure(&[(BINARY, &binary)]).create()
}

async fn open_and_announced(app: &Application, events: &event::EventFake) {
    app.command("cloudflared:enable").await.assert_successful();
    open(app).await;
    assert!(eventually(|| !events.dispatched::<TunnelOpened>().is_empty()).await);
}

fn closed_at(events: &event::EventFake) -> Vec<String> {
    events
        .dispatched::<TunnelClosed>()
        .iter()
        .map(|closed| closed.url.clone())
        .collect()
}

#[laravel::test(app = opening)]
async fn listeners_hear_a_disabled_tunnel_close(app: Application) {
    let events = event::fake();
    open_and_announced(&app, &events).await;

    app.command("cloudflared:disable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel closes");

    assert_eq!(closed_at(&events), [TUNNEL_URL]);
}

#[laravel::test(app = closing_by_itself)]
async fn listeners_hear_a_tunnel_close_when_cloudflared_exits(app: Application) {
    let events = event::fake();
    let tunnel = app.resolve::<Tunnel>().await;
    open_and_announced(&app, &events).await;

    assert!(eventually(|| !tunnel.is_running()).await);

    assert!(eventually(|| !closed_at(&events).is_empty()).await);
    assert_eq!(closed_at(&events), [TUNNEL_URL]);
}

#[laravel::test(app = opening)]
async fn a_tunnel_closes_once_when_the_server_shuts_down(app: Application) {
    let events = event::fake();
    open_and_announced(&app, &events).await;

    app.tick("cloudflared:close").await.expect("the tunnel closes");
    app.tick("cloudflared:close").await.expect("nothing is left to close");

    assert_eq!(closed_at(&events), [TUNNEL_URL]);
}

#[laravel::test(app = opening)]
async fn restarting_with_a_new_allowlist_closes_the_first_tunnel(app: Application) {
    let events = event::fake();
    open_and_announced(&app, &events).await;

    app.command("cloudflared:enable --allow you@example.com")
        .await
        .assert_successful();
    app.tick(TICK).await.expect("the tunnel restarts");

    assert_eq!(closed_at(&events), [TUNNEL_URL]);
}

#[laravel::test(app = never_opening)]
async fn a_tunnel_that_never_opened_never_closes(app: Application) {
    let events = event::fake();
    let tunnel = app.resolve::<Tunnel>().await;

    app.command("cloudflared:enable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel starts");
    assert!(eventually(|| !tunnel.is_running()).await);
    app.command("cloudflared:disable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel closes");

    events.assert_not_dispatched::<TunnelClosed>();
}

#[laravel::test(app = opening)]
async fn sharing_prints_the_address_with_a_qr_code(app: Application) {
    app.command("cloudflared:enable").await.assert_successful();
    open(&app).await;

    app.command("cloudflared:share")
        .await
        .assert_successful()
        .assert_output_contains("▀")
        .assert_output_contains(TUNNEL_URL);
}

#[laravel::test(app = opening)]
async fn sharing_a_closed_tunnel_says_how_to_open_it(app: Application) {
    app.command("cloudflared:share")
        .await
        .assert_failed()
        .assert_error_output_contains("run `cloudflared:enable`");
}
