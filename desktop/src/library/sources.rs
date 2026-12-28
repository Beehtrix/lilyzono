//! Finds comics in the catalogs of catalog.rs and downloads chapters to the
//! shelf, one after another.

use super::{
    FILE_LIMIT, Library, Saved,
    add::{Staged, kind_of},
    catalog::{self, Feed, PEPPER, Search},
    relative, thumbnail,
    web::{self, Login, Problem},
};
use crate::route::{Answer, Reply};
use base64::{Engine, prelude::BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};
use url::Url;

const FEED_LIMIT: u64 = 16 * 1024 * 1024;
const PICTURE_LIMIT: u64 = 32 * 1024 * 1024;
/// Small pictures kept in memory, about 20 KB each.
const PICTURES: usize = 600;
const HOUR: Duration = Duration::from_secs(60 * 60);

/// A catalog the user added.
#[derive(Clone, Deserialize, Serialize)]
pub struct Source {
    id: u32,
    name: String,
    url: String,
    /// The login as only this Windows account can read it.
    #[serde(default)]
    login: Option<String>,
}

impl Source {
    fn login(&self) -> Option<Login> {
        let sealed = BASE64_STANDARD.decode(self.login.as_ref()?).ok()?;
        serde_json::from_slice(&crate::sealed::open(&sealed)?).ok()
    }
}

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Waiting,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Serialize)]
struct Download {
    id: u32,
    source: String,
    get: String,
    series: String,
    chapter: String,
    state: State,
    /// Bytes, or pages when they come one by one. 0 in all when unknown.
    received: u64,
    total: u64,
    problem: Option<Problem>,
    path: Option<String>,
}

#[derive(Default)]
struct Queue {
    last: u32,
    working: bool,
    downloads: Vec<Download>,
}

#[derive(Default)]
pub struct Web {
    agent: std::sync::OnceLock<ureq::Agent>,
    queue: Mutex<Queue>,
    pepper: Mutex<Option<(Instant, Value)>>,
    pictures: Mutex<HashMap<String, Vec<u8>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a chapter that was downloaded is found by later.
fn origin(source: &str, get: &str) -> String {
    format!("{source} {get}")
}

fn same_place(a: &Url, b: &Url) -> bool {
    a.origin() == b.origin()
}

/// The addresses to try for what the user typed: "192.168.1.5:25600" has no
/// scheme, and Komga and Calibre have their catalog at a known path.
fn guesses(text: &str) -> Vec<Url> {
    let text = text.trim();
    let schemes: &[&str] = if text.contains("://") {
        &[""]
    } else {
        &["https://", "http://"]
    };
    let mut found = Vec::new();
    for scheme in schemes {
        let Ok(url) = web::address(&format!("{scheme}{text}")) else {
            continue;
        };
        // A login must not go unprotected over the internet because of a guess.
        if *scheme == "http://" && !at_home(&url) {
            continue;
        }
        found.push(url.clone());
        if url.path() == "/" && url.query().is_none() {
            let known = ["/opds/v1.2/catalog", "/opds"].iter();
            found.extend(known.filter_map(|path| url.join(path).ok()));
        }
    }
    found
}

/// This computer or one in the user's own network.
fn at_home(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback() || ip.is_unique_local(),
        Some(url::Host::Domain(name)) => {
            !name.contains('.') || name.ends_with(".local") || name.ends_with(".lan")
        }
        None => false,
    }
}

impl Library {
    pub(super) fn agent(&self) -> &ureq::Agent {
        self.web.agent.get_or_init(web::agent)
    }

    fn source(&self, id: &str) -> Result<Source, Problem> {
        let saved = self.saved();
        let found = saved
            .sources
            .iter()
            .find(|source| source.id.to_string() == id);
        found.cloned().ok_or(Problem::new("gone"))
    }

    /// The login of a source is for its own server only.
    fn login_for(&self, source: &str, url: &Url) -> Option<Login> {
        let source = self.source(source).ok()?;
        let home = Url::parse(&source.url).ok()?;
        same_place(&home, url).then(|| source.login()).flatten()
    }

