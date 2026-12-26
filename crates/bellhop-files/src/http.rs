//! The way to a real file store.

use std::io::Read;
use std::time::Duration;

use bellhop_sync::is_this_computer;

use crate::transfer::{Carrier, Error};

pub struct HttpCarrier {
    agent: ureq::Agent,
    /// Whether the server runs on this computer, and its store may too.
    local: bool,
}

impl HttpCarrier {
    /// `server` is the address of Bellhop's server. The timeout is for one part
    /// of 4 MB, also on a slow connection.
    #[must_use]
    pub fn new(server: &str, timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .build();
        Self {
            agent: agent.into(),
            local: is_this_computer(server),
        }
    }

    fn check(&self, link: &str) -> Result<(), Error> {
        if link.starts_with("https://") || (self.local && is_this_computer(link)) {
            Ok(())
        } else {
            Err(Error::FileStore(
                "its link does not start with https://".into(),
            ))
        }
    }
}

fn failed(error: &dyn std::fmt::Display) -> Error {
    Error::FileStore(error.to_string())
}

impl Carrier for HttpCarrier {
    fn put(&self, link: &str, headers: &[(&str, String)], part: &[u8]) -> Result<(), Error> {
        self.check(link)?;
        let request = self.agent.put(link);
        let request = (headers.iter()).fold(request, |request, (name, value)| {
            request.header(*name, value)
        });
        let answer = request.send(part).map_err(|error| failed(&error))?;
        match answer.status().as_u16() {
            // 412: the part is there already.
            200..=299 | 412 => Ok(()),
            status => Err(failed(&format_args!("status {status}"))),
        }
    }

    fn get(&self, link: &str, size: usize) -> Result<Option<Vec<u8>>, Error> {
        self.check(link)?;
        let mut answer = (self.agent.get(link).call()).map_err(|error| failed(&error))?;
        match answer.status().as_u16() {
            200 => {
                let mut part = Vec::new();
                let body = answer.body_mut().as_reader();
                let read = body.take(size as u64 + 1).read_to_end(&mut part);
                read.map_err(|error| failed(&error))?;
                Ok(Some(part))
            }
            404 => Ok(None),
            status => Err(failed(&format_args!("status {status}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use super::*;

    const HERE: &str = "http://localhost:1";

    fn carrier(server: &str) -> HttpCarrier {
        HttpCarrier::new(server, Duration::from_secs(5))
    }

    /// A store that gives each request the same answer. Returns the head of the
    /// one request that it gets.
    fn store(answer: &str, ask: impl FnOnce(&str)) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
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
        let far = "https://sync.example";
        for (server, link, right) in [
            (far, "https://store.example/part", true),
            (far, "http://store.example/part", false),
            (far, "http://localhost/part", false),
            (far, "file:///etc/hosts", false),
            (HERE, "http://localhost:2/part", true),
            (HERE, "http://store.example/part", false),
            (HERE, "http://localhost:2@store.example/part", false),
        ] {
            assert_eq!(carrier(server).check(link).is_ok(), right, "{link}");
        }
        assert!(carrier(far).put(HERE, &[], b"part").is_err());
        assert!(carrier(far).get(HERE, 4).is_err());
    }

    #[test]
    fn a_part_comes_without_a_token_and_never_longer_than_it_can_be() {
        let answer = "HTTP/1.1 200 OK\r\ncontent-length: 1000000\r\n\r\nmilk and eggs";
        let head = store(answer, |link| {
            let part = carrier(HERE).get(link, 4).unwrap();
            assert_eq!(part.as_deref(), Some(&b"milk "[..]));
        });
        assert!(head.starts_with("get /part "), "{head}");
        assert!(!head.contains("authorization"), "{head}");
    }

    #[test]
    fn a_store_cannot_send_a_device_somewhere_else() {
        let answer = format!("HTTP/1.1 302 Found\r\nlocation: {HERE}\r\ncontent-length: 0\r\n\r\n");
        let shows = |result: Result<(), Error>| {
            assert_eq!(
                result.unwrap_err().to_string(),
                "the file store: status 302"
            );
        };
        store(&answer, |link| shows(carrier(HERE).get(link, 4).map(drop)));
        store(&answer, |link| shows(carrier(HERE).put(link, &[], b"")));
    }

    #[test]
    fn a_part_that_is_there_already_or_missing_is_no_error() {
        let answer = |status| format!("HTTP/1.1 {status} So\r\ncontent-length: 0\r\n\r\n");
        let headers = [("content-length", "0".to_owned())];
        let put = |status| {
            let mut result = Ok(());
            store(&answer(status), |link| {
                result = carrier(HERE).put(link, &headers, b"");
            });
            result
        };
        assert!(put(200).is_ok() && put(412).is_ok());
        assert!(put(403).is_err());
        store(&answer(404), |link| {
            assert!(carrier(HERE).get(link, 4).unwrap().is_none());
        });
    }
}
