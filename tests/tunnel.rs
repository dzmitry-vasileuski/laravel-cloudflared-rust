#![cfg(unix)]

mod common;

use std::io;
use std::time::Duration;

use cloudflared::{TICK, Tunnel};
use common::{
    BINARY, RATE_LIMITED, TUNNEL_URL, banner, calls, cloudflared, configure, enable_while_the_server_runs, eventually,
    open, quick_tunnel, quick_tunnel_log, state, staying_open,
};
use laravel::foundation::ApplicationBuilder;
use laravel::process;
use laravel::testing::prelude::*;

async fn home() -> Redirect {
    redirect!(dashboard)
}

async fn dashboard() -> &'static str {
    "dashboard"
}

fn app_with(envs: &[(&str, &str)]) -> ApplicationBuilder {
    configure(envs).with_routing(|routing, _| {
        routing.web(|route| {
            route.get("/", home);
            route.get("/dashboard", dashboard);
        });
    })
}

fn local() -> Application {
    app_with(&[]).create()
}

fn reopening_at_once() -> Application {
    app_with(&[("CLOUDFLARED_RESTART_SECONDS", "0")]).create()
}

fn untrusting() -> Application {
    app_with(&[("CLOUDFLARED_TRUST_PROXIES", "false")]).create()
}

fn production() -> Application {
    app_with(&[("APP_ENV", "production")]).create()
}

fn open_for_long() -> Application {
    let (binary, _) = staying_open();
    app_with(&[(BINARY, &binary), ("CLOUDFLARED_ENABLE_WAIT_SECONDS", "5")]).create()
}

const STOPS_WHEN_ASKED: &str = "trap 'echo stopped-gracefully >> \"$0.stopped\"; exit 0' TERM\nsleep 30 &\nwait";

fn stopping_gracefully() -> Application {
    let (binary, _) = cloudflared(&format!(
        "echo '{}' >&2\necho '{}' >&2\n{STOPS_WHEN_ASKED}",
        banner(common::TUNNEL_HOST),
        common::REGISTERED
    ));
    app_with(&[(BINARY, &binary)]).create()
}

fn stopped_marker() -> std::path::PathBuf {
    let binary = laravel::config()
        .section::<cloudflared::CloudflaredConfig>()
        .binary
        .clone();
    std::path::PathBuf::from(format!("{binary}.stopped"))
}

fn refused() -> Application {
    let (binary, _) = cloudflared(&format!("echo '{RATE_LIMITED}' >&2\nexit 1"));
    app_with(&[(BINARY, &binary), ("CLOUDFLARED_ENABLE_WAIT_SECONDS", "5")]).create()
}

fn patient() -> Application {
    app_with(&[("CLOUDFLARED_ENABLE_WAIT_SECONDS", "5")]).create()
}

async fn through_the_tunnel(app: &Application) -> Option<String> {
    app.get("/")
        .header("host", "brave-otter-lemon.trycloudflare.com")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", "203.0.113.7")
        .with_ip([127, 0, 0, 1])
        .await
        .header("location")
        .map(str::to_owned)
}

#[laravel::test(app = local)]
async fn the_tunnel_stays_closed_until_it_is_enabled(app: Application) {
    let processes = process::fake();

    app.tick(TICK).await.expect("the tick runs");

    processes.assert_nothing_ran();
    app.command("cloudflared:status")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("Tunnel disabled");
}

#[laravel::test(app = open_for_long)]
async fn enabling_opens_the_app_at_its_quick_tunnel_url(app: Application) {
    let tunnel = app.resolve::<Tunnel>().await;

    app.command("cloudflared:enable")
        .await
        .assert_successful()
        .assert_error_output_contains("Tunnel enabled");
    open(&app).await;

    assert_eq!(tunnel.url().as_deref(), Some(TUNNEL_URL));
    assert!(tunnel.is_running());
}

#[laravel::test(app = local)]
async fn cloudflared_is_kept_apart_from_the_users_own_configuration(app: Application) {
    let processes = process::fake().with(
        "cloudflared tunnel *",
        process::result().error_output(quick_tunnel_log()),
    );

    app.command("cloudflared:enable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel starts");

    processes.assert_ran(&quick_tunnel("20s"));
    assert!(state("cloudflared.yml").exists());
}