    pub(super) fn read(
        &self,
        url: &Url,
        login: Option<&Login>,
        limit: u64,
    ) -> Result<(web::Answer, Vec<u8>), Problem> {
        let mut bytes = Vec::new();
        let answer = web::fetch(self.agent(), url, login, limit, &mut bytes, &mut |_, _| {
            true
        })?;
        Ok((answer, bytes))
    }

    fn feed(&self, url: &Url, login: Option<&Login>) -> Result<Feed, Problem> {
        let (answer, bytes) = self.read(url, login, FEED_LIMIT)?;
        catalog::opds(&answer.url, &bytes).ok_or(Problem::new(if answer.kind.contains("html") {
            "page"
        } else {
            "feed"
        }))
    }

    fn pepper(&self) -> Result<Value, Problem> {
        let mut kept = lock(&self.web.pepper);
        if let Some((_, list)) = kept.as_ref().filter(|(at, _)| at.elapsed() < HOUR) {
            return Ok(list.clone());
        }
        let url = web::address(catalog::PEPPER_LIST)?;
        let (_, bytes) = self.read(&url, None, FEED_LIMIT)?;
        let list: Value = serde_json::from_slice(&bytes).map_err(|_| Problem::new("feed"))?;
        *kept = Some((Instant::now(), list.clone()));
        Ok(list)
    }

    fn found(
        &self,
        source: &str,
        open: Option<&str>,
        search: Option<&str>,
    ) -> Result<Feed, Problem> {
        if source == PEPPER {
            let open = open.filter(|_| search.is_none());
            let mut feed = catalog::pepper(&self.pepper()?, open).ok_or(Problem::new("feed"))?;
            let words = search.unwrap_or_default().to_lowercase();
            feed.entries.retain(|entry| {
                let name = format!("{} {}", entry.title, entry.author).to_lowercase();
                words.split_whitespace().all(|word| name.contains(word))
            });
            return Ok(feed);
        }
        let home = web::address(&self.source(source)?.url)?;
        let ask = |url: &Url| self.feed(url, self.login_for(source, url).as_ref());
        let Some(words) = search else {
            return ask(&open.map_or(Ok(home), web::address)?);
        };
        let template = match ask(&home)?.search {
            Some(Search::Template(template)) => Some(template),
            Some(Search::Description(url)) => {
                let url = web::address(&url)?;
                let login = self.login_for(source, &url);
                let (answer, bytes) = self.read(&url, login.as_ref(), FEED_LIMIT)?;
                catalog::description(&answer.url, &bytes)
            }
            None => None,
        };
        let template = template.ok_or(Problem::new("search"))?;
        ask(&web::address(&catalog::fill(&template, words))?)
    }

    pub(super) fn sources(&self) -> Reply {
        let mut all = vec![json!({ "id": PEPPER, "name": "Pepper&Carrot" })];
        all.extend(self.saved().sources.iter().map(
            |source| json!({ "id": source.id.to_string(), "name": source.name, "url": source.url }),
        ));
        Ok(Answer::Json(json!(all)))
    }

    /// Adds a catalog that answers. `body` has its address and login.
    pub(super) fn add_source(&self, body: &[u8]) -> Reply {
        #[derive(Deserialize)]
        struct Asked {
            url: String,
            user: String,
            password: String,
        }
        let Ok(Asked {
            url,
            user,
            password,
        }) = serde_json::from_slice(body)
        else {
            return crate::route::refuse("Bad request");
        };
        let login = (!user.is_empty() || !password.is_empty()).then_some(Login { user, password });
        // Of several addresses tried, the reason that says most is told.
        let weight = |problem: &Problem| match problem.problem {
            "login" => 3,
            "page" | "feed" => 2,
            "network" => 0,
            _ => 1,
        };
        let mut problem = None;
        let mut silent = None;
        for url in guesses(&url) {
            // Nobody answered there; another path will not change that.
            if silent.as_ref().is_some_and(|other| same_place(other, &url)) {
                continue;
            }
            match self.feed(&url, login.as_ref()) {
                Ok(feed) => return self.keep_source(&url, &feed.title, login.as_ref()),
                Err(error) => {
                    if error.problem == "network" {
                        silent = Some(url);
                    }
                    if problem
                        .as_ref()
                        .is_none_or(|old| weight(&error) > weight(old))
                    {
                        problem = Some(error);
                    }
                }
            }
        }
        let problem = problem.unwrap_or(Problem::new("address"));
        Ok(Answer::Json(json!(problem)))
    }

