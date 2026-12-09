use std::time::{Duration, Instant};

use laravel::console::{Console, command};
use laravel::container::Inject;

use crate::allowlist;
use crate::config::CloudflaredConfig;
use crate::dns::{self, DnsLag};
use crate::status::{Phase, open_notes};
use crate::supervisor::{NAME, OPENS_WITH_THE_SERVER, is_installed, missing};
use crate::switch::{Saved, Settings, UNREADABLE};
use crate::tunnel::Tunnel;
use crate::vite::{UNSHARED_VITE, Vite};

const VITE_RISKS_URL: &str = "https://developers.cloudflare.com/workers/local-development/local-dev-tunnels/";
const OPEN_TO_ANYONE: &str = "Remove the allowed emails and open the tunnel to anyone with the link?";
const POLL: Duration = Duration::from_millis(200);
const OPEN: u8 = 0;
const NOT_OPEN: u8 = 1;

/// Open the application through a Cloudflare Quick Tunnel while the server runs.
#[command("cloudflared:enable")]
pub async fn enable(
    /// Share Vite's dev server through the tunnel for hot reload, after confirming.
    #[arg(long)]
    vite: bool,
    /// Let only these emails open the tunnel after signing in with a one-time PIN.
    /// Repeat it or separate emails with commas; `*@example.com` allows a whole domain.
    #[arg(long = "allow", value_name = "EMAIL")]
    allow: Vec<String>,
    /// Open the tunnel to anyone with the link, removing the allowed emails of an earlier run without asking.
    #[arg(long)]
    public: bool,
    console: &mut Console,
    tunnel: Inject<Tunnel>,
    vite_server: Inject<Vite>,
) -> laravel::Result<()> {
    let mut allowed = allowlist::parse(&allow)?;
    if public && !allowed.is_empty() {
        return Err(laravel::Error::msg(
            "`--public` and `--allow` can't be used together; pass only one of them",
        ));
    }
    if !is_installed(&tunnel.config().binary).await {
        return Err(laravel::Error::msg(missing()));
    }

    let previous = tunnel
        .switch()
        .settings()
        .map(|previous| previous.allowed)
        .unwrap_or_default();
    let becomes_public = allowed.is_empty() && !previous.is_empty();
    if becomes_public && !public && !confirm_opening_to_anyone(console, &previous).await? {
        allowed = previous;
    }

    let settings = Settings {
        vite: vite && confirm_sharing_vite(console, allowed.is_empty()).await?,
        allowed,
    };
    tunnel.switch().enable(&settings)?;
    if becomes_public && settings.allowed.is_empty() {
        console.warn("The list of allowed emails was removed, so anyone with the link can open the tunnel.");
    } else if becomes_public {
        console.info("The list of allowed emails was kept.");
    }

    if tunnel.status().live().is_some() {
        wait_until_open(console, &tunnel, &settings).await?;
    } else {
        console.success(format!("{NAME} enabled."));
        console.info(OPENS_WITH_THE_SERVER);
    }
    caveats(console, &settings, tunnel.config(), &vite_server);
    Ok(())
}

