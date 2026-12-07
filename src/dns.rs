use std::hash::{BuildHasher, RandomState};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use laravel::http::client;
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;

const PUBLIC_RESOLVER: &str = "https://cloudflare-dns.com/dns-query";
const PUBLISHING: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(250);
const ANSWER: Duration = Duration::from_secs(1);
const FLUSH: &str = if cfg!(target_os = "macos") {
    "sudo dscacheutil -flushcache && sudo killall -HUP mDNSResponder"
} else if cfg!(windows) {
    "ipconfig /flushdns"
} else {
    "resolvectl flush-caches"
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DnsLag {
    Unpublished,
    Stale,
}

impl DnsLag {
    pub(crate) fn caveat(self, host: &str) -> String {
        match self {
            Self::Unpublished => {
                format!("Cloudflare hasn't published `{host}` in DNS yet, so the link may not open for a minute.")
            }
            Self::Stale => format!(
                "`{host}` doesn't resolve on this machine yet.\nGive it a minute or two. Other devices can already open the link.\nTo skip the wait, flush the DNS cache with `{FLUSH}`."
            ),
        }
    }

    pub(crate) fn passes_by_itself(self) -> bool {
        self == Self::Stale
    }
}

pub(crate) fn host(url: &str) -> &str {
    url.strip_prefix("https://").unwrap_or(url)
}

pub(crate) fn resolving(host: &str) -> String {
    format!("Waiting for `{host}` to resolve.")
}

pub(crate) async fn wait(host: &str, zone: &str, patience: Duration, waiting: impl FnOnce()) -> Option<DnsLag> {
    let deadline = Instant::now() + patience;
    let mut waiting = Some(waiting);
    let mut note = || {
        if let Some(waiting) = waiting.take() {
            waiting();
        }
    };

    let servers = nameservers(zone).await;
    loop {
        match authoritative(host, &servers).await {
            Some(true) => break,
            Some(false) if Instant::now() >= deadline => return Some(DnsLag::Unpublished),
            Some(false) => {
                note();
                tokio::time::sleep(POLL).await;
            }
            None => {
                note();
                tokio::time::sleep(PUBLISHING.min(deadline.saturating_duration_since(Instant::now()))).await;
                break;
            }
        }
    }

    while !resolves(host).await {
        if Instant::now() >= deadline {
            return Some(DnsLag::Stale);
        }
        note();
        tokio::time::sleep(POLL).await;
    }
    None
}

async fn nameservers(zone: &str) -> Vec<SocketAddr> {
    let mut servers = Vec::new();
    for name in zone_nameservers(zone).await {
        if let Ok(addresses) = tokio::net::lookup_host((name.as_str(), 53)).await {
            servers.extend(addresses.filter(SocketAddr::is_ipv4).take(1));
        }
    }
    servers
}

async fn zone_nameservers(zone: &str) -> Vec<String> {
    let Ok(response) = client::get(PUBLIC_RESOLVER)
        .query([("name", zone), ("type", "NS")])
        .accept("application/dns-json")
        .timeout(5.seconds())
        .await
    else {
        return Vec::new();
    };
    response
        .json::<serde_json::Value>()
        .map(|answer| nameserver_names(&answer))
        .unwrap_or_default()
}

fn nameserver_names(answer: &serde_json::Value) -> Vec<String> {
    answer
        .get("Answer")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|record| record.get("type").and_then(serde_json::Value::as_u64) == Some(2))
        .filter_map(|record| record.get("data")?.as_str())
        .map(|name| name.trim_end_matches('.').to_owned())
        .collect()
}

async fn authoritative(host: &str, servers: &[SocketAddr]) -> Option<bool> {
    for server in servers {
        let published = ask(host, *server).await;
        if published.is_some() {
            return published;
        }
    }
    None
}

async fn ask(host: &str, server: SocketAddr) -> Option<bool> {
    let question = query(query_id(), host);
    let socket = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    socket.connect(server).await.ok()?;
    socket.send(&question).await.ok()?;

    let mut buffer = [0u8; 512];
    let length = tokio::time::timeout(ANSWER, socket.recv(&mut buffer))
        .await
        .ok()?
        .ok()?;
    answered(&question, &buffer[..length])
}