    fn keep_source(&self, url: &Url, title: &str, login: Option<&Login>) -> Reply {
        let sealed = login.map(|login| {
            let text = serde_json::to_vec(login)?;
            crate::sealed::close(&text).map(|sealed| BASE64_STANDARD.encode(sealed))
        });
        let login = sealed.transpose().map_err(crate::route::failed)?;
        let host = url.host_str().unwrap_or_default();
        let mut saved = self.saved();
        // The same address once more, such as with a new password.
        let old = saved
            .sources
            .iter()
            .position(|source| source.url == url.as_str());
        let id = old.map_or_else(
            || {
                saved
                    .sources
                    .iter()
                    .map(|source| source.id)
                    .max()
                    .unwrap_or(0)
                    + 1
            },
            |at| saved.sources[at].id,
        );
        let source = Source {
            id,
            name: if title.is_empty() {
                host.into()
            } else {
                title.into()
            },
            url: url.to_string(),
            login,
        };
        match old {
            Some(at) => saved.sources[at] = source,
            None => saved.sources.push(source),
        }
        self.store(&saved)?;
        Ok(Answer::Json(json!({ "id": id.to_string() })))
    }

    /// Forgets a catalog. What was downloaded from it stays on the shelf.
    pub(super) fn remove_source(&self, id: &str) -> Reply {
        let mut saved = self.saved();
        saved.sources.retain(|source| source.id.to_string() != id);
        let own = origin(id, "");
        saved.origins.retain(|key, _| !key.starts_with(&own));
        self.store(&saved)?;
        Ok(Answer::Json(json!(null)))
    }

    pub(super) fn browse(&self, source: &str, open: Option<&str>, search: Option<&str>) -> Reply {
        Ok(Answer::Json(match self.found(source, open, search) {
            Ok(mut feed) => {
                let saved = self.saved();
                for entry in &mut feed.entries {
                    let get = entry.get.as_deref();
                    entry.path = get.and_then(|get| on_shelf(&saved, source, get));
                }
                json!(feed)
            }
            Err(problem) => json!(problem),
        }))
    }

    /// A small cover from a catalog.
    pub(super) fn picture(&self, source: &str, url: &str) -> Reply {
        if let Some(small) = lock(&self.web.pictures).get(url) {
            return Ok(Answer::Bytes("image/jpeg", small.clone()));
        }
        let wrong = |problem: Problem| (502, format!("{} {}", problem.problem, problem.detail));
        let at = web::address(url).map_err(wrong)?;
        let login = self.login_for(source, &at);
        let (_, bytes) = self
            .read(&at, login.as_ref(), PICTURE_LIMIT)
            .map_err(wrong)?;
        let small = thumbnail(&bytes).map_err(|error| (502, error.to_string()))?;
        let mut pictures = lock(&self.web.pictures);
        if pictures.len() >= PICTURES {
            pictures.clear();
        }
        pictures.insert(url.into(), small.clone());
        Ok(Answer::Bytes("image/jpeg", small))
    }

    /// Puts a chapter in the queue. Without a source `get` is the address of a file.
    pub(super) fn download(
        self: &Arc<Self>,
        source: &str,
        get: &str,
        series: &str,
        chapter: &str,
    ) -> Reply {
        self.folder()?;
        let mut queue = lock(&self.web.queue);
        let same = |d: &&Download| {
            d.source == source && d.get == get && matches!(d.state, State::Waiting | State::Running)
        };
        if let Some(there) = queue.downloads.iter().find(same) {
            return Ok(Answer::Json(json!({ "id": there.id })));
        }
        queue.last += 1;
        let id = queue.last;
        // One that failed or was removed from the shelf is tried again.
        queue
            .downloads
            .retain(|d| d.source != source || d.get != get);
        queue.downloads.push(Download {
            id,
            source: source.into(),
            get: get.into(),
            series: series.into(),
            chapter: chapter.into(),
            state: State::Waiting,
            received: 0,
            total: 0,
            problem: None,
            path: None,
        });
        if !queue.working {
            queue.working = true;
            let library = Arc::clone(self);
            thread::spawn(move || library.work());
        }
        Ok(Answer::Json(json!({ "id": id })))
    }

