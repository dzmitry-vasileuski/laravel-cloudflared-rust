use std::fs::{File, TryLockError};
use std::io;
use std::sync::Arc;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::dns::{self, DnsLag};
use crate::store::Store;
use crate::vite::VITE_SHARED;

const FILE: &str = "status";
const LOCK: &str = "lock";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub(crate) enum Phase {
    #[default]
    Idle,
    Starting,
    Resolving {
        url: Arc<str>,
    },
    Open {
        url: Arc<str>,
        lag: Option<DnsLag>,
    },
    Failed {
        error: String,
    },
}

impl Phase {
    pub(crate) fn url(&self) -> Option<&Arc<str>> {
        match self {
            Self::Resolving { url } | Self::Open { url, .. } => Some(url),
            Self::Idle | Self::Starting | Self::Failed { .. } => None,
        }
    }

    pub(crate) fn open_url(&self) -> Option<&Arc<str>> {
        match self {
            Self::Open { url, .. } => Some(url),
            Self::Idle | Self::Starting | Self::Resolving { .. } | Self::Failed { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Note {
    pub(crate) warns: bool,
    pub(crate) text: String,
}

pub(crate) fn open_notes(url: &str, lag: Option<DnsLag>, shares_vite: bool) -> Vec<Note> {
    let lag = lag.map(|lag| Note {
        warns: !lag.passes_by_itself(),
        text: lag.caveat(dns::host(url)),
    });
    let vite = shares_vite.then(|| Note {
        warns: false,
        text: VITE_SHARED.to_owned(),
    });
    lag.into_iter().chain(vite).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Report {
    pub(crate) cloudflared: Option<u32>,
    pub(crate) allowed: Vec<String>,
    #[serde(flatten)]
    pub(crate) phase: Phase,
}

#[derive(Debug)]
pub(crate) struct Ownership {
    _lock: File,
}

#[derive(Debug, Clone)]
pub(crate) struct Status {
    store: Store,
}

impl Status {
    pub(crate) fn new(store: Store) -> Self {
        Self { store }
    }

    pub(crate) fn own(&self) -> io::Result<Option<Ownership>> {
        let lock = self.store.open_or_create(LOCK)?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Ownership { _lock: lock })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    fn is_owned(&self) -> bool {
        self.store
            .open(LOCK)
            .is_ok_and(|lock| matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock)))
    }

    pub(crate) fn last(&self) -> Option<Report> {
        self.store.read(FILE)
    }

    pub(crate) fn recorded(&self) -> Option<SystemTime> {
        self.store.modified(FILE)
    }

    pub(crate) fn live(&self) -> Option<Report> {
        self.is_owned().then(|| self.last()).flatten()
    }

    pub(crate) fn forget(&self) {
        if let Err(error) = self.store.remove(FILE) {
            tracing::warn!(%error, "couldn't clear the tunnel's status");
        }
    }

    pub(crate) fn publish(&self, report: &Report) {
        if let Err(error) = self.store.write(FILE, report) {
            tracing::warn!(%error, "couldn't record the tunnel's status");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Report {
        Report {
            cloudflared: Some(42),
            allowed: Vec::new(),
            phase: Phase::Open {
                url: "https://a.trycloudflare.com".into(),
                lag: None,
            },
        }
    }

    fn status(name: &str) -> Status {
        let directory = std::env::temp_dir().join(format!("laravel-cloudflared-status-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        Status::new(Store::new(directory))
    }

    #[test]
    fn a_report_is_live_only_while_a_server_owns_the_tunnel() {
        let status = status("live");
        status.publish(&report());
        assert_eq!(status.live(), None);

        let ownership = status.own().expect("a lock").expect("the first server owns the tunnel");
        assert_eq!(status.live(), Some(report()));

        drop(ownership);
        assert_eq!(status.live(), None);
    }

    #[test]
    fn only_one_server_owns_the_tunnel_at_a_time() {
        let status = status("owned");
        let first = status.own().expect("a lock");
        assert!(first.is_some());
        assert!(status.own().expect("a lock").is_none());

        drop(first);
        assert!(status.own().expect("a lock").is_some());
    }

    #[test]
    fn a_report_survives_being_written_and_read() {
        let written = report();
        let text = serde_json::to_string(&written).expect("a report");

        assert!(text.contains(r#""phase":"open""#), "{text}");
        assert_eq!(serde_json::from_str::<Report>(&text).ok(), Some(written));
    }

    #[test]
    fn an_open_tunnel_is_described_by_its_dns_lag_and_shared_vite() {
        let url = "https://a.trycloudflare.com";

        assert_eq!(open_notes(url, None, false), []);
        let notes = open_notes(url, Some(DnsLag::Unpublished), true);
        assert_eq!(notes.iter().map(|note| note.warns).collect::<Vec<_>>(), [true, false]);
        assert!(notes[0].text.contains("`a.trycloudflare.com`"), "{}", notes[0].text);
        assert_eq!(notes[1].text, VITE_SHARED);
        assert!(!open_notes(url, Some(DnsLag::Stale), false)[0].warns);
    }

    #[test]
    fn only_an_open_tunnel_has_an_address_to_share() {
        let resolving = Phase::Resolving {
            url: "https://a.trycloudflare.com".into(),
        };

        assert!(resolving.url().is_some());
        assert_eq!(resolving.open_url(), None);
        assert!(report().phase.open_url().is_some());
    }
}
