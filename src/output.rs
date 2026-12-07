use laravel::process::{Output, OutputKind};
use serde_json::Value;

const CONNECTED: &str = "Registered tunnel connection";
const FAILING_LEVELS: [&str; 3] = ["error", "fatal", "panic"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    Url(String),
    Connected,
    Failed(String),
}

pub(crate) fn parse(line: &str, domain: &str) -> Option<Event> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let Ok(Value::Object(entry)) = serde_json::from_str::<Value>(line) else {
        return Some(Event::Failed(line.to_owned()));
    };

    let text = |field: &str| entry.get(field).and_then(Value::as_str);
    let message = text("message").unwrap_or_default();
    if text("level").is_some_and(|level| FAILING_LEVELS.contains(&level)) {
        return Some(Event::Failed(match text("error") {
            Some(error) if !message.is_empty() => format!("{message}: {error}"),
            Some(error) => error.to_owned(),
            None => message.to_owned(),
        }));
    }
    if message.contains(CONNECTED) {
        return Some(Event::Connected);
    }
    tunnel_url(message, domain).map(Event::Url)
}

fn tunnel_url(message: &str, domain: &str) -> Option<String> {
    const SCHEME: &str = "https://";
    message.match_indices(SCHEME).find_map(|(start, _)| {
        let host = &message[start + SCHEME.len()..];
        let end = host
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '.')))
            .unwrap_or(host.len());
        let host = &host[..end];
        let name = host.strip_suffix(domain)?.strip_suffix('.')?;
        (!name.is_empty() && name != "api").then(|| format!("{SCHEME}{host}"))
    })
}

#[derive(Debug, Default)]
pub(crate) struct Lines {
    output: String,
    error_output: String,
}

impl Lines {
    pub(crate) fn push(&mut self, output: &Output) -> Vec<String> {
        let unfinished = match output.kind() {
            OutputKind::Stdout => &mut self.output,
            OutputKind::Stderr => &mut self.error_output,
        };
        unfinished.push_str(&output.text());
        take_finished(unfinished)
    }

    pub(crate) fn finish(&mut self) -> Vec<String> {
        [&mut self.output, &mut self.error_output]
            .into_iter()
            .map(std::mem::take)
            .filter(|rest| !rest.trim().is_empty())
            .collect()
    }
}

fn take_finished(unfinished: &mut String) -> Vec<String> {
    let Some(end) = unfinished.rfind('\n') else {
        return Vec::new();
    };
    let rest = unfinished.split_off(end + 1);
    let finished = std::mem::replace(unfinished, rest);
    finished.lines().map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOMAIN: &str = "trycloudflare.com";

    fn read(line: &str) -> Option<Event> {
        parse(line, DOMAIN)
    }

    #[test]
    fn the_quick_tunnel_url_is_found_in_its_banner() {
        let line = r#"{"level":"info","message":"|  https://brave-otter-lemon.trycloudflare.com                     |","time":"2026-12-06T18:48:53Z"}"#;

        assert_eq!(
            read(line),
            Some(Event::Url("https://brave-otter-lemon.trycloudflare.com".into()))
        );
    }

    #[test]
    fn addresses_outside_the_quick_tunnel_domain_are_ignored() {
        let terms =
            r#"{"level":"info","message":"subject to the Terms of Use (https://www.cloudflare.com/website-terms/)"}"#;
        let lookalike = r#"{"level":"info","message":"|  https://eviltrycloudflare.com  |"}"#;

        assert_eq!(read(terms), None);
        assert_eq!(read(lookalike), None);
    }

    #[test]
    fn the_api_endpoint_is_not_mistaken_for_the_tunnel() {
        let line = r#"{"level":"info","message":"Posting to https://api.trycloudflare.com/tunnel"}"#;

        assert_eq!(read(line), None);
    }

    #[test]
    fn errors_are_failures_with_their_cause() {
        let line =
            r#"{"level":"error","error":"context deadline exceeded","message":"failed to request quick Tunnel"}"#;

        assert_eq!(
            read(line),
            Some(Event::Failed(
                "failed to request quick Tunnel: context deadline exceeded".into()
            ))
        );
    }

    #[test]
    fn lines_outside_the_log_format_are_failures() {
        let line = "validate Quick Tunnel recipient policy: allowed mail rule 1 is not a valid email address";

        assert_eq!(read(line), Some(Event::Failed(line.into())));
        assert_eq!(read("  "), None);
    }

    #[test]
    fn registered_connections_are_reported() {
        let line = r#"{"connIndex":0,"level":"info","location":"waw05","message":"Registered tunnel connection","protocol":"quic"}"#;

        assert_eq!(read(line), Some(Event::Connected));
    }

    #[test]
    fn other_lines_are_ignored() {
        assert_eq!(
            read(r#"{"level":"info","message":"Requesting new quick Tunnel on trycloudflare.com..."}"#),
            None
        );
        assert_eq!(read(r#"{"level":"warn","message":"Your version is outdated"}"#), None);
    }

    #[test]
    fn a_line_split_between_chunks_is_read_whole() {
        let mut unfinished = String::from("first li");
        assert_eq!(take_finished(&mut unfinished), Vec::<String>::new());

        unfinished.push_str("ne\nsecond\nthi");
        assert_eq!(take_finished(&mut unfinished), ["first line", "second"]);
        assert_eq!(unfinished, "thi");
    }
}
