#![doc = include_str!("../README.md")]

mod allowlist;
mod announce;
mod commands;
mod config;
mod dns;
mod output;
mod qr;
mod sse;
mod status;
mod store;
mod switch;
mod tunnel;
mod visits;
mod vite;

use laravel::config::server::Server;
use laravel::config::{Config, Env};
use laravel::container::{Inject, Registrar};
use laravel::event::Event;
use laravel::foundation::{Host, ServiceProvider};
use laravel::http::{MiddlewareConfig, layer};
use laravel::time::ToSpan;

pub use crate::config::{CloudflaredConfig, Protocol};
use crate::store::Store;
use crate::switch::Switch;
pub use crate::tunnel::Tunnel;
use crate::visits::TunnelVisits;
use crate::vite::Vite;

pub const TICK: &str = "cloudflared";

#[derive(Debug, Clone, Event)]
pub struct TunnelOpened {
    pub url: String,
}

#[derive(Debug, Clone, Event)]
pub struct TunnelClosed {
    pub url: String,
}

const CLOSING_TICK: &str = "cloudflared:close";
const STATE_DIRECTORY: &str = "framework/cloudflared";
const LOOPBACK: [&str; 2] = ["127.0.0.1", "::1"];

async fn sync(tunnel: Inject<Tunnel>) -> laravel::Result<()> {
    tunnel.sync().await
}

async fn close(tunnel: Inject<Tunnel>) {
    tunnel.shut_down().await;
}

fn trust_loopback(middleware: &mut MiddlewareConfig) {
    let chosen = std::mem::take(&mut middleware.proxies);
    let application_chose = format!("{chosen:?}") != format!("{:?}", middleware.proxies);
    if application_chose {
        middleware.proxies = chosen;
    } else {
        middleware.trust_proxies(LOOPBACK);
    }
}

fn origin(server: &Server) -> String {
    let host = match server.host.as_str() {
        "0.0.0.0" | "" => "127.0.0.1".to_owned(),
        "::" => "[::1]".to_owned(),
        host if host.contains(':') => format!("[{host}]"),
        host => host.to_owned(),
    };
    format!("http://{host}:{}", server.port)
}

#[derive(Debug, Default)]
pub struct CloudflaredServiceProvider;

impl ServiceProvider for CloudflaredServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        let config = app.config().section::<CloudflaredConfig>().clone();
        let server = app.config().section::<Server>();
        let origin = origin(server);
        let grace_period = *server.shutdown_timeout;
        let store = Store::new(app.config().app.storage_path(STATE_DIRECTORY));
        let switch = Switch::new(store.clone());
        let trust_proxies = config.trust_proxies;
        let sse = config.sse;
        let tunnel = Tunnel::new(config, origin, grace_period, switch.clone(), store);

        if app.config().app.env.is_local() {
            let vite = Vite::new(switch, app.config().app.public_path("hot"), &app.config().app.base_path);
            let middleware = app.middleware();
            if trust_proxies {
                trust_loopback(middleware);
            }
            middleware.prepend(layer(TunnelVisits::new(tunnel.public_url(), vite.clone(), sse)));

            app.instance(vite);
            app.discover(env!("CARGO_CRATE_NAME"));
            app.ticks()
                .every(2.seconds(), sync)
                .name(TICK)
                .immediately()
                .when(Host::is_server);
            app.ticks()
                .every(8760.hours(), close)
                .name(CLOSING_TICK)
                .run_on_shutdown()
                .when(Host::is_server);
        }
        app.instance(tunnel);
    }
}
