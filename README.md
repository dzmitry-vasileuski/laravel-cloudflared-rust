# Cloudflare Quick Tunnels for Laravel Rust

[![Crates.io](https://img.shields.io/crates/v/vasileuski-laravel-cloudflared.svg)](https://crates.io/crates/vasileuski-laravel-cloudflared)
[![Documentation](https://img.shields.io/docsrs/vasileuski-laravel-cloudflared)](https://docs.rs/vasileuski-laravel-cloudflared)
[![CI](https://github.com/dzmitry-vasileuski/laravel-cloudflared-rust/actions/workflows/ci.yml/badge.svg)](https://github.com/dzmitry-vasileuski/laravel-cloudflared-rust/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/crates/l/vasileuski-laravel-cloudflared)](./LICENSE)

Give your local [Laravel for Rust](https://github.com/laravel/rust-framework) application a public `https` address while `laravel dev` or `laravel serve` runs, through a free [Cloudflare Quick Tunnel](https://developers.cloudflare.com/tunnel/get-started/quick-tunnels/).

![Enabling the tunnel and starting the server, which prints the public address](https://raw.githubusercontent.com/dzmitry-vasileuski/laravel-cloudflared-rust/main/art/open.svg)

Use it to receive webhooks, open the application on a phone, or show work in progress to someone else.

- It needs no Cloudflare account. Each tunnel gets a random `trycloudflare.com` address.
- You enable it once. After that the tunnel opens with the server and reopens if `cloudflared` exits.
- `--vite` shares Vite's dev server, so pages load their scripts and hot reload works on any device.
- `--allow` lets only the emails you list open the address.
- URLs, redirects and secure cookies use `https` through the tunnel without configuration.
- Server-Sent Events stream through the tunnel. A Quick Tunnel otherwise holds them back until the response ends.
- A `TunnelOpened` event and an injectable `Tunnel` give your code the address, for example to register a webhook.

The tunnel exists only in the `local` environment. Elsewhere the provider registers the injectable `Tunnel`, which stays closed, and no commands, tick or middleware.

This is a community package. It isn't affiliated with, or endorsed by, Laravel or Cloudflare.

## Contents

- [Requirements](#requirements)
- [Installation](#installation)
- [Quick start](#quick-start)
- [How the tunnel behaves](#how-the-tunnel-behaves)
- [Hot reload with Vite](#hot-reload-with-vite)
- [Limiting who can open it](#limiting-who-can-open-it)
- [Using the address in your code](#using-the-address-in-your-code)
- [Server-Sent Events](#server-sent-events)
- [Commands](#commands)
- [Configuration](#configuration)
- [Events](#events)
- [What the package adds to your application](#what-the-package-adds-to-your-application)
- [Limits of Quick Tunnels](#limits-of-quick-tunnels)
- [Troubleshooting](#troubleshooting)
- [Security](#security)
- [Testing your application](#testing-your-application)
- [Changelog](#changelog)
- [Security vulnerabilities](#security-vulnerabilities)
- [License](#license)

## Requirements

| Needs | Version |
| --- | --- |
| Laravel for Rust (`laravel-rust`) | 0.1 or 0.2 |
| Rust | 1.99 or newer |
| [`cloudflared`](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/downloads/) | Any recent release, on your `PATH` |
| Operating system | Linux or macOS. Windows has its own code paths, but the test suite doesn't run them |

## Installation

Install `cloudflared`:

```shell
brew install cloudflared                      # macOS
winget install --id Cloudflare.cloudflared    # Windows
```

On Linux, use [Cloudflare's packages](https://pkg.cloudflare.com/index.html) or [download the binary](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/downloads/).

Add the package:

```shell
cargo add vasileuski-laravel-cloudflared
```

Register its service provider in `src/app.rs`. The crate's library name is `cloudflared`:

```rust
use laravel::foundation::{Application, ApplicationBuilder};

pub fn configure() -> ApplicationBuilder {
    Application::configure().with_providers(|providers| {
        providers.add(cloudflared::CloudflaredServiceProvider);
    })
}
```

The package keeps its state in `storage/framework/cloudflared`. Add that directory to `.gitignore`:

```gitignore
/storage/framework/cloudflared
```

### Keeping it out of production builds

A plain dependency is compiled into every build, including production ones where the package does nothing. To leave it out of release builds, make it optional behind a feature of your application:

```toml
[dependencies]
vasileuski-laravel-cloudflared = { version = "0.2", optional = true }

[features]
tunnel = ["dep:vasileuski-laravel-cloudflared"]
```

```rust,ignore
Application::configure().with_providers(|providers| {
    #[cfg(feature = "tunnel")]
    providers.add(cloudflared::CloudflaredServiceProvider);
})
```

Develop with `--features tunnel` and build releases without it. Your code that injects `Tunnel` or listens for its events needs the same `#[cfg(feature = "tunnel")]`.

## Quick start

Enable the tunnel, then start the server:

```shell
laravel cloudflared:enable
laravel dev
```

The server prints the address when the tunnel is open. `cloudflared:status` prints it again:

```text
$ laravel cloudflared:status
Cloudflare Quick Tunnel enabled.
https://brave-otter-lemon.trycloudflare.com
```

`cloudflared:share` prints the address with a QR code, to open it on a phone.

![cloudflared:status prints the address, and cloudflared:share prints it with a QR code](https://raw.githubusercontent.com/dzmitry-vasileuski/laravel-cloudflared-rust/main/art/share.svg)

When the server is already running, `cloudflared:enable` waits until the tunnel is open and prints its address. Close the tunnel with `laravel cloudflared:disable`.

## How the tunnel behaves

- The tunnel stays enabled across restarts until you run `cloudflared:disable`. The setting is saved in `storage/framework/cloudflared`, not in `.env`.
- It opens within two seconds of `laravel dev` or `laravel serve` starting. Console commands, queue workers and tests never open it.
- The address is new each time the tunnel opens, including after every server restart. Read it with `cloudflared:status`, or listen for the [`TunnelOpened` event](#events).
- The address is announced once it works. The package waits until `cloudflared` has connected and the address resolves in DNS. Only then does it print the address, return it from `Tunnel::url()` and dispatch `TunnelOpened`.
- The DNS check doesn't go through your resolver first, because a resolver that is asked too early caches the address as missing. The package asks `cloudflare-dns.com` for the nameservers of `trycloudflare.com` and queries those directly. When they can't be reached, it waits three seconds instead. `CLOUDFLARED_DNS_CHECK=false` turns the check off.
- When `cloudflared` exits, the server starts it again after `CLOUDFLARED_RESTART_SECONDS`. Starts that fail, such as when Cloudflare rate-limits new tunnels, back off up to five minutes.
- When the server stops or the tunnel is disabled, `cloudflared` gets the server's shutdown timeout to finish the requests in progress. A `cloudflared` that a crashed server left running is stopped when the next server starts. On Linux and macOS, a `cloudflared` that started after the crashed server last recorded its status is left alone, because it isn't the package's own.
- One server runs the tunnel. The first server of an application holds a lock file in `storage/framework/cloudflared`. A second server doesn't open a tunnel, says so when the tunnel is enabled, and takes over when the first one stops.
- The package runs `cloudflared` with a configuration file of its own, so your `~/.cloudflared/config.yml` is neither used nor changed.

## Hot reload with Vite

In development, pages opened through the tunnel can't load their scripts, because the scripts point at Vite's address on your machine. Sharing Vite's dev server fixes that:

```shell
laravel cloudflared:enable --vite
```

The command asks you to confirm, because anyone with the link can then read every file Vite serves from your project. Vite serves most files under the project root when asked for them by path, which can include backend code, logs and a local database file. Combine `--vite` with [`--allow`](#limiting-who-can-open-it) unless you trust everyone who gets the link.

With sharing on:

- Vite's files and its hot-reload socket are served from the tunnel's address, so hot reload works on any device.
- Vite's local address in pages, scripts and styles is replaced with the tunnel's.
- Requests Vite doesn't know go on to your application, so a route such as `/@alice` keeps working.

Sharing stays on until you run `cloudflared:enable` without `--vite`. Production builds (`public/build`) need none of this.

## Limiting who can open it

Pass the emails that may open the address:

```shell
laravel cloudflared:enable --allow you@example.com
laravel cloudflared:enable --allow you@example.com,teammate@example.com
laravel cloudflared:enable --allow '*@acme.com'
```

![Enabling the tunnel for one email while the server runs](https://raw.githubusercontent.com/dzmitry-vasileuski/laravel-cloudflared-rust/main/art/allow.svg)

Visitors enter their email, and Cloudflare sends a one-time PIN to the addresses on the list. `*@acme.com` allows a whole domain. Repeat `--allow` or separate emails with commas.

Visitors sign in through a browser, so webhooks and API clients can't get through an address with an allowlist.

Running `cloudflared:enable` again without `--allow` asks before it removes the list, and keeps the list when you decline or when nobody can answer. Pass `--public` to remove it without the question. When the list is removed, the tunnel restarts at a new address that anyone with the link can open.

## Using the address in your code

During a request that comes through the tunnel, the URLs your application generates use the tunnel's `https` address, because the package trusts `cloudflared` as a local proxy.

Outside a request, inject `Tunnel` to read the tunnel's state. It answers in every process of the application, so a console command or a queue worker reads the tunnel that the server runs:

| Method | Returns |
| --- | --- |
| `Tunnel::url()` | The public address, or `None` until the tunnel is open and announced |
| `Tunnel::is_running()` | Whether a server of this application runs `cloudflared` now, open or still opening |
| `Tunnel::origin()` | The local address the tunnel points at, such as `http://127.0.0.1:8000` |

```rust
use cloudflared::Tunnel;
use laravel::container::Inject;

pub async fn webhook_address(tunnel: Inject<Tunnel>) -> String {
    let base = tunnel.url().unwrap_or_else(|| tunnel.origin().to_owned());
    format!("{base}/webhooks/payments")
}
```

To act when the address changes, for example to register a webhook with a payment provider, listen for `TunnelOpened`:

```rust
use cloudflared::TunnelOpened;
use laravel::event::{Event, listener};
use laravel::http::client;
use serde_json::json;

#[listener]
pub async fn register_webhook(event: Event<TunnelOpened>) -> laravel::Result<()> {
    client::post("https://api.example.com/webhooks")
        .json(json!({ "url": format!("{}/webhooks/payments", event.url) }))
        .await?;

    Ok(())
}
```

For scripts, the commands print only the address on standard output and everything else on standard error:

```shell
if url=$(laravel cloudflared:status 2>/dev/null); then
    echo "Open at $url"
fi
```

`cloudflared:status` exits with 0 only when the tunnel is open, and with 1 while it is disabled, still opening or failed.

## Server-Sent Events

Cloudflare holds back a `GET` response of a Quick Tunnel until it ends, which breaks Server-Sent Events. The package sends a `GET` response of type `text/event-stream` that comes through the tunnel as gzip, flushed after every event, and Cloudflare passes that on immediately. Your handlers stay as they are.

- Cloudflare doesn't document this behaviour and says Quick Tunnels don't support Server-Sent Events. It was measured on 2026-12-06 and may change.
- A response that already has a `Content-Encoding` is left as it is.
- `CLOUDFLARED_SSE=false` turns this off.

## Commands

| Command | Does |
| --- | --- |
| `cloudflared:enable` | Enables the tunnel and, when the server runs, waits until it is open. Takes [`--vite`](#hot-reload-with-vite), [`--allow <EMAIL>`](#limiting-who-can-open-it) and [`--public`](#limiting-who-can-open-it) |
| `cloudflared:status` | Shows whether the tunnel is enabled and where it is open. Exits with 1 unless it is open |
| `cloudflared:share` | Prints the address with a QR code |
| `cloudflared:disable` | Closes the tunnel and keeps it closed |

`cloudflared:enable` replaces the settings of the previous run, so pass `--vite` and `--allow` each time you want them. Only the allowed emails are never dropped silently: the command asks first unless you pass `--public`. It refuses to enable the tunnel until `cloudflared` is installed. The commands exist only in the `local` environment.

## Configuration

Every option is an environment variable with a default, so the package runs without configuration.

| Variable | Default | Meaning |
| --- | --- | --- |
| `CLOUDFLARED_BINARY` | `cloudflared` | The `cloudflared` program, as a name on your `PATH` or a path |
| `CLOUDFLARED_DOMAIN` | `trycloudflare.com` | The domain of Quick Tunnel addresses. The package reads the tunnel's address from `cloudflared` only under this domain; change it only if Cloudflare changes theirs |
| `CLOUDFLARED_PROTOCOL` | `auto` | How `cloudflared` connects to Cloudflare: `auto`, `http2` or `quic`. Try `http2` on networks that block UDP |
| `CLOUDFLARED_RESTART_SECONDS` | `10` | Wait before reopening a tunnel that closed; failed starts back off from it up to 5 minutes |
| `CLOUDFLARED_ENABLE_WAIT_SECONDS` | `45` | How long `cloudflared:enable` waits for the tunnel to open |
| `CLOUDFLARED_DNS_CHECK` | `true` | Wait until the address resolves before announcing it |
| `CLOUDFLARED_DNS_WAIT_SECONDS` | `30` | How long to wait for DNS in total |
| `CLOUDFLARED_TRUST_PROXIES` | `true` | Trust `X-Forwarded-*` from `cloudflared` locally, so links use `https` |
| `CLOUDFLARED_SSE` | `true` | Send Server-Sent Events through the tunnel as flushed gzip, so they stream |

The tunnel points at the address the server listens on, from `SERVER_HOST` and `SERVER_PORT`.

To set an option in code, change the `CloudflaredConfig` section:

```rust
use cloudflared::{CloudflaredConfig, CloudflaredServiceProvider, Protocol};
use laravel::foundation::{Application, ApplicationBuilder};

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_providers(|providers| {
            providers.add(CloudflaredServiceProvider);
        })
        .with_config(|config, _| {
            config.section_mut::<CloudflaredConfig>().protocol = Protocol::Http2;
        })
}
```

## Events

| Event | Field | Dispatched |
| --- | --- | --- |
| `cloudflared::TunnelOpened` | `url: String` | Each time the tunnel opens, once `cloudflared` has connected and the address resolves |
| `cloudflared::TunnelClosed` | `url: String` | After each `TunnelOpened`, when that tunnel closes |

A tunnel closes on `cloudflared:disable`, on a restart with new settings, when the server shuts down, and when `cloudflared` exits on its own. A tunnel that never opened dispatches neither event, and a server that is killed dispatches no `TunnelClosed`.

A listener that fails is logged and doesn't affect the tunnel.

## What the package adds to your application

All of this is added only in the `local` environment.

- A tick that runs every two seconds in the server. It starts, restarts or stops `cloudflared` to match what you enabled.
- A global middleware, ahead of routing. It acts only on requests whose `Host` is the tunnel's address. It sends Vite's requests to Vite when Vite is shared, keeps Server-Sent Events streaming, and warns when the requests in flight approach the limit of a Quick Tunnel. It is a raw `tower` layer instead of a `#[middleware]` function, because Vite's paths have no routes to attach to and the hot-reload socket needs the connection upgrade.
- `127.0.0.1` and `::1` as trusted proxies, so the `X-Forwarded-*` headers from `cloudflared` make links `https`. The package skips this when your application already chose its own trusted proxies with `trust_proxies`, or when `CLOUDFLARED_TRUST_PROXIES` is `false`.
- Files in `storage/framework/cloudflared`: your settings, the tunnel's current status, the lock of the server that runs the tunnel, and the configuration file `cloudflared` runs with.

## Limits of Quick Tunnels

Cloudflare sets [the limits of Quick Tunnels](https://developers.cloudflare.com/tunnel/get-started/quick-tunnels/):

- At most 200 requests in flight at once. The server prints a warning at 160.
- A random address that changes each time the tunnel opens.
- No uptime guarantee, and new tunnels are rate-limited.

For a fixed address or production traffic, use a named Cloudflare Tunnel with your own domain, which this package doesn't manage.

## Troubleshooting

| You see | What to do |
| --- | --- |
| `` `cloudflared` isn't installed `` | Install it, or point `CLOUDFLARED_BINARY` at the program |
| `Couldn't open: ... status 429 ...` | Cloudflare is rate-limiting new tunnels. The server retries with a growing delay, so wait |
| `Cloudflare hasn't published ... in DNS yet` | The tunnel is open, but its address can take up to a minute to appear. Try the link again after that |
| `... doesn't resolve on this machine yet` | Your DNS resolver cached the address as missing. The entry expires in a minute or two, and other devices can open the link in the meantime. To skip the wait, run the flush command the message shows |
| `Vite isn't shared, so tunnel pages can't load their scripts` | Run `cloudflared:enable --vite` |
| `Another server of this application already runs the tunnel` | Stop the other server, or use the address it printed |
| The tunnel never connects on your network | Set `CLOUDFLARED_PROTOCOL=http2`; some networks block QUIC |
| Links through the tunnel use `http` | Keep `CLOUDFLARED_TRUST_PROXIES` on, or add `127.0.0.1` to the trusted proxies you chose |
| `cloudflared:enable` isn't a known command | The commands exist only in the `local` environment. Set `APP_ENV=local` |
| `The saved settings can't be read` | The settings file is damaged, so the tunnel stays closed. Run `cloudflared:enable` again |

## Security

A tunnel makes your development machine reachable from the internet.

- Anyone who has the address can open your application, with your local data and debug pages. Use `--allow` when you send the address to someone, and disable the tunnel when you're done.
- Sharing Vite exposes more than frontend source. See [Hot reload with Vite](#hot-reload-with-vite).
- Proxy headers are trusted only from the loopback addresses, and only in the `local` environment.
- The tunnel never opens outside the `local` environment.

## Testing your application

Tests never open the tunnel, because its tick runs only in the server.

To test your listener, dispatch the event:

```rust,ignore
use cloudflared::TunnelOpened;
use laravel::testing::prelude::*;

#[laravel::test]
async fn the_webhook_follows_the_tunnel(app: Application) {
    let requests = laravel::http::client::fake();

    TunnelOpened { url: "https://brave-otter-lemon.trycloudflare.com".to_owned() }
        .dispatch()
        .await
        .expect("the listeners run");

    requests.assert_sent(|request| {
        request.data()["url"] == "https://brave-otter-lemon.trycloudflare.com/webhooks/payments"
    });
}
```

To run the tunnel's own tick in a test, call `app.tick(cloudflared::TICK)`. The tick is registered only in the `local` environment, so build that test's application with `APP_ENV=local`.

## Changelog

See [CHANGELOG.md](./CHANGELOG.md).

## Security vulnerabilities

Please report a security issue privately through the Security tab of the [repository](https://github.com/dzmitry-vasileuski/laravel-cloudflared-rust) instead of opening a public issue.

## License

MIT. See [LICENSE](./LICENSE).