async fn wait_until_open(console: &mut Console, tunnel: &Tunnel, settings: &Settings) -> laravel::Result<()> {
    let deadline = Instant::now() + *tunnel.config().enable_wait;
    let mut spinner = console.spinner(format!("Opening the {NAME}..."))?;
    spinner.hint("Waiting for the server to start cloudflared.");

    loop {
        let phase = tunnel
            .status()
            .live()
            .filter(|report| report.allowed == settings.allowed)
            .map(|report| report.phase);
        match phase {
            Some(Phase::Open { url, lag }) => {
                spinner.finish(format!("{NAME} enabled."))?;
                report_open(console, &url, lag, settings.vite);
                return Ok(());
            }
            Some(Phase::Failed { error }) => {
                spinner.fail(format!("{NAME} enabled, but Cloudflare couldn't open it."))?;
                console.warn(format!("{error}. The server keeps trying."));
                return Ok(());
            }
            Some(Phase::Resolving { url }) => {
                spinner.hint(dns::resolving(dns::host(&url)));
            }
            Some(Phase::Starting) => {
                spinner.hint("Cloudflare is assigning an address. This usually takes a few seconds.");
            }
            Some(Phase::Idle) | None => {}
        }
        if Instant::now() >= deadline {
            spinner.cancel(format!(
                "{NAME} enabled and still opening. Check it with `cloudflared:status`."
            ))?;
            return Ok(());
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Close the application's Cloudflare Quick Tunnel.
#[command("cloudflared:disable")]
pub async fn disable(console: &mut Console, tunnel: Inject<Tunnel>) -> laravel::Result<()> {
    tunnel.switch().disable()?;
    console.success(format!("{NAME} disabled."));
    Ok(())
}

/// Show whether the Cloudflare Quick Tunnel is enabled and where it's open.
/// Exits with 0 and prints the address when the tunnel is open, and with 1 otherwise.
#[command("cloudflared:status")]
pub async fn status(console: &mut Console, tunnel: Inject<Tunnel>, vite_server: Inject<Vite>) -> laravel::Result<u8> {
    if !is_installed(&tunnel.config().binary).await {
        console.warn(missing());
    }
    let settings = match tunnel.switch().saved() {
        Saved::Enabled(settings) => settings,
        Saved::Disabled => {
            console.info(format!("{NAME} disabled. Run `cloudflared:enable` to open it."));
            return Ok(NOT_OPEN);
        }
        Saved::Unreadable => {
            console.warn(UNREADABLE);
            return Ok(NOT_OPEN);
        }
    };

    let exit_code = match tunnel.status().live().map(|report| report.phase) {
        Some(Phase::Open { url, lag }) => {
            console.info(format!("{NAME} enabled."));
            report_open(console, &url, lag, settings.vite);
            OPEN
        }
        Some(Phase::Resolving { url }) => {
            console.info(format!(
                "{NAME} enabled and opening. {}",
                dns::resolving(dns::host(&url))
            ));
            NOT_OPEN
        }
        Some(Phase::Failed { error }) => {
            console.warn(format!("{NAME} enabled, but Cloudflare couldn't open it: {error}."));
            NOT_OPEN
        }
        Some(Phase::Starting | Phase::Idle) => {
            console.info(format!("{NAME} enabled and opening."));
            NOT_OPEN
        }
        None => {
            console.info(format!("{NAME} enabled. {OPENS_WITH_THE_SERVER}"));
            NOT_OPEN
        }
    };

    caveats(console, &settings, tunnel.config(), &vite_server);
    Ok(exit_code)
}

/// Print the tunnel's address with a QR code, to share it or open it on a phone.
#[command("cloudflared:share")]
pub async fn share(console: &mut Console, tunnel: Inject<Tunnel>) -> laravel::Result<()> {
    let settings = tunnel.switch().settings();
    let open = tunnel
        .status()
        .live()
        .and_then(|report| report.phase.open_url().cloned());
    let (Some(settings), Some(url)) = (settings, open) else {
        return Err(laravel::Error::msg(
            "the tunnel isn't open; run `cloudflared:enable` and keep the server running",
        ));
    };

    console.line(crate::qr::render(&url)?);
    console.line(&*url);
    report_allowed(console, &settings);
    Ok(())
}

async fn confirm_sharing_vite(console: &mut Console, public: bool) -> laravel::Result<bool> {
    console.warn(format!(
        "Sharing Vite lets anyone with the link read every file Vite serves from your project.\nThat can include backend code, logs and local database files, not only frontend source.\nLearn more: {VITE_RISKS_URL}"
    ));
    if public {
        console.info("Pass `--allow` with your emails to limit who can open the link.");
    }
    console.new_line();
    Ok(console
        .confirm("Share Vite's dev server through the tunnel for hot reload?")
        .default(false)
        .await?)
}

async fn confirm_opening_to_anyone(console: &mut Console, allowed: &[String]) -> laravel::Result<bool> {
    console.warn(format!(
        "Without `--allow`, the tunnel opens to anyone with the link instead of {}.\nPass `--public` to skip this question.",
        quoted(allowed)
    ));
    console.new_line();
    Ok(console.confirm(OPEN_TO_ANYONE).default(false).await?)
}

fn report_open(console: &mut Console, url: &str, lag: Option<DnsLag>, shares_vite: bool) {
    console.line(url);
    for note in open_notes(url, lag, shares_vite) {
        if note.warns {
            console.warn(note.text);
        } else {
            console.info(note.text);
        }
    }
}

fn quoted(allowed: &[String]) -> String {
    let allowed: Vec<String> = allowed.iter().map(|email| format!("`{email}`")).collect();
    allowed.join(", ")
}

fn report_allowed(console: &mut Console, settings: &Settings) {
    if !settings.allowed.is_empty() {
        console.info(format!(
            "Only {} can open it, after a one-time PIN.",
            quoted(&settings.allowed)
        ));
    }
}

fn caveats(console: &mut Console, settings: &Settings, config: &CloudflaredConfig, vite: &Vite) {
    if !settings.allowed.is_empty() {
        report_allowed(console, settings);
        console.warn("Visitors sign in through a browser, so webhooks and API clients can't get through.");
    }
    if vite.is_running_unshared_now() {
        console.warn(UNSHARED_VITE);
    }
    if !config.trust_proxies {
        console.warn("`CLOUDFLARED_TRUST_PROXIES` is off, so links through the tunnel may use `http`.");
    }
}
