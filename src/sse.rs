use std::io::Write;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use axum::body::{Body, Bytes};
use axum::http::header::{CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, VARY};
use axum::http::{HeaderMap, HeaderValue, Method};
use axum::response::Response;
use flate2::Compression;
use flate2::write::GzEncoder;
use http_body::Frame;

const EVENT_STREAM: &str = "text/event-stream";

pub(crate) fn is_held_back(method: &Method, response: &Response) -> bool {
    let headers = response.headers();
    method == Method::GET
        && !headers.contains_key(CONTENT_ENCODING)
        && headers
            .get(CONTENT_TYPE)
            .and_then(|kind| kind.to_str().ok())
            .is_some_and(|kind| kind.starts_with(EVENT_STREAM))
}

pub(crate) fn keep_streaming(response: Response) -> Response {
    let (mut parts, body) = response.into_parts();
    parts.headers.remove(CONTENT_LENGTH);
    parts.headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    parts.headers.append(VARY, HeaderValue::from_static("accept-encoding"));
    let flushed = FlushedGzip {
        body,
        encoder: Some(GzEncoder::new(Vec::new(), Compression::fast())),
        trailers: None,
    };
    Response::from_parts(parts, Body::new(flushed))
}

struct FlushedGzip {
    body: Body,
    encoder: Option<GzEncoder<Vec<u8>>>,
    trailers: Option<HeaderMap>,
}

fn encode(encoder: &mut GzEncoder<Vec<u8>>, event: &[u8]) -> std::io::Result<Bytes> {
    encoder.write_all(event)?;
    encoder.flush()?;
    Ok(std::mem::take(encoder.get_mut()).into())
}

impl FlushedGzip {
    fn end(&mut self, trailers: Option<HeaderMap>) -> Option<Result<Frame<Bytes>, axum::Error>> {
        if trailers.is_some() {
            self.trailers = trailers;
        }
        match self.encoder.take().map(GzEncoder::finish) {
            Some(Ok(rest)) => Some(Ok(Frame::data(rest.into()))),
            Some(Err(error)) => Some(Err(axum::Error::new(error))),
            None => self.trailers.take().map(|trailers| Ok(Frame::trailers(trailers))),
        }
    }
}

impl http_body::Body for FlushedGzip {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = &mut *self;
        let Some(encoder) = this.encoder.as_mut() else {
            return Poll::Ready(this.end(None));
        };
        match ready!(Pin::new(&mut this.body).poll_frame(context)) {
            Some(Ok(frame)) => match frame.into_data() {
                Ok(event) => Poll::Ready(Some(encode(encoder, &event).map(Frame::data).map_err(axum::Error::new))),
                Err(frame) => Poll::Ready(this.end(frame.into_trailers().ok())),
            },
            Some(Err(error)) => Poll::Ready(Some(Err(error))),
            None => Poll::Ready(this.end(None)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use flate2::read::GzDecoder;
    use http_body::Body as _;

    use super::*;

    #[test]
    fn each_event_can_be_read_as_soon_as_it_is_encoded() {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        let mut sent = encode(&mut encoder, b"data: first\n\n").expect("an event").to_vec();

        let mut received = [0u8; 13];
        GzDecoder::new(sent.as_slice())
            .read_exact(&mut received)
            .expect("the first event before the stream ends");
        assert_eq!(&received, b"data: first\n\n");

        sent.extend(encode(&mut encoder, b"data: second\n\n").expect("an event"));
        sent.extend(encoder.finish().expect("the end of the stream"));
        let mut all = String::new();
        GzDecoder::new(sent.as_slice())
            .read_to_string(&mut all)
            .expect("a whole stream");
        assert_eq!(all, "data: first\n\ndata: second\n\n");
    }

    struct Ending {
        frames: Vec<Frame<Bytes>>,
    }

    impl http_body::Body for Ending {
        type Data = Bytes;
        type Error = axum::Error;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
            Poll::Ready((!self.frames.is_empty()).then(|| Ok(self.frames.remove(0))))
        }
    }

    #[tokio::test]
    async fn trailers_follow_the_end_of_the_gzip_stream() {
        let mut trailers = HeaderMap::new();
        trailers.insert("x-events", HeaderValue::from_static("1"));
        let stream = Ending {
            frames: vec![
                Frame::data(Bytes::from_static(b"data: first\n\n")),
                Frame::trailers(trailers),
            ],
        };
        let mut response = keep_streaming(Response::new(Body::new(stream))).into_body();

        let mut sent = Vec::new();
        let mut received = None;
        while let Some(frame) = std::future::poll_fn(|context| Pin::new(&mut response).poll_frame(context)).await {
            match frame.expect("a frame").into_data() {
                Ok(data) => sent.extend(data),
                Err(frame) => received = frame.into_trailers().ok(),
            }
        }

        let mut all = String::new();
        GzDecoder::new(sent.as_slice())
            .read_to_string(&mut all)
            .expect("a whole stream");
        assert_eq!(all, "data: first\n\n");
        assert_eq!(
            received.and_then(|trailers| trailers.get("x-events").cloned()),
            Some(HeaderValue::from_static("1"))
        );
    }

    #[test]
    fn only_unencoded_event_streams_asked_for_with_get_are_held_back() {
        let stream = |encoding: Option<&str>, kind: &str| {
            let mut response = Response::new(Body::empty());
            response
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_str(kind).expect("a type"));
            if let Some(encoding) = encoding {
                response
                    .headers_mut()
                    .insert(CONTENT_ENCODING, HeaderValue::from_str(encoding).expect("an encoding"));
            }
            response
        };

        assert!(is_held_back(
            &Method::GET,
            &stream(None, "text/event-stream; charset=utf-8")
        ));
        assert!(!is_held_back(&Method::POST, &stream(None, "text/event-stream")));
        assert!(!is_held_back(&Method::GET, &stream(Some("gzip"), "text/event-stream")));
        assert!(!is_held_back(&Method::GET, &stream(None, "text/html")));
    }
}