    pub(super) fn downloads(&self) -> Reply {
        Ok(Answer::Json(json!(lock(&self.web.queue).downloads)))
    }

    /// Stops a download, or takes one that is over off the list.
    pub(super) fn cancel(&self, id: &str) -> Reply {
        let mut queue = lock(&self.web.queue);
        queue.downloads.retain_mut(|download| {
            if download.id.to_string() != id {
                return true;
            }
            let running = download.state == State::Running;
            download.state = State::Cancelled;
            // The worker takes it off when it has stopped.
            running
        });
        Ok(Answer::Json(json!(null)))
    }

    /// Changes one download. False when it was cancelled.
    fn note(&self, id: u32, change: impl FnOnce(&mut Download)) -> bool {
        let mut queue = lock(&self.web.queue);
        let found = queue
            .downloads
            .iter_mut()
            .find(|download| download.id == id);
        found.is_some_and(|download| {
            let on = download.state != State::Cancelled;
            if on {
                change(download);
            }
            on
        })
    }

    fn work(&self) {
        loop {
            let next = {
                let mut queue = lock(&self.web.queue);
                queue.downloads.retain(|d| d.state != State::Cancelled);
                let waiting = queue
                    .downloads
                    .iter_mut()
                    .find(|d| d.state == State::Waiting);
                let Some(next) = waiting else {
                    queue.working = false;
                    return;
                };
                next.state = State::Running;
                next.clone()
            };
            let outcome = self.bring(&next);
            self.note(next.id, |download| match outcome {
                Ok(path) => {
                    download.state = State::Done;
                    download.path = Some(path);
                }
                Err(problem) => {
                    download.state = State::Failed;
                    download.problem = Some(problem);
                }
            });
        }
    }

    fn bring(&self, wanted: &Download) -> Result<String, Problem> {
        let folder = self.folder().map_err(|_| Problem::new("folder"))?;
        let staged = Staged::new(&folder)?;
        let mut chapter = wanted.chapter.clone();
        let mut go_on = |received, total| {
            self.note(wanted.id, |download| {
                (download.received, download.total) = (received, total);
            })
        };
        if wanted.source == PEPPER {
            let pages = catalog::pepper_pages(&self.pepper()?, &wanted.get);
            let pages = pages.ok_or(Problem::new("gone"))?;
            for (at, page) in pages.iter().enumerate() {
                let extension = page.rsplit_once('.').map_or("", |(_, extension)| extension);
                let place = staged
                    .page(at + 1, extension)
                    .ok_or(Problem::new("format"))?;
                let mut file = fs::File::create(place)?;
                web::fetch(
                    self.agent(),
                    &web::address(page)?,
                    None,
                    PICTURE_LIMIT,
                    &mut file,
                    &mut |_, _| go_on(at as u64, pages.len() as u64),
                )?;
            }
        } else {
            let url = web::address(&wanted.get)?;
            let login = self.login_for(&wanted.source, &url);
            let mut file = fs::File::create(staged.archive())?;
            let answer = web::fetch(
                self.agent(),
                &url,
                login.as_ref(),
                FILE_LIMIT,
                &mut file,
                &mut go_on,
            )?;
            drop(file);
            kind_of(&staged.archive())?;
            if chapter.is_empty() {
                chapter = answer.name.unwrap_or_else(|| last_part(&answer.url));
                if super::is_archive(&chapter)
                    && let Some((stem, _)) = chapter.rsplit_once('.')
                {
                    chapter = stem.to_string();
                }
            }
        }
        // The last moment to cancel.
        if !self.note(wanted.id, |_| {}) {
            return Err(Problem::new("cancelled"));
        }
        let series = if wanted.series.trim().is_empty() {
            &chapter
        } else {
            &wanted.series
        };
        let place = staged.keep(series, &chapter)?;
        let mut saved = self.saved();
        saved
            .origins
            .insert(origin(&wanted.source, &wanted.get), place.clone());
        self.store(&saved)
            .map_err(|(_, why)| Problem::with("disk", why))?;
        Ok(relative(&folder, &place))
    }
}

