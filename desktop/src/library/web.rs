//! Asks a web server for a catalog, a cover or a comic.

use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};
use ureq::ResponseExt;
use url::Url;

/// A connection that is open and says nothing for this long is given up.
const SILENCE: Duration = Duration::from_secs(60);

/// What went wrong. Studio says `problem` in the language of its interface.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Problem {
    pub problem: &'static str,
    pub detail: String,
}

impl Problem {
    pub fn new(problem: &'static str) -> Self {
        Self::with(problem, "")
    }

    pub fn with(problem: &'static str, detail: impl ToString) -> Self {
        let detail = detail.to_string();
        Self { problem, detail }
    }
}

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        Self::with("disk", error)
    }
}

/// Komga and Calibre ask for a name and a password.
#[derive(Clone, Deserialize, Serialize)]
pub struct Login {
    pub user: String,
    pub password: String,
}

#[derive(Debug)]
pub struct Answer {
    /// Where the answer came from, after redirects.
    pub url: Url,
    pub kind: String,
    /// The file name the server gives.
    pub name: Option<String>,
}

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .tls_config(crate::update::tls())
        .user_agent(concat!("Lilyzono-Desktop/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// Only web addresses: no files of this computer.
pub fn address(text: &str) -> Result<Url, Problem> {
    let url = Url::parse(text.trim()).map_err(|_| Problem::new("address"))?;
    let web = matches!(url.scheme(), "http" | "https") && url.has_host();
    web.then_some(url).ok_or(Problem::new("address"))
}

/// `filename="Chapter 1.cbz"` of a Content-Disposition header.
fn file_name(header: &str) -> Option<String> {
    let mut plain = None;
    for part in header.split(';').map(str::trim) {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        if key.trim().eq_ignore_ascii_case("filename*")
            && let Some((_, encoded)) = value.split_once("''")
        {
            // As in a query, where only "+" means something else.
            let query = format!("n={}", encoded.replace('+', "%2B"));
            return url::form_urlencoded::parse(query.as_bytes())
                .next()
                .map(|(_, name)| name.into_owned());
        }
        if key.trim().eq_ignore_ascii_case("filename") {
            plain = Some(value.to_string());
        }
    }
    plain.filter(|name| !name.is_empty())
}

/// Writes what is at `url` to `into`. `progress` hears the bytes so far and in
/// all, 0 when unknown, and says whether to go on.
pub fn fetch(
    agent: &ureq::Agent,
    url: &Url,
    login: Option<&Login>,
    limit: u64,
    into: &mut dyn Write,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Answer, Problem> {
    let mut request = agent.get(url.as_str());
    if let Some(Login { user, password }) = login {
        use base64::{Engine, prelude::BASE64_STANDARD};
        let word = BASE64_STANDARD.encode(format!("{user}:{password}"));
        // ureq does not send it on to another address after a redirect.
        request = request.header("Authorization", format!("Basic {word}"));
    }
    receive(url, limit, into, progress, move || request.call())
}

/// Sends a question in JSON and writes the answer to `into`.
pub fn ask(
    agent: &ureq::Agent,
    url: &Url,
    question: String,
    limit: u64,
    into: &mut dyn Write,
) -> Result<Answer, Problem> {
    let request = agent.post(url.as_str());
    let request = request.header("Content-Type", "application/json");
    receive(url, limit, into, &mut |_, _| true, move || {
        request.send(question)
    })
}

fn receive(
    url: &Url,
    limit: u64,
    into: &mut dyn Write,
    progress: &mut dyn FnMut(u64, u64) -> bool,
    call: impl FnOnce() -> Result<ureq::http::Response<ureq::Body>, ureq::Error> + Send + 'static,
) -> Result<Answer, Problem> {
    // Read on a thread of its own: the client has no limit for a connection
    // that is open and silent, and the user may cancel.
    let (answer, answered) = mpsc::channel();
    let (body, chunks) = mpsc::sync_channel::<io::Result<Vec<u8>>>(4);
    thread::spawn(move || {
        let response = match call() {
            Ok(response) => response,
            Err(error) => {
                let _ = answer.send(Err(match error {
                    ureq::Error::StatusCode(401 | 403) => Problem::new("login"),
                    ureq::Error::StatusCode(404 | 410) => Problem::new("gone"),
                    ureq::Error::StatusCode(status) => Problem::with("server", status),
                    error => Problem::with("network", error),
                }));
                return;
            }
        };
        let header = |name: &str| {
            let value = response.headers().get(name)?;
            Some(String::from_utf8_lossy(value.as_bytes()).into_owned())
        };
        let length = header("content-length").and_then(|v| v.parse().ok());
        let found = (
            response.get_uri().to_string(),
            header("content-type").unwrap_or_default().to_lowercase(),
            header("content-disposition").and_then(|v| file_name(&v)),
            length.unwrap_or(0_u64),
        );
        let _ = answer.send(Ok(found));
        let mut reader = response.into_body().into_reader();
        loop {
            let mut buffer = vec![0; 1 << 16];
            let chunk = reader.read(&mut buffer).map(|n| {
                buffer.truncate(n);
                buffer
            });
            let last = chunk.as_ref().map_or(true, Vec::is_empty);
            if body.send(chunk).is_err() || last {
                return;
            }
        }
    });

    let (mut received, mut total) = (0, 0);
    let mut wait = |received, total| {
        progress(received, total)
            .then_some(())
            .ok_or(Problem::new("cancelled"))
    };
    let silent = || Problem::with("network", "the server went silent");
    let mut since = Instant::now();
    let tick = Duration::from_millis(250);
    let (from, kind, name, length) = loop {
        match answered.recv_timeout(tick) {
            Ok(found) => break found?,
            Err(RecvTimeoutError::Timeout) if since.elapsed() < SILENCE => wait(0, 0)?,
            Err(_) => return Err(silent()),
        }
    };
    if length > limit {
        return Err(Problem::new("large"));
    }
    total += length;
    since = Instant::now();
    loop {
        let chunk = match chunks.recv_timeout(tick) {
            Ok(chunk) => chunk.map_err(|error| Problem::with("network", error))?,
            Err(RecvTimeoutError::Timeout) if since.elapsed() < SILENCE => {
                wait(received, total)?;
                continue;
            }
            Err(_) => return Err(silent()),
        };
        if chunk.is_empty() {
            break;
        }
        received += chunk.len() as u64;
        if received > limit {
            return Err(Problem::new("large"));
        }
        into.write_all(&chunk)?;
        since = Instant::now();
        wait(received, total)?;
    }
    Ok(Answer {
        url: Url::parse(&from).unwrap_or_else(|_| url.clone()),
        kind,
        name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_names_the_file() {
        for (header, name) in [
            (
                "attachment; filename=\"Chapter 1.cbz\"",
                Some("Chapter 1.cbz"),
            ),
            (
                "attachment; filename=\"x.cbz\"; filename*=UTF-8''%E7%AC%AC1%E8%A9%B1.cbz",
                Some("第1話.cbz"),
            ),
            ("inline", None),
        ] {
            assert_eq!(file_name(header).as_deref(), name, "{header}");
        }
    }

    #[test]
    fn only_web_addresses_are_asked() {
        assert!(address(" https://example.org/a.cbz ").is_ok());
        for bad in [
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "C:\\a.cbz",
            "a.cbz",
            "",
        ] {
            assert_eq!(address(bad).unwrap_err().problem, "address", "{bad}");
        }
    }
}