#[laravel::test(app = open_for_long)]
async fn disabling_closes_the_tunnel_and_keeps_it_closed(app: Application) {
    let tunnel = app.resolve::<Tunnel>().await;
    app.command("cloudflared:enable").await.assert_successful();
    open(&app).await;

    app.command("cloudflared:disable")
        .await
        .assert_successful()
        .assert_error_output_contains("Tunnel disabled");
    app.tick(TICK).await.expect("the tunnel closes");
    app.tick(TICK).await.expect("the tick runs");

    assert!(!tunnel.is_running());
    assert_eq!(tunnel.url(), None);
    app.command("cloudflared:status")
        .await
        .assert_error_output_contains("Tunnel disabled");
}

#[laravel::test(app = reopening_at_once)]
async fn an_enabled_tunnel_restarts_after_cloudflared_exits(app: Application) {
    let processes = process::fake().with(
        "cloudflared tunnel *",
        process::result().error_output(quick_tunnel_log()),
    );
    let tunnel = app.resolve::<Tunnel>().await;

    app.command("cloudflared:enable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel starts");
    assert!(eventually(|| !tunnel.is_running()).await);
    app.tick(TICK).await.expect("the tunnel restarts");

    processes.assert_ran_times(&quick_tunnel("20s"), 2);
}

#[laravel::test(app = local)]
async fn a_tunnel_that_closed_waits_before_reopening_and_forgets_its_address(app: Application) {
    let processes = process::fake().with(
        "cloudflared tunnel *",
        process::result().error_output(quick_tunnel_log()),
    );
    let tunnel = app.resolve::<Tunnel>().await;

    app.command("cloudflared:enable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel starts");
    assert!(eventually(|| !tunnel.is_running()).await);
    app.tick(TICK).await.expect("the tick runs again");

    processes.assert_ran_times(&quick_tunnel("20s"), 1);
    assert_eq!(tunnel.url(), None);
    app.command("cloudflared:status")
        .await
        .assert_error_output_contains("`cloudflared` closed unexpectedly");
}

#[laravel::test(app = local)]
async fn a_failed_start_waits_before_trying_again(app: Application) {
    let processes = process::fake().with(
        "cloudflared tunnel *",
        process::result().error_output(format!("{RATE_LIMITED}\n")).exit_code(1),
    );
    let tunnel = app.resolve::<Tunnel>().await;

    app.command("cloudflared:enable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel starts");
    assert!(eventually(|| !tunnel.is_running()).await);
    app.tick(TICK).await.expect("the tick runs again");

    processes.assert_ran_times(&quick_tunnel("20s"), 1);
    assert_eq!(tunnel.url(), None);
}

#[laravel::test(app = local)]
async fn a_missing_binary_explains_how_to_fix_it_once_per_attempt(app: Application) {
    let _processes = process::fake().with(
        "cloudflared tunnel *",
        process::result().failed_to_start(io::ErrorKind::NotFound),
    );

    app.command("cloudflared:enable").await.assert_successful();
    let error = app.tick(TICK).await.expect_err("cloudflared is missing").to_string();

    assert!(error.contains("couldn't start `cloudflared`; install it"), "{error}");
    app.tick(TICK).await.expect("the next attempt waits");
    app.command("cloudflared:status")
        .await
        .assert_error_output_contains("couldn't start `cloudflared`");
}

#[laravel::test(app = local)]
async fn a_tunnel_is_not_open_before_cloudflared_connects(app: Application) {
    let (binary, started) = cloudflared(&format!("echo '{}' >&2\nexec sleep 30", banner(common::TUNNEL_HOST)));
    let app_with_binary = app_with(&[(BINARY, &binary)]).create();
    drop(app);
    let app = app_with_binary;
    let tunnel = app.resolve::<Tunnel>().await;

    app.command("cloudflared:enable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel starts");
    assert!(eventually(|| calls(&started).len() == 1).await);

    app.command("cloudflared:status")
        .await
        .assert_error_output_contains("enabled and opening");
    assert_eq!(tunnel.url(), None);
}