/// The file name in an address, "Chapter 1.cbz" for ".../Chapter%201.cbz".
fn last_part(url: &Url) -> String {
    let last = url
        .path()
        .rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or("Comic");
    let query = format!("n={}", last.replace('+', "%2B").replace('&', "%26"));
    let decoded = url::form_urlencoded::parse(query.as_bytes()).next();
    decoded.map_or(last.into(), |(_, name)| name.into_owned())
}

/// Where a chapter that was downloaded is, if it still is there.
fn on_shelf(saved: &Saved, source: &str, get: &str) -> Option<String> {
    let place = saved.origins.get(&origin(source, get))?;
    let folder = saved.folder.as_ref()?;
    (place.starts_with(folder) && place.exists()).then(|| relative(folder, place))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{cbz, json as value, library, page, post, shelf};
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

    /// Status, content type and body of a path.
    type Site = HashMap<&'static str, (u16, &'static str, Vec<u8>)>;

    /// A server on this computer. Hears "path" or "path login" of each request.
    fn serve(site: Site) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&heard);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 4096];
                while !request.starts_with(b"\x16")
                    && !request.windows(4).any(|end| end == b"\r\n\r\n")
                {
                    match stream.read(&mut buffer) {
                        Ok(n) if n > 0 => request.extend(&buffer[..n]),
                        _ => break,
                    }
                }
                // The app tries HTTPS first; this server speaks none.
                if request.first() == Some(&0x16) {
                    continue;
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let path = request.split(' ').nth(1).unwrap_or_default().to_string();
                let login = request.lines().find_map(|line| {
                    line.strip_prefix("authorization: ")
                        .or(line.strip_prefix("Authorization: "))
                });
                lock(&log).push(
                    [Some(path.as_str()), login]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" "),
                );
                let none = (404, "text/plain", Vec::new());
                let (status, kind, body) = site.get(path.as_str()).unwrap_or(&none);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(body);
            }
        });
        (host, heard)
    }

    fn ask(library: &Arc<Library>, action: &str, query: &[(&str, &str)]) -> Value {
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(query)
            .finish();
        value(library.handle("POST", action, &query, b""))
    }

    /// Waits until every download is over.
    fn downloads(library: &Arc<Library>) -> Value {
        for _ in 0..1000 {
            if !lock(&library.web.queue).working {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        ask(library, "/downloads", &[])
    }

    fn feed(inside: &str) -> Vec<u8> {
        format!("<feed><title>Home</title>{inside}</feed>").into_bytes()
    }

    const ATOM: &str = "application/atom+xml;profile=opds-catalog";

    #[test]
    fn a_catalog_is_added_searched_and_downloaded_from() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("comics")).unwrap();
        let library = library(home.path());
        value(library.handle("POST", "/choose", "", b""));
        let (elsewhere, elsewhere_heard) = serve(HashMap::from([(
            "/cover.png",
            (200, "image/png", page(600, 900)),
        )]));
        let acquisition = "http://opds-spec.org/acquisition";
        let (host, heard) = serve(HashMap::from([
            ("/", (200, "text/html", b"<html>".to_vec())),
            (
                "/opds/v1.2/catalog",
                (
                    200,
                    ATOM,
                    feed(
                        "<link rel='search' type='application/atom+xml' href='/find?q={searchTerms}'/>",
                    ),
                ),
            ),
            (
                "/find?q=moon%20light",
                (
                    200,
                    ATOM,
                    feed(&format!(
                        "<entry><title>Moon light</title><link rel='http://opds-spec.org/image' href='http://{elsewhere}/cover.png'/>\
                     <link rel='subsection' type='application/atom+xml' href='/moon'/></entry>"
                    )),
                ),
            ),
            (
                "/moon",
                (
                    200,
                    ATOM,
                    feed(&format!(
                        "<entry><title>Chapter 1</title><link rel='{acquisition}' type='application/zip' href='/1'/></entry>\
                     <entry><title>Chapter 2</title><link rel='{acquisition}' type='application/zip' href='/2'/></entry>"
                    )),
                ),
            ),
            (
                "/1",
                (200, "application/zip", cbz(&[("1.png", &page(4, 4))])),
            ),
            (
                "/2",
                (200, "application/zip", cbz(&[("mimetype", b"epub")])),
            ),
        ]));

        let login = json!({ "url": host, "user": "me", "password": "se:cret" }).to_string();
        let added = value(library.handle("POST", "/source", "", login.as_bytes()));
        assert_eq!(added, json!({ "id": "1" }));
        let kept = fs::read_to_string(home.path().join("library.json")).unwrap();
        assert!(!kept.contains("se:cret") && !kept.contains("password"));
        let sources = ask(&library, "/sources", &[]);
        assert_eq!(sources[1]["name"], "Home");
        assert_eq!(
            sources[1]["url"],
            format!("http://{host}/opds/v1.2/catalog")
        );

        // A fresh start reads the login again.
        let library = super::super::tests::library(home.path());
        let found = ask(
            &library,
            "/browse",
            &[("source", "1"), ("search", "moon light")],
        );
        let series = &found["entries"][0];
        assert_eq!(series["title"], "Moon light");
        let cover = library.handle(
            "GET",
            "/picture",
            &format!("source=1&url=http://{elsewhere}/cover.png"),
            b"",
        );
        let Ok(Answer::Bytes("image/jpeg", _)) = cover else {
            panic!("no cover");
        };
        let open = series["open"].as_str().unwrap();
        let moon = |library| ask(library, "/browse", &[("source", "1"), ("open", open)]);
        for entry in moon(&library)["entries"].as_array().unwrap() {
            assert_eq!(entry["path"], Value::Null);
            let get = entry["get"].as_str().unwrap();
            let chapter = entry["title"].as_str().unwrap();
            ask(
                &library,
                "/download",
                &[
                    ("source", "1"),
                    ("get", get),
                    ("series", "Moon: light"),
                    ("chapter", chapter),
                ],
            );
        }
        let over = downloads(&library);
        assert_eq!([&over[0]["state"], &over[1]["state"]], ["done", "failed"]);
        assert_eq!(over[0]["path"], "Moon_ light/Chapter 1.cbz");
        assert_eq!(over[1]["problem"]["problem"], "format");
        assert_eq!(shelf(&library), ["Moon_ light: Chapter 1 (null)"]);
        assert_eq!(
            moon(&library)["entries"][0]["path"],
            "Moon_ light/Chapter 1.cbz"
        );
        // Only what is whole is left in the folder.
        assert_eq!(fs::read_dir(home.path().join("comics")).unwrap().count(), 1);

        // The login went to its own server with every request, and to no other.
        let basic = format!(" Basic {}", BASE64_STANDARD.encode("me:se:cret"));
        assert!(
            lock(&heard).iter().all(|request| request.ends_with(&basic)),
            "{heard:?}"
        );
        assert_eq!(*lock(&elsewhere_heard), ["/cover.png"]);

        ask(&library, "/unsource", &[("source", "1")]);
        assert_eq!(ask(&library, "/sources", &[]).as_array().unwrap().len(), 1);
        assert_eq!(moon(&library)["problem"], "gone");
        assert_eq!(shelf(&library).len(), 1);
    }

    #[test]
    fn a_link_must_lead_to_a_comic() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("comics")).unwrap();
        let library = library(home.path());
        assert_eq!(
            library
                .download("", "http://x/", "", "")
                .err()
                .map(|(status, _)| status),
            Some(404)
        );
        value(library.handle("POST", "/choose", "", b""));
        let (host, _) = serve(HashMap::from([
            (
                "/%E7%AC%AC1%E8%A9%B1.cbz",
                (200, "", cbz(&[("1.png", b"x")])),
            ),
            ("/read", (200, "text/html", b" <!doctype html>".to_vec())),
            ("/a.cbr", (200, "", b"Rar!\x1a".to_vec())),
            ("/private", (401, "", Vec::new())),
        ]));
        for path in [
            "/%E7%AC%AC1%E8%A9%B1.cbz",
            "/read",
            "/a.cbr",
            "/private",
            "/none",
        ] {
            ask(
                &library,
                "/download",
                &[("get", &format!("http://{host}{path}"))],
            );
        }
        ask(
            &library,
            "/download",
            &[("get", "file:///C:/Windows/win.ini")],
        );
        let over = downloads(&library);
        let told: Vec<_> = over
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["problem"]["problem"].as_str().unwrap_or("fine"))
            .collect();
        assert_eq!(told, ["fine", "page", "rar", "login", "gone", "address"]);
        assert_eq!(over[0]["path"], "第1話/第1話.cbz");
        assert_eq!(fs::read_dir(home.path().join("comics")).unwrap().count(), 1);
        for download in over.as_array().unwrap() {
            ask(&library, "/cancel", &[("id", &download["id"].to_string())]);
        }
        assert_eq!(downloads(&library), json!([]));
    }

    #[test]
    fn a_download_can_be_cancelled() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("comics")).unwrap();
        let library = library(home.path());
        value(library.handle("POST", "/choose", "", b""));
        // Takes the request and never answers.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let get = format!("http://{}/1.cbz", listener.local_addr().unwrap());
        let id = ask(&library, "/download", &[("get", &get)])["id"].to_string();
        let _held = listener.accept().unwrap();
        let since = Instant::now();
        ask(&library, "/cancel", &[("id", &id)]);
        assert_eq!(downloads(&library), json!([]));
        assert!(since.elapsed() < Duration::from_secs(5));
        assert_eq!(fs::read_dir(home.path().join("comics")).unwrap().count(), 0);
    }

    #[test]
    fn an_address_that_is_no_catalog_says_why() {
        let home = tempfile::tempdir().unwrap();
        let library = library(home.path());
        let (host, _) = serve(HashMap::from([(
            "/",
            (200, "text/html", b"<html>".to_vec()),
        )]));
        let (closed, _) = serve(HashMap::from([
            ("/", (200, "text/html", Vec::new())),
            ("/opds", (401, "", Vec::new())),
        ]));
        for (url, problem) in [
            (host, "page"),
            (closed, "login"),
            ("ftp://a/".into(), "address"),
            (" ".into(), "address"),
        ] {
            let body = json!({ "url": url, "user": "", "password": "" }).to_string();
            let reply = value(library.handle("POST", "/source", "", body.as_bytes()));
            assert_eq!(reply["problem"], problem, "{url}");
        }
        assert_eq!(ask(&library, "/sources", &[]).as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_login_is_not_sent_unprotected_over_the_internet() {
        let tried = |text| {
            guesses(text)
                .iter()
                .map(|url| url.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            tried("books.example.org/opds"),
            ["https://books.example.org/opds"]
        );
        assert_eq!(
            tried("nas:8080/opds"),
            ["https://nas:8080/opds", "http://nas:8080/opds"]
        );
        assert_eq!(tried("192.168.1.5").len(), 6);
        assert_eq!(tried("8.8.8.8").len(), 3);
        assert_eq!(
            tried("http://books.example.org/x"),
            ["http://books.example.org/x"]
        );
    }

    #[test]
    #[ignore = "asks peppercarrot.com"]
    fn pepper_and_carrot_comes_from_its_site() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("comics")).unwrap();
        let library = library(home.path());
        value(library.handle("POST", "/choose", "", b""));
        let found = ask(
            &library,
            "/browse",
            &[("source", PEPPER), ("search", "pepper 日本語")],
        );
        assert_eq!(found["entries"].as_array().unwrap().len(), 1);
        let chapters = ask(&library, "/browse", &[("source", PEPPER), ("open", "ja")]);
        let first = &chapters["entries"][0];
        ask(
            &library,
            "/download",
            &[
                ("source", PEPPER),
                ("get", first["get"].as_str().unwrap()),
                ("series", chapters["title"].as_str().unwrap()),
                ("chapter", first["title"].as_str().unwrap()),
            ],
        );
        assert_eq!(downloads(&library)[0]["state"], "done");
        assert_eq!(
            shelf(&library),
            ["Pepper&Carrot (日本語): 01 Potion of Flight (5)"]
        );
        assert!(
            post(
                &library,
                "/files",
                "Pepper&Carrot (日本語)/01 Potion of Flight"
            )
            .is_ok()
        );
    }
}
