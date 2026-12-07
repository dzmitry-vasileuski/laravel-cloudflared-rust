use std::fmt;
use std::str::FromStr;

use laravel::config::Section;
use laravel::time::ExactDuration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Auto,
    Http2,
    Quic,
}

impl Protocol {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Http2 => "http2",
            Self::Quic => "quic",
        }
    }
}

impl FromStr for Protocol {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        [Self::Auto, Self::Http2, Self::Quic]
            .into_iter()
            .find(|protocol| protocol.as_str().eq_ignore_ascii_case(value.trim()))
            .ok_or_else(|| "the protocol must be one of auto, http2, quic".to_owned())
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Section)]
pub struct CloudflaredConfig {
    #[env("CLOUDFLARED_BINARY", default = "cloudflared")]
    pub binary: String,
    #[env("CLOUDFLARED_DOMAIN", default = "trycloudflare.com")]
    pub(crate) domain: String,
    #[env("CLOUDFLARED_RESTART_SECONDS", seconds, default = 10)]
    pub restart: ExactDuration,
    #[env("CLOUDFLARED_ENABLE_WAIT_SECONDS", seconds, default = 45)]
    pub enable_wait: ExactDuration,
    #[env("CLOUDFLARED_PROTOCOL", default = Protocol::Auto)]
    pub protocol: Protocol,
    #[env("CLOUDFLARED_DNS_CHECK", default = true)]
    pub dns_check: bool,
    #[env("CLOUDFLARED_DNS_WAIT_SECONDS", seconds, default = 30)]
    pub dns_wait: ExactDuration,
    #[env("CLOUDFLARED_TRUST_PROXIES", default = true)]
    pub trust_proxies: bool,
    #[env("CLOUDFLARED_SSE", default = true)]
    pub sse: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocols_parse_case_insensitively_and_reject_unknown_values() {
        assert_eq!("HTTP2".parse(), Ok(Protocol::Http2));
        assert_eq!(" quic ".parse(), Ok(Protocol::Quic));
        assert!("udp".parse::<Protocol>().is_err());
    }
}
