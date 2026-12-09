use crate::config::CloudflaredConfig;
use crate::status::Status;
use crate::supervisor::Local;
use crate::switch::Switch;

#[derive(Debug)]
pub struct Tunnel {
    config: CloudflaredConfig,
    origin: String,
    switch: Switch,
    status: Status,
    local: Option<Local>,
}

impl Tunnel {
    pub(crate) fn new(
        config: CloudflaredConfig,
        origin: String,
        switch: Switch,
        status: Status,
        local: Option<Local>,
    ) -> Self {
        Self {
            config,
            origin,
            switch,
            status,
            local,
        }
    }

    pub fn url(&self) -> Option<String> {
        let local = self.local.as_ref()?;
        let url = if local.owns() {
            local.open_url()
        } else {
            self.status.live().and_then(|report| report.phase.open_url().cloned())
        };
        url.as_deref().map(str::to_owned)
    }

    pub fn is_running(&self) -> bool {
        match &self.local {
            Some(local) if local.owns() => local.is_running(),
            Some(_) => self.status.live().is_some_and(|report| report.cloudflared.is_some()),
            None => false,
        }
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub(crate) fn config(&self) -> &CloudflaredConfig {
        &self.config
    }

    pub(crate) fn switch(&self) -> &Switch {
        &self.switch
    }

    pub(crate) fn status(&self) -> &Status {
        &self.status
    }
}
