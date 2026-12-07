#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cloudflared::{CloudflaredServiceProvider, TICK, Tunnel};
use laravel::foundation::ApplicationBuilder;
use laravel::testing::TestCommandResult;
use laravel::testing::prelude::*;

pub const TUNNEL_HOST: &str = "brave-otter-lemon.trycloudflare.com";
pub const TUNNEL_URL: &str = "https://brave-otter-lemon.trycloudflare.com";
pub const REQUESTING: &str = r#"{"level":"info","message":"Requesting new quick Tunnel on trycloudflare.com..."}"#;
pub const REGISTERED: &str =
    r#"{"connIndex":0,"level":"info","location":"waw06","message":"Registered tunnel connection","protocol":"quic"}"#;
pub const RATE_LIMITED: &str = "quick tunnel provisioning failed with status 429: [10000] Tunnelstore request failed";
pub const BINARY: &str = "CLOUDFLARED_BINARY";
pub const DOMAIN: &str = "CLOUDFLARED_DOMAIN";

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn unique(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "laravel-cloudflared-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

pub fn banner(host: &str) -> String {
    format!(r#"{{"level":"info","message":"|  https://{host}                    |"}}"#)
}

pub fn quick_tunnel_log() -> String {
    format!("{REQUESTING}\n{}\n{REGISTERED}\n", banner(TUNNEL_HOST))
}

pub fn configure(envs: &[(&str, &str)]) -> ApplicationBuilder {
    let base = unique("app");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("public")).expect("a temporary base path");

    let defaults = [
        ("APP_ENV", "local"),
        ("SERVER_PORT", "8765"),
        ("CLOUDFLARED_ENABLE_WAIT_SECONDS", "0"),
        ("CLOUDFLARED_DNS_CHECK", "false"),
    ];
    let all: Vec<(String, String)> = defaults
        .into_iter()
        .filter(|(key, _)| !envs.iter().any(|(given, _)| given == key))
        .chain(envs.iter().copied())
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();

    Application::configure()
        .for_testing(base)
        .with_envs(all)
        .with_providers(|providers| {
            providers.add(CloudflaredServiceProvider);
        })
}

pub fn cloudflared(script: &str) -> (String, PathBuf) {
    let directory = unique("bin");
    std::fs::create_dir_all(&directory).expect("a directory for the fake cloudflared");
    let calls = directory.join("calls");
    let binary = directory.join("cloudflared");
    std::fs::write(
        &binary,
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'cloudflared version 2026.12.0'; exit 0; fi\necho \"$@\" >> '{}'\n{script}\n",
            calls.display()
        ),
    )
    .expect("a fake cloudflared");
    std::fs::set_permissions(&binary, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("an executable");
    (binary.display().to_string(), calls)
}

pub fn staying_open_at(host: &str) -> (String, PathBuf) {
    cloudflared(&format!(
        "echo '{}' >&2\necho '{REGISTERED}' >&2\nexec sleep 30",
        banner(host)
    ))
}

pub fn staying_open() -> (String, PathBuf) {
    staying_open_at(TUNNEL_HOST)
}

pub fn calls(file: &Path) -> Vec<String> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

pub fn state(name: &str) -> PathBuf {
    laravel::config().app.storage_path("framework/cloudflared").join(name)
}

pub fn quick_tunnel(options: &str) -> String {
    let options = if options.is_empty() {
        String::new()
    } else {
        format!(" {options}")
    };
    format!(
        "cloudflared tunnel --config {} --no-autoupdate --output json --grace-period{options} --url http://127.0.0.1:8765",
        state("cloudflared.yml").display()
    )
}

pub async fn eventually(check: impl Fn() -> bool) -> bool {
    within(Duration::from_secs(3), check).await
}

pub async fn within(budget: Duration, check: impl Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + budget;
    loop {
        if check() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub async fn open(app: &Application) {
    let tunnel = app.resolve::<Tunnel>().await;
    app.tick(TICK).await.expect("the tunnel starts");
    assert!(eventually(|| tunnel.url().is_some()).await, "the tunnel never opened");
}

pub async fn enable_while_the_server_runs(app: &Application) -> TestCommandResult {
    app.tick(TICK).await.expect("the server is running");
    let enabled = state("enabled");
    let (result, ()) = tokio::join!(app.command("cloudflared:enable").into_future(), async {
        assert!(eventually(|| enabled.exists()).await, "the tunnel was never enabled");
        app.tick(TICK).await.expect("the tunnel starts");
    });
    result
}
