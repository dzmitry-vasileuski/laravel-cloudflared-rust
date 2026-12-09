use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use laravel::process::{Process, RunningProcess};
use laravel::stream::StreamExt;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::announce::{self, Progress};
use crate::config::{CloudflaredConfig, Protocol};
use crate::dns;
use crate::output::{Event, Lines, parse};
use crate::status::{Ownership, Phase, Report, Status, open_notes};
use crate::store::Store;
use crate::switch::{Saved, Switch, UNREADABLE};
use crate::{TunnelClosed, TunnelOpened};

const DOWNLOADS: &str =
    "https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/downloads/";
const INSTALL: &str = if cfg!(target_os = "macos") {
    "install it with `brew install cloudflared`"
} else if cfg!(windows) {
    "install it with `winget install --id Cloudflare.cloudflared`"
} else {
    "install it with your package manager"
};
const MAX_BACKOFF: Duration = Duration::from_secs(300);
const TICKS_BEFORE_YIELDING: u32 = 2;
const START_TOLERANCE: Duration = Duration::from_secs(2);
const OWN_CONFIG: &str = "cloudflared.yml";
const OWN_CONFIG_CONTENTS: &str = "no-autoupdate: true\n";
const CLOSED_UNEXPECTEDLY: &str = "`cloudflared` closed unexpectedly";
const NEVER_OPENED: &str = "`cloudflared` exited before the tunnel opened";

pub(crate) const NAME: &str = "Cloudflare Quick Tunnel";
pub(crate) const OPENS_WITH_THE_SERVER: &str = "It opens when you run `laravel dev` or `laravel serve`.";

fn how_to_install() -> String {
    format!("{INSTALL}, or download it from {DOWNLOADS}")
}

pub(crate) fn missing() -> String {
    format!("`cloudflared` isn't installed; {}", how_to_install())
}

pub(crate) async fn is_installed(binary: &str) -> bool {
    laravel::process::run([binary, "--version"]).await.is_ok()
}

pub(crate) fn open_at(url: &str) -> String {
    format!("Open at {url}")
}

fn backoff(restart: Duration, failures: u32) -> Duration {
    let restart = restart.max(Duration::from_secs(1));
    restart
        .saturating_mul(1 << failures.saturating_sub(1).min(16))
        .min(MAX_BACKOFF)
}

fn after(delay: Duration) -> String {
    match delay.as_secs() {
        0 => "now".to_owned(),
        1 => "in 1 second".to_owned(),
        seconds => format!("in {seconds} seconds"),
    }
}

#[derive(Debug)]
struct Run {
    stop: Arc<Notify>,
    watch: JoinHandle<()>,
    announcing: Option<JoinHandle<()>>,
    progress: Progress,
}

impl Run {
    fn quiet(&self) {
        if let Some(announcing) = &self.announcing {
            announcing.abort();
        }
        self.progress.finish();
    }
}

#[derive(Debug, Default)]
struct State {
    phase: Phase,
    generation: u64,
    allowed: Vec<String>,
    failures: u32,
    retry_at: Option<Instant>,
    cloudflared: Option<u32>,
    run: Option<Run>,
    stopping: Vec<JoinHandle<()>>,
}

#[derive(Debug)]
struct Shared {
    state: Mutex<State>,
    status: Status,
    ownership: Mutex<Option<Ownership>>,
}

