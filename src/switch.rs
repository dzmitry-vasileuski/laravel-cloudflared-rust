use std::io;

use serde::{Deserialize, Serialize};

use crate::store::Store;

const FILE: &str = "enabled";

pub(crate) const UNREADABLE: &str =
    "The saved settings can't be read, so the tunnel stays closed.\nRun `cloudflared:enable` again to open it.";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub(crate) vite: bool,
    pub(crate) allowed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Saved {
    Disabled,
    Enabled(Settings),
    Unreadable,
}

#[derive(Debug, Clone)]
pub(crate) struct Switch {
    store: Store,
}

impl Switch {
    pub(crate) fn new(store: Store) -> Self {
        Self { store }
    }

    pub(crate) fn saved(&self) -> Saved {
        if !self.store.exists(FILE) {
            return Saved::Disabled;
        }
        self.store.read(FILE).map_or(Saved::Unreadable, Saved::Enabled)
    }

    pub(crate) fn settings(&self) -> Option<Settings> {
        match self.saved() {
            Saved::Enabled(settings) => Some(settings),
            Saved::Disabled | Saved::Unreadable => None,
        }
    }

    pub(crate) fn shares_vite(&self) -> bool {
        self.settings().is_some_and(|settings| settings.vite)
    }

    pub(crate) fn enable(&self, settings: &Settings) -> io::Result<()> {
        self.store.write(FILE, settings)
    }

    pub(crate) fn disable(&self) -> io::Result<()> {
        self.store.remove(FILE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn switch(name: &str) -> (Switch, Store) {
        let directory = std::env::temp_dir().join(format!("laravel-cloudflared-switch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let store = Store::new(directory);
        (Switch::new(store.clone()), store)
    }

    #[test]
    fn saved_settings_are_read_back() {
        let (switch, _) = switch("saved");
        let settings = Settings {
            vite: true,
            allowed: vec!["a@x.com".to_owned()],
        };
        assert_eq!(switch.saved(), Saved::Disabled);

        switch.enable(&settings).expect("saved settings");

        assert_eq!(switch.saved(), Saved::Enabled(settings));
    }

    #[test]
    fn settings_that_cannot_be_read_keep_the_tunnel_closed() {
        let (switch, store) = switch("unreadable");
        store
            .write_text(FILE, "{\"allowed\":\"a@x.com\"")
            .expect("a damaged file");

        assert_eq!(switch.saved(), Saved::Unreadable);
        assert_eq!(switch.settings(), None);
    }
}
