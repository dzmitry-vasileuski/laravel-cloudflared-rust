use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::task::AbortHandle;

const FRAMES: [&str; 8] = ["⠂", "⠒", "⠐", "⠰", "⠠", "⠤", "⠄", "⠆"];
const FRAME: Duration = Duration::from_millis(100);
const WRAPPING_OFF: &str = "\x1b[?7l";
const WRAPPING_ON: &str = "\x1b[?7h";

static ANIMATING: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
struct Line {
    source: &'static str,
    message: Arc<Mutex<String>>,
    animation: Option<AbortHandle>,
}

#[derive(Debug, Clone)]
pub(crate) struct Progress(Arc<Mutex<Option<Line>>>);

impl Progress {
    pub(crate) fn start(source: &'static str, message: impl Into<String>) -> Self {
        let message = message.into();
        if !animates() {
            step(source, &message);
            return Self::showing(Line {
                source,
                message: Arc::new(Mutex::new(message)),
                animation: None,
            });
        }

        let shared = Arc::new(Mutex::new(message));
        let text = Arc::clone(&shared);
        let colored = colors();
        ANIMATING.fetch_add(1, Ordering::AcqRel);
        let animation = laravel::task::spawn(async move {
            for frame in FRAMES.iter().cycle() {
                let message = text.lock().unwrap_or_else(PoisonError::into_inner).clone();
                draw(source, frame, &message, colored);
                tokio::time::sleep(FRAME).await;
            }
        });

        Self::showing(Line {
            source,
            message: shared,
            animation: Some(animation.abort_handle()),
        })
    }

    fn showing(line: Line) -> Self {
        Self(Arc::new(Mutex::new(Some(line))))
    }

    pub(crate) fn advance(&self, message: impl Into<String>) {
        let message = message.into();
        let line = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match line.as_ref() {
            Some(line) if line.animation.is_some() => {
                *line.message.lock().unwrap_or_else(PoisonError::into_inner) = message;
            }
            Some(line) => step(line.source, &message),
            None => {}
        }
    }

    pub(crate) fn finish(&self) {
        drop(self.0.lock().unwrap_or_else(PoisonError::into_inner).take());
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        if let Some(animation) = self.animation.take() {
            animation.abort();
            ANIMATING.fetch_sub(1, Ordering::AcqRel);
            let mut stderr = std::io::stderr().lock();
            let _ = write!(stderr, "\r\x1b[2K");
            let _ = stderr.flush();
        }
    }
}

fn draw(source: &str, frame: &str, message: &str, colored: bool) {
    let frame = if colored {
        format!("\x1b[32m{frame}\x1b[0m")
    } else {
        frame.to_owned()
    };
    let mut stderr = std::io::stderr().lock();
    let _ = write!(
        stderr,
        "\r\x1b[2K{WRAPPING_OFF}{frame} [{}] {message}{WRAPPING_ON}",
        source.to_lowercase()
    );
    let _ = stderr.flush();
}

fn animates() -> bool {
    std::io::stderr().is_terminal() && std::env::var_os("TERM").is_none_or(|term| term != "dumb")
}

#[derive(Debug, Clone, Copy)]
enum Status {
    Info,
    Step,
    Warning,
}

impl Status {
    const fn marker(self) -> &'static str {
        match self {
            Self::Info => "●",
            Self::Step => "◇",
            Self::Warning => "▲",
        }
    }

    const fn color(self) -> u8 {
        match self {
            Self::Info => 34,
            Self::Step => 32,
            Self::Warning => 33,
        }
    }
}

pub(crate) fn info(source: &str, message: impl AsRef<str>) {
    write(source, Status::Info, message.as_ref());
}

fn step(source: &str, message: &str) {
    write(source, Status::Step, message);
}

pub(crate) fn warn(source: &str, message: impl AsRef<str>) {
    write(source, Status::Warning, message.as_ref());
}

fn write(source: &str, status: Status, message: &str) {
    let mut stderr = std::io::stderr().lock();
    let clear = if ANIMATING.load(Ordering::Acquire) > 0 {
        "\r\x1b[2K"
    } else {
        ""
    };
    let _ = writeln!(stderr, "{clear}{}", lines(source, status, message, colors()));
}

fn lines(source: &str, status: Status, message: &str, colored: bool) -> String {
    let prefix = format!("[{}]", source.to_lowercase());
    let marker = if colored {
        format!("\x1b[{}m{}\x1b[0m", status.color(), status.marker())
    } else {
        status.marker().to_owned()
    };
    message
        .lines()
        .enumerate()
        .map(|(index, line)| {
            if index == 0 {
                format!("{marker} {prefix} {line}")
            } else {
                format!("  {prefix} {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn colors() -> bool {
    let forced = std::env::var_os("FORCE_COLOR").is_some_and(|value| !value.is_empty() && value != "0");
    let allowed = std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
        && std::env::var_os("TERM").is_none_or(|term| term != "dumb");
    allowed && (forced || std::io::stderr().is_terminal())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marker_leads_every_message_even_without_a_terminal() {
        assert_eq!(
            lines(
                "Cloudflare Quick Tunnel",
                Status::Info,
                "Open at https://a.trycloudflare.com",
                false
            ),
            "● [cloudflare quick tunnel] Open at https://a.trycloudflare.com"
        );
    }

    #[test]
    fn terminals_color_the_marker() {
        assert_eq!(
            lines("Cloudflare Quick Tunnel", Status::Warning, "Retrying.", true),
            "\x1b[33m▲\x1b[0m [cloudflare quick tunnel] Retrying."
        );
    }

    #[test]
    fn every_line_of_a_longer_message_keeps_the_source() {
        assert_eq!(
            lines("Cloudflare Quick Tunnel", Status::Warning, "First.\nSecond.", false),
            "▲ [cloudflare quick tunnel] First.\n  [cloudflare quick tunnel] Second."
        );
    }
}