impl Shared {
    fn ownership(&self) -> MutexGuard<'_, Option<Ownership>> {
        self.ownership.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, state: &State) {
        self.status.publish(&Report {
            cloudflared: state.cloudflared,
            allowed: state.allowed.clone(),
            phase: state.phase.clone(),
        });
    }

    fn during(&self, generation: u64, change: impl FnOnce(&mut State)) -> bool {
        let mut state = self.lock();
        if state.generation != generation {
            return false;
        }
        change(&mut state);
        self.publish(&state);
        true
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PublicUrl(Arc<Shared>);

impl PublicUrl {
    pub(crate) fn get(&self) -> Option<Arc<str>> {
        self.0.lock().phase.url().cloned()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Local(Arc<Shared>);

impl Local {
    pub(crate) fn owns(&self) -> bool {
        self.0.ownership().is_some()
    }

    pub(crate) fn open_url(&self) -> Option<Arc<str>> {
        self.0.lock().phase.open_url().cloned()
    }

    pub(crate) fn is_running(&self) -> bool {
        self.0.lock().run.is_some()
    }
}

#[derive(Debug)]
pub(crate) struct Supervisor {
    config: CloudflaredConfig,
    origin: String,
    grace_period: Duration,
    switch: Switch,
    store: Store,
    shared: Arc<Shared>,
    ticks_without_ownership: AtomicU32,
    warned_of_unreadable_settings: AtomicBool,
}

impl Supervisor {
    pub(crate) fn new(
        config: CloudflaredConfig,
        origin: String,
        grace_period: Duration,
        switch: Switch,
        store: Store,
    ) -> Self {
        let shared = Shared {
            state: Mutex::default(),
            status: Status::new(store.clone()),
            ownership: Mutex::default(),
        };
        Self {
            config,
            origin,
            grace_period,
            switch,
            store,
            shared: Arc::new(shared),
            ticks_without_ownership: AtomicU32::new(0),
            warned_of_unreadable_settings: AtomicBool::new(false),
        }
    }

    pub(crate) fn public_url(&self) -> PublicUrl {
        PublicUrl(Arc::clone(&self.shared))
    }

    pub(crate) fn local(&self) -> Local {
        Local(Arc::clone(&self.shared))
    }

    pub(crate) async fn sync(&self) -> laravel::Result<()> {
        let saved = self.switch.saved();
        if !self.owns(saved != Saved::Disabled).await? {
            return Ok(());
        }
        let unreadable = saved == Saved::Unreadable;
        if unreadable && !self.warned_of_unreadable_settings.swap(true, Ordering::AcqRel) {
            announce::warn(NAME, UNREADABLE);
        } else if !unreadable {
            self.warned_of_unreadable_settings.store(false, Ordering::Release);
        }
        let Saved::Enabled(settings) = saved else {
            self.stop().await;
            return Ok(());
        };

        let restarts = {
            let state = self.shared.lock();
            state.run.is_some() && state.allowed != settings.allowed
        };
        if restarts {
            self.close().await;
            announce::info(NAME, "Restarting with new settings...");
        }
        self.ensure_running(settings.allowed)
    }

    pub(crate) async fn shut_down(&self) {
        if self.shared.ownership().is_none() {
            return;
        }
        self.close().await;
        let stopping = std::mem::take(&mut self.shared.lock().stopping);
        for watch in stopping {
            let _ = watch.await;
        }
        if self.shared.ownership().take().is_some() {
            self.shared.status.forget();
        }
    }

    async fn owns(&self, enabled: bool) -> laravel::Result<bool> {
        let (owns, leftover) = self.take_ownership()?;
        if let Some(leftover) = leftover {
            reap(leftover).await;
        }

        if owns || !enabled {
            self.ticks_without_ownership.store(0, Ordering::Release);
        } else if self.ticks_without_ownership.fetch_add(1, Ordering::AcqRel) + 1 == TICKS_BEFORE_YIELDING {
            announce::warn(
                NAME,
                "Another server of this application already runs the tunnel, so this one doesn't open it.",
            );
        }
        Ok(owns)
    }

    fn take_ownership(&self) -> laravel::Result<(bool, Option<Leftover>)> {
        let mut ownership = self.shared.ownership();
        if ownership.is_some() {
            return Ok((true, None));
        }
        *ownership = self.shared.status.own().map_err(|error| {
            laravel::Error::from(error).context("couldn't lock the tunnel's state in `storage/framework/cloudflared`")
        })?;
        if ownership.is_none() {
            return Ok((false, None));
        }
        let leftover = self.shared.status.last().and_then(|report| {
            Some(Leftover {
                process: report.cloudflared?,
                recorded: self.shared.status.recorded()?,
            })
        });
        self.shared.publish(&self.shared.lock());
        Ok((true, leftover))
    }

    async fn stop(&self) {
        if self.close().await {
            announce::info(NAME, "Closed.");
        }
    }

    async fn close(&self) -> bool {
        let (closed, announced) = self.halt();
        if let Some(url) = announced {
            tell_closed(&url).await;
        }
        closed
    }

    fn halt(&self) -> (bool, Option<Arc<str>>) {
        let mut state = self.shared.lock();
        state.generation += 1;
        let announced = state.phase.open_url().cloned();
        state.phase = Phase::Idle;
        state.failures = 0;
        state.retry_at = None;
        state.cloudflared = None;
        let run = state.run.take();
        if let Some(run) = &run {
            run.quiet();
            run.stop.notify_one();
        }
        state.stopping.retain(|watch| !watch.is_finished());
        let closed = run.is_some();
        state.stopping.extend(run.map(|run| run.watch));
        self.shared.publish(&state);
        (closed, announced)
    }

    fn ensure_running(&self, allowed: Vec<String>) -> laravel::Result<()> {
        {
            let state = self.shared.lock();
            let waits = state.retry_at.is_some_and(|retry_at| Instant::now() < retry_at);
            if state.run.is_some() || waits {
                return Ok(());
            }
        }

        let process = self.start(&allowed).inspect_err(|error| self.failed_to_start(error))?;
        tracing::debug!(origin = %self.origin, "starting cloudflared");

        let mut state = self.shared.lock();
        state.generation += 1;
        state.phase = Phase::Starting;
        state.allowed = allowed;
        state.retry_at = None;
        state.cloudflared = process.id();
        let progress = Progress::start(NAME, "Opening...");
        let stop = Arc::new(Notify::new());
        let watch = Watch {
            shared: Arc::clone(&self.shared),
            switch: self.switch.clone(),
            generation: state.generation,
            stop: Arc::clone(&stop),
            progress: progress.clone(),
            domain: self.config.domain.clone(),
            dns_check: self.config.dns_check.then_some(*self.config.dns_wait),
            restart: *self.config.restart,
            grace_period: self.grace_period,
        };
        state.run = Some(Run {
            stop,
            watch: laravel::task::spawn(watch.run(process)),
            announcing: None,
            progress,
        });
        self.shared.publish(&state);
        Ok(())
    }

    fn start(&self, allowed: &[String]) -> laravel::Result<RunningProcess> {
        let cant_start = || format!("couldn't start `cloudflared`; {}", how_to_install());
        self.store
            .write_text(OWN_CONFIG, OWN_CONFIG_CONTENTS)
            .map_err(|error| laravel::Error::from(error).context(cant_start()))?;
        Process::new(self.command_for(allowed))
            .forever()
            .start()
            .map_err(|error| error.context(cant_start()))
    }

    fn failed_to_start(&self, error: &laravel::Error) {
        let mut state = self.shared.lock();
        state.failures += 1;
        state.retry_at = Some(Instant::now() + backoff(*self.config.restart, state.failures));
        state.phase = Phase::Failed {
            error: error.to_string(),
        };
        self.shared.publish(&state);
    }

    fn command_for(&self, allowed: &[String]) -> Vec<String> {
        let mut command = vec![
            self.config.binary.clone(),
            "tunnel".into(),
            "--config".into(),
            self.store.path(OWN_CONFIG).display().to_string(),
            "--no-autoupdate".into(),
            "--output".into(),
            "json".into(),
            "--grace-period".into(),
            format!("{}s", self.grace_period.as_secs()),
        ];
        if self.config.protocol != Protocol::Auto {
            command.extend(["--protocol".into(), self.config.protocol.to_string()]);
        }
        if !allowed.is_empty() {
            command.extend(["--allowed-mail".into(), allowed.join(",")]);
        }
        command.extend(["--url".into(), self.origin.clone()]);
        command
    }
}

#[derive(Debug, Clone, Copy)]
struct Leftover {
    process: u32,
    recorded: SystemTime,
}

async fn reap(leftover: Leftover) {
    let process = leftover.process;
    if is_cloudflared(process).await && started_by(leftover.recorded, process).await {
        tracing::debug!(process, "stopping a cloudflared that an earlier server left running");
        terminate(process).await;
    }
}

#[cfg(not(windows))]
async fn started_by(recorded: SystemTime, process: u32) -> bool {
    let Ok(result) = laravel::process::run(["ps", "-p", &process.to_string(), "-o", "etime="]).await else {
        return false;
    };
    elapsed(&result.output()).is_some_and(|running| {
        SystemTime::now()
            .checked_sub(running)
            .is_some_and(|started| started <= recorded + START_TOLERANCE)
    })
}

#[cfg(windows)]
async fn started_by(_: SystemTime, _: u32) -> bool {
    true
}

#[cfg_attr(windows, allow(dead_code))]
fn elapsed(etime: &str) -> Option<Duration> {
    let etime = etime.trim();
    let (days, clock) = match etime.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, etime),
    };
    let mut seconds = 0u64;
    let mut parts = 0;
    for part in clock.split(':') {
        seconds = seconds.checked_mul(60)?.checked_add(part.parse().ok()?)?;
        parts += 1;
    }
    (2..=3)
        .contains(&parts)
        .then(|| Duration::from_secs(days * 86_400 + seconds))
}

#[cfg(not(windows))]
async fn is_cloudflared(process: u32) -> bool {
    laravel::process::run(["ps", "-p", &process.to_string(), "-o", "comm="])
        .await
        .is_ok_and(|result| result.output().trim().ends_with("cloudflared"))
}

#[cfg(windows)]
async fn is_cloudflared(process: u32) -> bool {
    laravel::process::run(["tasklist", "/FI", &format!("PID eq {process}"), "/FO", "CSV", "/NH"])
        .await
        .is_ok_and(|result| result.output().to_ascii_lowercase().contains("cloudflared"))
}

#[cfg(not(windows))]
async fn terminate(process: u32) {
    let _ = laravel::process::run(["kill", &process.to_string()]).await;
}

#[cfg(windows)]
async fn terminate(process: u32) {
    let _ = laravel::process::run(["taskkill", "/PID", &process.to_string(), "/F"]).await;
}

async fn tell_closed(url: &str) {
    let closed = TunnelClosed { url: url.to_owned() };
    if let Err(error) = closed.dispatch().await {
        tracing::error!(%error, "a TunnelClosed listener failed");
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.shared.ownership().take();
        let mut state = self.shared.lock();
        state.generation += 1;
        if let Some(run) = state.run.take() {
            run.quiet();
            run.watch.abort();
        }
        for watch in state.stopping.drain(..) {
            watch.abort();
        }
    }
}

#[derive(Debug, Default)]
struct Seen {
    url: Option<String>,
    connected: bool,
    opened: bool,
    failure: Option<String>,
}

struct Watch {
    shared: Arc<Shared>,
    switch: Switch,
    generation: u64,
    stop: Arc<Notify>,
    progress: Progress,
    domain: String,
    dns_check: Option<Duration>,
    restart: Duration,
    grace_period: Duration,
}

impl Watch {
    async fn run(self, mut process: RunningProcess) {
        let mut chunks = process.chunks();
        let mut lines = Lines::default();
        let mut seen = Seen::default();
        loop {
            tokio::select! {
                () = self.stop.notified() => {
                    drop(chunks);
                    if let Err(error) = process.stop(self.grace_period).await {
                        tracing::debug!(%error, "cloudflared didn't stop cleanly");
                    }
                    return;
                }
                chunk = chunks.next() => {
                    let Some(output) = chunk else {
                        break;
                    };
                    for line in lines.push(&output) {
                        self.read(&line, &mut seen);
                    }
                }
            }
        }
        for line in lines.finish() {
            self.read(&line, &mut seen);
        }

        let status = process.wait().await.map(|result| result.exit_code());
        tracing::debug!(?status, "cloudflared exited");
        if let Some(url) = self.exited(seen) {
            tell_closed(&url).await;
        }
    }

    fn read(&self, line: &str, seen: &mut Seen) {
        match parse(line, &self.domain) {
            Some(Event::Url(url)) => seen.url = Some(url),
            Some(Event::Connected) => seen.connected = true,
            Some(Event::Failed(message)) => {
                tracing::debug!(%message, "cloudflared failed");
                if seen.url.is_none() {
                    self.shared.during(self.generation, |state| {
                        state.phase = Phase::Failed { error: message.clone() };
                    });
                }
                seen.failure = Some(message);
            }
            None => tracing::debug!(line, "cloudflared"),
        }

        if let (false, true, Some(url)) = (seen.opened, seen.connected, &seen.url) {
            seen.opened = true;
            self.opened(Arc::from(url.as_str()));
        }
    }

    fn opened(&self, url: Arc<str>) {
        let mut state = self.shared.lock();
        if state.generation != self.generation {
            return;
        }
        state.phase = Phase::Resolving { url: Arc::clone(&url) };
        let announce = Announce {
            shared: Arc::clone(&self.shared),
            switch: self.switch.clone(),
            generation: self.generation,
            progress: self.progress.clone(),
            domain: self.domain.clone(),
            dns_check: self.dns_check,
        };
        let announcing = laravel::task::spawn(announce.run(url));
        if let Some(run) = state.run.as_mut() {
            run.announcing = Some(announcing);
        }
        self.shared.publish(&state);
    }

    fn exited(&self, seen: Seen) -> Option<Arc<str>> {
        let mut state = self.shared.lock();
        if state.generation != self.generation {
            return None;
        }
        if let Some(run) = state.run.take() {
            run.quiet();
        }
        state.cloudflared = None;
        let delay = if seen.opened {
            state.failures = 0;
            self.restart
        } else {
            state.failures += 1;
            backoff(self.restart, state.failures)
        };
        state.retry_at = Some(Instant::now() + delay);

        let (error, notice) = match (seen.opened, seen.failure) {
            (true, _) => (
                CLOSED_UNEXPECTEDLY.to_owned(),
                format!("Closed unexpectedly. Reopening {}.", after(delay)),
            ),
            (false, Some(failure)) => {
                let notice = format!("Couldn't open: {failure}. Trying again {}.", after(delay));
                (failure, notice)
            }
            (false, None) => (
                NEVER_OPENED.to_owned(),
                format!("{NEVER_OPENED}. Trying again {}.", after(delay)),
            ),
        };
        let announced = state.phase.open_url().cloned();
        state.phase = Phase::Failed { error };
        self.shared.publish(&state);
        drop(state);
        announce::warn(NAME, notice);
        announced
    }
}

struct Announce {
    shared: Arc<Shared>,
    switch: Switch,
    generation: u64,
    progress: Progress,
    domain: String,
    dns_check: Option<Duration>,
}

impl Announce {
    async fn run(self, url: Arc<str>) {
        let host = dns::host(&url);
        let lag = match self.dns_check {
            Some(patience) => {
                dns::wait(host, &self.domain, patience, || {
                    self.progress.advance(dns::resolving(host));
                })
                .await
            }
            None => None,
        };

        let still_open = self.shared.during(self.generation, |state| {
            state.phase = Phase::Open {
                url: Arc::clone(&url),
                lag,
            };
        });
        if !still_open {
            return;
        }

        self.progress.finish();
        announce::info(NAME, open_at(&url));
        for note in open_notes(&url, lag, self.switch.shares_vite()) {
            if note.warns {
                announce::warn(NAME, note.text);
            } else {
                announce::info(NAME, note.text);
            }
        }
        let opened = TunnelOpened { url: url.to_string() };
        if let Err(error) = opened.dispatch().await {
            tracing::error!(%error, "a TunnelOpened listener failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_starts_back_off_exponentially_up_to_five_minutes() {
        let delays: Vec<u64> = (1..=8)
            .map(|failures| backoff(Duration::from_secs(10), failures).as_secs())
            .collect();

        assert_eq!(delays, [10, 20, 40, 80, 160, 300, 300, 300]);
    }

    fn server(store: &Store) -> Supervisor {
        let config = CloudflaredConfig {
            binary: "cloudflared".to_owned(),
            domain: "trycloudflare.com".to_owned(),
            restart: Duration::from_secs(10).into(),
            enable_wait: Duration::ZERO.into(),
            protocol: Protocol::Auto,
            dns_check: false,
            dns_wait: Duration::ZERO.into(),
            trust_proxies: true,
            sse: true,
        };
        Supervisor::new(
            config,
            "http://127.0.0.1:8000".to_owned(),
            Duration::ZERO,
            Switch::new(store.clone()),
            store.clone(),
        )
    }

    fn state(name: &str) -> Store {
        let directory = std::env::temp_dir().join(format!("laravel-cloudflared-tunnel-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        Store::new(directory)
    }

    #[tokio::test]
    async fn the_first_server_owns_the_tunnel_until_it_stops() {
        let store = state("owner");
        let (first, second) = (server(&store), server(&store));

        first.sync().await.expect("the first server");
        second.sync().await.expect("the second server");
        assert!(first.local().owns());
        assert!(!second.local().owns());
        assert!(first.shared.status.live().is_some());

        first.shut_down().await;
        assert!(first.shared.status.live().is_none());
        second.sync().await.expect("the second server");
        assert!(second.local().owns());
    }

    #[tokio::test]
    async fn a_second_server_reports_the_first_only_while_the_tunnel_is_enabled() {
        let store = state("second");
        let (first, second) = (server(&store), server(&store));
        first.sync().await.expect("the first server");

        second.sync().await.expect("the second server");
        second.sync().await.expect("the second server");
        assert_eq!(second.ticks_without_ownership.load(Ordering::Acquire), 0);

        second
            .switch
            .enable(&crate::switch::Settings::default())
            .expect("saved settings");
        second.sync().await.expect("the second server");
        second.sync().await.expect("the second server");
        assert_eq!(
            second.ticks_without_ownership.load(Ordering::Acquire),
            TICKS_BEFORE_YIELDING
        );
        assert!(!second.local().is_running());
    }

    #[test]
    fn the_time_a_process_has_run_is_read_from_ps() {
        assert_eq!(elapsed("   00:07\n"), Some(Duration::from_secs(7)));
        assert_eq!(elapsed("01:02:03"), Some(Duration::from_secs(3723)));
        assert_eq!(elapsed("2-00:00:01"), Some(Duration::from_secs(172_801)));
        assert_eq!(elapsed(""), None);
        assert_eq!(elapsed("7"), None);
    }

    #[test]
    fn delays_read_naturally() {
        assert_eq!(after(Duration::ZERO), "now");
        assert_eq!(after(Duration::from_secs(1)), "in 1 second");
        assert_eq!(after(Duration::from_secs(10)), "in 10 seconds");
    }
}