fn answered(question: &[u8], reply: &[u8]) -> Option<bool> {
    let is_response = reply.get(2).is_some_and(|flags| flags & 0x80 != 0);
    let same_id = reply.get(..2) == question.get(..2);
    let same_question = reply.get(12..question.len()) == question.get(12..);
    if !is_response || !same_id || !same_question {
        return None;
    }
    let code = reply[3] & 0x0f;
    let answers = u16::from_be_bytes([reply[6], reply[7]]);
    Some(code == 0 && answers > 0)
}

fn query(id: u16, host: &str) -> Vec<u8> {
    let mut packet = Vec::with_capacity(host.len() + 18);
    packet.extend(id.to_be_bytes());
    packet.extend([0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in host.split('.').filter(|label| !label.is_empty()) {
        packet.push(u8::try_from(label.len()).unwrap_or(63).min(63));
        packet.extend(label.bytes().take(63));
    }
    packet.extend([0, 0, 1, 0, 1]);
    packet
}

fn query_id() -> u16 {
    let [low, high, ..] = RandomState::new().hash_one(Instant::now()).to_le_bytes();
    u16::from_le_bytes([low, high])
}

async fn resolves(host: &str) -> bool {
    tokio::net::lookup_host((host, 443))
        .await
        .is_ok_and(|mut addresses| addresses.next().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_is_taken_from_the_tunnel_url() {
        assert_eq!(
            host("https://brave-otter-lemon.trycloudflare.com"),
            "brave-otter-lemon.trycloudflare.com"
        );
    }

    #[test]
    fn the_query_asks_for_the_hosts_address_without_recursion() {
        assert_eq!(
            query(0x1234, "a.bc"),
            [
                0x12, 0x34, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, b'a', 2, b'b', b'c', 0, 0, 1, 0, 1
            ]
        );
    }

    fn reply(question: &[u8], flags: [u8; 2], answers: u16) -> Vec<u8> {
        let mut reply = question.to_vec();
        reply[2..4].copy_from_slice(&flags);
        reply[6..8].copy_from_slice(&answers.to_be_bytes());
        reply.extend([0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 104, 16, 0, 1]);
        reply
    }

    #[test]
    fn an_authoritative_answer_means_the_host_is_published() {
        let question = query(7, "a.trycloudflare.com");

        assert_eq!(answered(&question, &reply(&question, [0x84, 0x00], 1)), Some(true));
    }

    #[test]
    fn a_missing_name_means_the_host_is_not_published_yet() {
        let question = query(7, "a.trycloudflare.com");

        assert_eq!(answered(&question, &reply(&question, [0x84, 0x03], 0)), Some(false));
    }

    #[test]
    fn replies_to_another_query_are_ignored() {
        let question = query(7, "a.trycloudflare.com");
        let other_id = reply(&query(8, "a.trycloudflare.com"), [0x84, 0x00], 1);
        let other_host = reply(&query(7, "b.trycloudflare.com"), [0x84, 0x00], 1);
        let not_a_reply = reply(&question, [0x04, 0x00], 1);

        assert_eq!(answered(&question, &other_id), None);
        assert_eq!(answered(&question, &other_host), None);
        assert_eq!(answered(&question, &not_a_reply), None);
        assert_eq!(answered(&question, &[0x00]), None);
    }

    #[test]
    fn nameservers_are_read_from_the_ns_records_of_the_answer() {
        let answer = serde_json::json!({
            "Status": 0,
            "Answer": [
                {"name": "trycloudflare.com", "type": 2, "data": "ns1.cloudflare.com."},
                {"name": "trycloudflare.com", "type": 46, "data": "signature"},
                {"name": "trycloudflare.com", "type": 2, "data": "ns2.cloudflare.com."}
            ]
        });

        assert_eq!(nameserver_names(&answer), ["ns1.cloudflare.com", "ns2.cloudflare.com"]);
        assert_eq!(
            nameserver_names(&serde_json::json!({"Status": 3})),
            Vec::<String>::new()
        );
    }
}
