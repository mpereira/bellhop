//! The HTTP client that comes with Bellhop.

use std::io::Read;
use std::time::Duration;

use http::{Request, Response};

use crate::store::BoxError;
use crate::transport::Transport;

/// What [`Bellhop::open`](crate::Bellhop::open) uses.
pub struct Client(ureq::Agent);

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    /// A client that follows no redirect.
    #[must_use]
    pub fn new() -> Self {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0);
        Self(agent.build().into())
    }
}

impl Transport for Client {
    fn send(
        &self,
        request: Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Response<Box<dyn Read + Send>>, BoxError> {
        let request = self.0.configure_request(request);
        let answer = self.0.run(request.timeout_global(Some(timeout)).build())?;
        Ok(answer.map(|body| Box::new(body.into_reader()) as _))
    }

    /// Plain HTTP works only for this computer, because the token would be readable on the way.
    fn accepts(&self, server: &str) -> bool {
        server.starts_with("https://") || is_this_computer(server)
    }
}

/// Whether this is an address with plain HTTP on this computer.
fn is_this_computer(address: &str) -> bool {
    let local = ["http://localhost", "http://127.0.0.1", "http://[::1]"];
    // Without an at sign, or http://localhost:x@example.com would pass.
    !address.contains('@')
        && local.iter().any(|start| {
            let rest = address.strip_prefix(start);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
        })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bellhop_protocol::wire::{Call, Refusal};

    use super::*;
    use crate::error::Cause;
    use crate::transport::{CallError, Way};

    /// What a call says when the server answers with this.
    fn error(status: &str, body: &'static str, answer_bytes: usize) -> Cause {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", server.local_addr().unwrap());
        let length = body.len();
        let answer = format!("HTTP/1.1 {status}\r\ncontent-length: {length}\r\n\r\n{body}");
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut device, _) = server.accept().unwrap();
            assert!(device.read(&mut [0; 4096]).unwrap() > 0);
            device.write_all(answer.as_bytes()).unwrap();
        });
        let time = Duration::from_secs(10);
        let way = Way::new(Arc::new(Client::new()), &address, time, answer_bytes);
        let result = way.unwrap().send(None, &Call::OpenPairing);
        result.unwrap_err().into()
    }

    #[test]
    fn a_larger_answer_than_allowed_is_no_reason_to_try_again() {
        let error = error("200 OK", "[1,2,3,4,5]", 10);
        let is_too_large = matches!(error, Cause::Call(CallError::TooLarge(10)));
        assert!(is_too_large && !error.can_retry(), "{error:?}");
    }

    /// nginx has a limit of its own, and the same request again would meet it again.
    #[test]
    fn a_request_that_a_proxy_finds_too_large_is_not_tried_again() {
        let error = error("413 Content Too Large", "<html>", 1000);
        let is_too_large = matches!(error, Cause::Call(CallError::Refused(Refusal::TooLarge)));
        assert!(is_too_large && !error.can_retry(), "{error:?}");
    }

    /// A newer server can refuse for a reason that this version does not know. What
    /// something on the way says is no answer of the server.
    #[test]
    fn a_new_refusal_is_an_answer() {
        for (status, body, is_refusal) in [
            ("400 Bad Request", r#"{"error":"not_known_yet"}"#, true),
            ("409 Conflict", r#"{"error":"not_known_yet"}"#, true),
            (
                "413 Payload Too Large",
                r#"{"error":"not_known_yet"}"#,
                true,
            ),
            (
                "500 Internal Server Error",
                r#"{"error":"not_known_yet"}"#,
                false,
            ),
            (
                "403 Forbidden",
                r#"{"error":"Blocked by the proxy"}"#,
                false,
            ),
            ("403 Forbidden", r#"{"error":"blocked","id":1}"#, false),
            ("403 Forbidden", r#"{"error":"unauthorized","id":1}"#, false),
            ("403 Forbidden", r#"{"error":""}"#, false),
            // The server never says it with this status, so somebody else did.
            (
                "503 Service Unavailable",
                r#"{"error":"unauthorized"}"#,
                false,
            ),
            ("404 Not Found", r#"{"error":"unauthorized"}"#, false),
            ("404 Not Found", "<html>", false),
            ("403 Forbidden", r#"["blocked"]"#, false),
            (
                "403 Forbidden",
                r#"{"error":"blocked","error":"unauthorized"}"#,
                false,
            ),
            ("403 Forbidden", r#"["unauthorized"]"#, false),
        ] {
            let error = error(status, body, 1000);
            let is_new = matches!(&error, Cause::Call(CallError::OtherRefusal(name)) if name == "not_known_yet");
            assert_eq!(is_new, is_refusal, "{status} {body}: {error:?}");
            assert_eq!(error.can_retry(), !is_refusal);
        }
    }

    /// Nothing else on the way decides how long a device waits.
    #[test]
    fn a_time_to_wait_comes_only_from_the_server() {
        let wait = |header: &str, body| {
            let status = format!("429 Too Many Requests\r\nretry-after: {header}");
            error(&status, body, 1000).retry_after()
        };
        let ours = r#"{"error":"rate_limited"}"#;
        for (header, seconds) in [("7", 7), ("0", 1), ("86401", 86_400)] {
            let seconds = Duration::from_secs(seconds);
            assert_eq!(wait(header, ours), Some(seconds), "{header}");
        }
        for body in ["<html>", r#"{"error":"unavailable"}"#, r#"{"error":"new"}"#] {
            assert_eq!(wait("7", body), None, "{body}");
        }
    }

    #[test]
    fn a_date_or_a_word_is_no_time_to_wait() {
        for header in ["Fri, 01 Jan 2027 00:00:00 GMT", "soon", "-1", "1.5", ""] {
            let status = format!("429 Too Many Requests\r\nretry-after: {header}");
            let error = error(&status, r#"{"error":"rate_limited"}"#, 1000);
            assert_eq!(error.retry_after(), None, "{header}");
            assert!(error.can_retry());
        }
    }

    const FAR: &str = "https://sync.example";
    const HERE: &str = "http://localhost:1";

    fn way(server: &str) -> Way {
        let time = Duration::from_secs(5);
        Way::new(Arc::new(Client::new()), server, time, 1).unwrap()
    }

    /// A file store that gives each request the same answer. Returns the head of the one
    /// request that it gets.
    fn store(answer: &str, ask: impl FnOnce(&str)) -> String {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let link = format!("http://{}/part", listener.local_addr().unwrap());
        std::thread::scope(|scope| {
            let head = scope.spawn(|| {
                let (mut stream, _) = listener.accept().unwrap();
                let lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let head: Vec<_> = lines
                    .map_while(Result::ok)
                    .take_while(|line| !line.is_empty())
                    .collect();
                // The device can hang up before the end of a long answer.
                let _ = stream.write_all(answer.as_bytes());
                head.join("\n").to_lowercase()
            });
            ask(&link);
            head.join().unwrap()
        })
    }

    #[test]
    fn a_link_goes_only_over_https_or_to_this_computer() {
        // Nobody answers there, so a link that is right fails later.
        let refuses = |server, link: &str| {
            let error = way(server).get_part(link, 4).unwrap_err().to_string();
            let no = [
                "its link does not start with https://",
                "your app does not use the address of its link",
            ];
            no.contains(&&*error)
        };
        for (server, link, right) in [
            (FAR, "https://localhost:1/part", true),
            (FAR, "http://store.example/part", false),
            (FAR, "http://localhost:1/part", false),
            (FAR, "file:///etc/hosts", false),
            (HERE, "http://localhost:1/part", true),
            (HERE, "http://store.example/part", false),
            (HERE, "http://localhost:2@store.example/part", false),
            (HERE, "file:///etc/hosts", false),
        ] {
            assert_eq!(refuses(server, link), !right, "{link}");
        }
        assert!(way(FAR).put_part(HERE, &[], b"part".into()).is_err());
    }

    /// An app can log what goes through its transport, and allow only the addresses it knows.
    #[test]
    fn a_transport_hears_only_of_addresses_that_it_accepts_and_logs_no_token() {
        struct Picky(std::sync::Mutex<String>);
        impl Transport for Picky {
            fn send(
                &self,
                request: Request<Vec<u8>>,
                _: Duration,
            ) -> Result<Response<Box<dyn Read + Send>>, BoxError> {
                *self.0.lock().unwrap() += &format!("{request:?}");
                Err("no network".into())
            }
            fn accepts(&self, address: &str) -> bool {
                address.starts_with(FAR)
            }
        }
        let picky = Arc::new(Picky(std::sync::Mutex::default()));
        let way = Way::new(picky.clone(), FAR, Duration::from_secs(5), 1).unwrap();
        let link = "https://store.example/part";
        assert!(way.get_part(link, 4).is_err());
        assert!(way.put_part(link, &[], b"part".into()).is_err());
        assert_eq!(*picky.0.lock().unwrap(), "");
        let token = bellhop_protocol::ids::Token::random();
        assert!(way.send(Some(&token), &Call::OpenPairing).is_err());
        let log = picky.0.lock().unwrap();
        assert!(log.contains("authorization"), "{log}");
        assert!(!log.contains(&token.to_text()), "{log}");
    }

    #[test]
    fn a_part_comes_without_a_token_and_never_longer_than_it_can_be() {
        let answer = "HTTP/1.1 200 OK\r\ncontent-length: 1000000\r\n\r\nmilk and eggs";
        let head = store(answer, |link| {
            let part = way(HERE).get_part(link, 4).unwrap();
            assert_eq!(part.as_deref(), Some(&b"milk "[..]));
        });
        assert!(head.starts_with("get /part "), "{head}");
        assert!(!head.contains("authorization"), "{head}");
    }

    #[test]
    fn a_store_cannot_send_a_device_somewhere_else() {
        let answer = format!("HTTP/1.1 302 Found\r\nlocation: {HERE}\r\ncontent-length: 0\r\n\r\n");
        let shows = |result: Result<(), BoxError>| {
            assert_eq!(result.unwrap_err().to_string(), "status 302");
        };
        store(&answer, |link| {
            shows(way(HERE).get_part(link, 4).map(drop));
        });
        store(&answer, |link| {
            shows(way(HERE).put_part(link, &[], Vec::new()).map(drop));
        });
    }

    #[test]
    fn a_part_that_is_there_already_or_missing_is_no_error() {
        let answer = |status| format!("HTTP/1.1 {status} So\r\ncontent-length: 0\r\n\r\n");
        let headers = [("content-length", "0".to_owned())];
        let put = |status| {
            let mut result = Ok(false);
            store(&answer(status), |link| {
                result = way(HERE).put_part(link, &headers, Vec::new());
            });
            result
        };
        assert!(put(200).unwrap() && !put(412).unwrap());
        assert!(put(403).is_err());
        store(&answer(404), |link| {
            assert!(way(HERE).get_part(link, 4).unwrap().is_none());
        });
    }

    #[test]
    fn plain_http_works_only_for_this_computer() {
        let client = Arc::new(Client::new());
        let time = Duration::from_secs(1);
        let open = |server: &str| Way::new(client.clone(), server, time, 1).is_ok();
        for server in [
            "https://example.com",
            "https://example.com:8443/bellhop/",
            "http://localhost:80",
            "http://127.0.0.1",
        ] {
            assert!(open(server), "{server}");
        }
        for server in [
            "http://example.com",
            "http://localhost.example.com",
            "http://localhost:1@example.com",
            "ftp://example.com",
            "https://example.com@other.com",
            // These would fail only at the first request.
            "https://",
            "https://bad host",
            "https://example.com:port",
            "https://example.com?to=other",
            "https://example.com#top",
            "",
        ] {
            assert!(!open(server), "{server}");
        }
    }
}
