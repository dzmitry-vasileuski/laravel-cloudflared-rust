#![cfg(unix)]

mod common;

use cloudflared::TICK;
use common::{BINARY, calls, cloudflared, configure, eventually, quick_tunnel};
use laravel::process;
use laravel::testing::prelude::*;

const OPEN_TO_ANYONE: &str = "Remove the allowed emails and open the tunnel to anyone with the link?";

fn quick() -> Application {
    configure(&[]).create()
}

fn tuned() -> Application {
    configure(&[("CLOUDFLARED_PROTOCOL", "http2"), ("SERVER_SHUTDOWN_TIMEOUT", "7")]).create()
}

fn staying_up() -> Application {
    let (binary, _) = cloudflared("exec sleep 30");
    configure(&[(BINARY, &binary)]).create()
}

#[laravel::test(app = quick)]
async fn allowed_emails_must_sign_in_to_open_a_quick_tunnel(app: Application) {
    let processes = process::fake().with("cloudflared tunnel *", "");

    app.command("cloudflared:enable --allow a@x.com,*@acme.com")
        .await
        .assert_successful()
        .assert_error_output_contains("webhooks and API clients can't get through");
    app.tick(TICK).await.expect("the tunnel starts");

    processes.assert_ran(&quick_tunnel("20s --allowed-mail 'a@x.com,*@acme.com'"));
    app.command("cloudflared:status")
        .await
        .assert_error_output_contains("Only `a@x.com`, `*@acme.com` can open it");
}

#[laravel::test(app = quick)]
async fn something_that_is_not_an_email_is_refused_before_cloudflare_sees_it(app: Application) {
    let processes = process::fake();

    app.command("cloudflared:enable --allow acme.com")
        .await
        .assert_failed()
        .assert_error_output_contains("`acme.com` isn't an email")
        .assert_error_output_contains("`*@example.com` for a whole domain");
    app.tick(TICK).await.expect("the tick runs");

    processes.assert_nothing_ran();
}

#[laravel::test(app = quick)]
async fn enabling_again_without_the_allowed_emails_asks_before_the_tunnel_becomes_public(app: Application) {
    let _processes = process::fake();

    app.command("cloudflared:enable --allow a@x.com")
        .await
        .assert_successful()
        .assert_error_output_missing("was removed");
    app.command("cloudflared:enable")
        .expects_confirmation(OPEN_TO_ANYONE, true)
        .await
        .assert_successful()
        .assert_error_output_contains("anyone with the link instead of `a@x.com`")
        .assert_error_output_contains("The list of allowed emails was removed");
    app.command("cloudflared:enable")
        .await
        .assert_successful()
        .assert_error_output_missing("was removed");
}

#[laravel::test(app = quick)]
async fn declining_keeps_the_allowed_emails(app: Application) {
    let processes = process::fake().with("cloudflared tunnel *", "");

    app.command("cloudflared:enable --allow a@x.com")
        .await
        .assert_successful();
    app.command("cloudflared:enable")
        .expects_confirmation(OPEN_TO_ANYONE, false)
        .await
        .assert_successful()
        .assert_error_output_contains("The list of allowed emails was kept.")
        .assert_error_output_contains("Only `a@x.com` can open it");
    app.tick(TICK).await.expect("the tunnel starts");

    processes.assert_ran(&quick_tunnel("20s --allowed-mail a@x.com"));
}

#[laravel::test(app = quick)]
async fn the_public_option_removes_the_allowed_emails_without_asking(app: Application) {
    let processes = process::fake().with("cloudflared tunnel *", "");

    app.command("cloudflared:enable --allow a@x.com")
        .await
        .assert_successful();
    app.command("cloudflared:enable --public")
        .await
        .assert_successful()
        .assert_error_output_contains("The list of allowed emails was removed");
    app.tick(TICK).await.expect("the tunnel starts");

    processes.assert_ran(&quick_tunnel("20s"));
}

#[laravel::test(app = quick)]
async fn a_public_tunnel_cannot_also_list_allowed_emails(app: Application) {
    let _processes = process::fake();

    app.command("cloudflared:enable --public --allow a@x.com")
        .await
        .assert_failed()
        .assert_error_output_contains("`--public` and `--allow` can't be used together");
}

#[laravel::test(app = staying_up)]
async fn changing_the_allowed_emails_restarts_the_open_tunnel(app: Application) {
    let started = std::path::PathBuf::from(&laravel::config().section::<cloudflared::CloudflaredConfig>().binary)
        .with_file_name("calls");

    app.command("cloudflared:enable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel starts");
    assert!(eventually(|| calls(&started).len() == 1).await, "{:?}", calls(&started));

    app.command("cloudflared:enable --allow b@x.com")
        .await
        .assert_successful();
    app.tick(TICK).await.expect("the tunnel restarts");

    assert!(eventually(|| calls(&started).len() == 2).await, "{:?}", calls(&started));
    assert!(!calls(&started)[0].contains("--allowed-mail"), "{:?}", calls(&started));
    assert!(
        calls(&started)[1].contains("--allowed-mail b@x.com --url http://127.0.0.1:8765"),
        "{:?}",
        calls(&started)
    );
}

#[laravel::test(app = tuned)]
async fn the_protocol_and_shutdown_grace_period_are_passed_to_cloudflared(app: Application) {
    let processes = process::fake().with("cloudflared tunnel *", "");

    app.command("cloudflared:enable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel starts");

    processes.assert_ran(&quick_tunnel("7s --protocol http2"));
}