#[laravel::test(app = local)]
async fn an_address_left_by_a_stopped_server_is_not_reported(app: Application) {
    let _processes = process::fake();
    app.command("cloudflared:enable").await.assert_successful();
    std::fs::write(
        state("status"),
        format!(r#"{{"cloudflared":null,"allowed":[],"phase":"open","url":"{TUNNEL_URL}","lag":null}}"#),
    )
    .expect("an old status");

    app.command("cloudflared:status")
        .await
        .assert_output_missing(TUNNEL_URL)
        .assert_error_output_contains("It opens when you run `laravel dev` or `laravel serve`.");
    app.command("cloudflared:share").await.assert_failed();
}

#[laravel::test(app = local)]
async fn the_address_of_a_tunnel_that_another_server_runs_is_read_from_its_status(app: Application) {
    let _processes = process::fake();
    let tunnel = app.resolve::<Tunnel>().await;
    app.command("cloudflared:enable").await.assert_successful();
    std::fs::write(
        state("status"),
        format!(r#"{{"cloudflared":42,"allowed":[],"phase":"open","url":"{TUNNEL_URL}","lag":null}}"#),
    )
    .expect("the status of another server");
    assert_eq!(tunnel.url(), None);

    let another_server = std::fs::File::create(state("lock")).expect("a lock file");
    another_server.try_lock().expect("the lock of another server");

    assert_eq!(tunnel.url().as_deref(), Some(TUNNEL_URL));
    assert!(tunnel.is_running());

    drop(another_server);
    assert_eq!(tunnel.url(), None);
    assert!(!tunnel.is_running());
}

#[laravel::test(app = local)]
async fn links_use_https_on_the_tunnel_host_in_the_local_environment(app: Application) {
    assert_eq!(
        through_the_tunnel(&app).await.as_deref(),
        Some("https://brave-otter-lemon.trycloudflare.com/dashboard")
    );
}

#[laravel::test(app = untrusting)]
async fn proxies_can_be_left_untrusted_in_the_local_environment(app: Application) {
    assert_eq!(
        through_the_tunnel(&app).await.as_deref(),
        Some("http://brave-otter-lemon.trycloudflare.com/dashboard")
    );
}

#[laravel::test(app = production)]
async fn only_the_injectable_tunnel_exists_outside_the_local_environment(app: Application) {
    let processes = process::fake();
    let tunnel = app.resolve::<Tunnel>().await;

    app.command("cloudflared:enable").await.assert_failed();

    processes.assert_nothing_ran();
    assert_eq!(tunnel.url(), None);
    assert!(!tunnel.is_running());
    assert!(!state("enabled").exists());
}

#[laravel::test(app = local)]
async fn settings_that_cannot_be_read_keep_the_tunnel_closed(app: Application) {
    let _processes = process::fake();
    let tunnel = app.resolve::<Tunnel>().await;
    app.command("cloudflared:enable --allow a@x.com")
        .await
        .assert_successful();
    std::fs::write(state("enabled"), r#"{"allowed":"a@x.com""#).expect("damaged settings");

    app.tick(TICK).await.expect("the tick runs");

    assert!(!tunnel.is_running());
    app.command("cloudflared:status")
        .await
        .assert_error_output_contains("The saved settings can't be read, so the tunnel stays closed.");
}

#[laravel::test(app = patient)]
async fn enabling_without_a_running_server_returns_at_once(app: Application) {
    let _processes = process::fake();
    let started = std::time::Instant::now();

    app.command("cloudflared:enable")
        .await
        .assert_successful()
        .assert_error_output_contains("It opens when you run `laravel dev` or `laravel serve`.");

    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
}

#[laravel::test(app = open_for_long)]
async fn enabling_waits_for_cloudflare_and_prints_the_url(app: Application) {
    enable_while_the_server_runs(&app)
        .await
        .assert_successful()
        .assert_error_output_contains("Tunnel enabled")
        .assert_output_contains(TUNNEL_URL);
}

#[laravel::test(app = refused)]
async fn enabling_reports_why_cloudflare_refused(app: Application) {
    enable_while_the_server_runs(&app)
        .await
        .assert_successful()
        .assert_error_output_contains("Cloudflare couldn't open it")
        .assert_error_output_contains("status 429");
    app.command("cloudflared:status")
        .await
        .assert_error_output_contains("Cloudflare couldn't open it");
}

#[laravel::test(app = local)]
async fn enabling_without_cloudflared_says_how_to_install_it(app: Application) {
    let _processes = process::fake().with(
        "cloudflared --version",
        process::result().failed_to_start(io::ErrorKind::NotFound),
    );

    app.command("cloudflared:enable")
        .await
        .assert_failed()
        .assert_error_output_contains("`cloudflared` isn't installed; install it")
        .assert_error_output_contains("developers.cloudflare.com");
    app.command("cloudflared:status")
        .await
        .assert_error_output_contains("`cloudflared` isn't installed")
        .assert_error_output_contains("disabled");
}

#[laravel::test(app = stopping_gracefully)]
async fn disabling_lets_cloudflared_finish_instead_of_killing_it(app: Application) {
    app.command("cloudflared:enable").await.assert_successful();
    open(&app).await;

    app.command("cloudflared:disable").await.assert_successful();
    app.tick(TICK).await.expect("the tunnel closes");

    assert!(eventually(|| stopped_marker().exists()).await, "cloudflared was killed");
}

#[laravel::test(app = stopping_gracefully)]
async fn a_stopping_server_waits_for_cloudflared_to_finish(app: Application) {
    app.command("cloudflared:enable").await.assert_successful();
    open(&app).await;

    app.tick("cloudflared:close").await.expect("the tunnel closes");

    assert!(stopped_marker().exists(), "the server didn't wait for cloudflared");
    app.command("cloudflared:status")
        .await
        .assert_error_output_contains("It opens when you run `laravel dev` or `laravel serve`.");
}

fn a_process_that_ps_names_cloudflared() -> std::process::Child {
    let (binary, _) = cloudflared("sleep 30");
    let argument = if cfg!(target_os = "macos") {
        std::fs::copy("/bin/sleep", &binary).expect("a program named cloudflared");
        "30"
    } else {
        "tunnel"
    };
    std::process::Command::new(&binary)
        .arg(argument)
        .spawn()
        .expect("a leftover cloudflared")
}

#[laravel::test(app = open_for_long)]
async fn a_cloudflared_left_by_a_crashed_server_is_stopped_first(app: Application) {
    let leftover = a_process_that_ps_names_cloudflared();
    let leftover_id = leftover.id();
    let leftover = std::sync::Mutex::new(leftover);
    app.command("cloudflared:enable").await.assert_successful();
    std::fs::write(
        state("status"),
        format!(r#"{{"cloudflared":{leftover_id},"allowed":[],"phase":"starting"}}"#),
    )
    .expect("an old status");

    open(&app).await;

    assert!(
        eventually(|| leftover
            .lock()
            .is_ok_and(|mut leftover| matches!(leftover.try_wait(), Ok(Some(_)))))
        .await,
        "the leftover cloudflared kept running"
    );
}

#[laravel::test(app = open_for_long)]
async fn a_cloudflared_that_started_after_the_crashed_server_is_left_running(app: Application) {
    let mut unrelated = a_process_that_ps_names_cloudflared();
    app.command("cloudflared:enable").await.assert_successful();
    std::fs::write(
        state("status"),
        format!(
            r#"{{"cloudflared":{},"allowed":[],"phase":"starting"}}"#,
            unrelated.id()
        ),
    )
    .expect("an old status");
    std::fs::File::options()
        .write(true)
        .open(state("status"))
        .and_then(|status| status.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)))
        .expect("a status from an hour ago");

    open(&app).await;

    let still_running = matches!(unrelated.try_wait(), Ok(None));
    unrelated.kill().expect("the unrelated cloudflared stops");
    assert!(still_running, "a cloudflared the server never started was stopped");
}
