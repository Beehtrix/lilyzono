//! Where comics are found: OPDS 1.2 catalogs, which Komga, Kavita and Calibre
//! serve and the user adds, and Pepper&Carrot, a webcomic under a free license.
//! Only parsing is here; download.rs asks the servers.

use natord::compare_ignore_case;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use url::Url;

pub const PEPPER: &str = "pepper";
pub const PEPPER_LIST: &str = "https://www.peppercarrot.com/0_sources/episodes-v1.json";
/// The languages one would translate from, as the site calls them.
const PEPPER_LANGUAGES: [(&str, &str); 4] = [
    ("ja", "日本語"),
    ("cn", "中文"),
    ("kr", "한국어"),
    ("en", "English"),
];

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Feed {
    pub title: String,
    pub entries: Vec<Entry>,
    /// The address of the rest of the list.
    pub next: Option<String>,
    /// How many there are in all, when the server says so.
    pub total: Option<usize>,
    #[serde(skip)]
    pub search: Option<Search>,
}

/// A series to open, a chapter to download, or both.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Entry {
    pub title: String,
    pub author: String,
    pub cover: Option<String>,
    pub count: Option<usize>,
    pub open: Option<String>,
    pub get: Option<String>,
    /// There is only a format Studio does not open, such as CBR or EPUB.
    pub unsupported: bool,
    /// Where it is on the shelf after it was downloaded.
    pub path: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Search {
    /// An address with {searchTerms}.
    Template(String),
    /// A description that holds the address.
    Description(String),
}

fn web_address(base: &Url, href: &str) -> Option<String> {
    let url = base.join(href.trim()).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.into())
}

/// `join` would escape the braces of {searchTerms}.
fn template(base: &Url, href: &str) -> Option<String> {
    const MARK: &str = "lilyzono-search-terms";
    let address = web_address(base, &href.replace("{searchTerms}", MARK))?;
    address
        .contains(MARK)
        .then(|| address.replace(MARK, "{searchTerms}"))
}

/// The address that searches for `words`. Other parameters are optional and left empty.
pub fn fill(template: &str, words: &str) -> String {
    let words: String = url::form_urlencoded::byte_serialize(words.as_bytes()).collect();
    // A "+" in a path would be a plus.
    let mut rest = template.replace("{searchTerms}", &words.replace('+', "%20"));
    for (open, close) in [("{", "}"), ("%7B", "%7D")] {
        while let Some(from) = rest.find(open) {
            let Some(length) = rest[from..].find(close) else {
                break;
            };
            rest.replace_range(from..from + length + close.len(), "");
        }
    }
    rest
}

fn text_of(node: roxmltree::Node<'_, '_>, name: &str) -> String {
    let found = node
        .children()
        .find(|child| child.tag_name().name() == name);
    let text: String = found.map_or(String::new(), |child| {
        child
            .descendants()
            .filter_map(|n| n.text().filter(|_| n.is_text()))
            .collect()
    });
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 2 for what Studio opens best, 1 for a PDF, 0 for what it does not open.
fn use_of(kind: &str, address: &str) -> u8 {
    let path = Url::parse(address).map_or(String::new(), |url| url.path().to_lowercase());
    match kind.split(';').next().unwrap_or_default().trim() {
        "application/vnd.comicbook+zip"
        | "application/x-cbz"
        | "application/zip"
        | "application/x-zip-compressed" => 2,
        "application/pdf" => 1,
        "" | "application/octet-stream" if path.ends_with(".cbz") || path.ends_with(".zip") => 2,
        "" | "application/octet-stream" if path.ends_with(".pdf") => 1,
        _ => 0,
    }
}

fn entry(base: &Url, node: roxmltree::Node<'_, '_>) -> Option<Entry> {
    let mut entry = Entry {
        title: text_of(node, "title"),
        ..Entry::default()
    };
    if let Some(author) = node.children().find(|n| n.tag_name().name() == "author") {
        entry.author = text_of(author, "name");
    }
    let (mut best, mut offered) = (0, false);
    for link in node.children().filter(|n| n.tag_name().name() == "link") {
        let value = |name| link.attribute(name).unwrap_or_default();
        let (rel, kind) = (value("rel"), value("type"));
        let Some(href) = link
            .attribute("href")
            .and_then(|href| web_address(base, href))
        else {
            continue;
        };
        if let Some(way) = rel.strip_prefix("http://opds-spec.org/acquisition") {
            // Not what has to be bought or borrowed first.
            if matches!(way, "" | "/open-access") {
                offered = true;
                let good = use_of(kind, &href);
                if good > best {
                    best = good;
                    entry.get = Some(href);
                }
            }
        } else if rel.contains("opds-spec.org/image") || rel.starts_with("x-stanza-cover-image") {
            // The small one is enough.
            if entry.cover.is_none() || rel.ends_with("thumbnail") {
                entry.cover = Some(href);
            }
        } else if kind.starts_with("application/atom+xml")
            && !kind.contains("type=entry")
            && !matches!(rel, "self" | "start" | "up" | "search")
            && entry.open.is_none()
        {
            entry.count = link
                .attributes()
                .find(|a| matches!(a.name(), "count" | "numberOfItems"))
                .and_then(|a| a.value().parse().ok());
            entry.open = Some(href);
        }
    }
    entry.unsupported = offered && entry.get.is_none();
    (!entry.title.is_empty() && (offered || entry.open.is_some())).then_some(entry)
}

/// An OPDS 1.x feed. None when it is something else, such as a web page.
pub fn opds(base: &Url, bytes: &[u8]) -> Option<Feed> {
    let text = String::from_utf8_lossy(bytes);
    let document = roxmltree::Document::parse(text.trim_start_matches('\u{feff}')).ok()?;
    let root = document.root_element();
    if root.tag_name().name() != "feed" {
        return None;
    }
    let mut feed = Feed {
        title: text_of(root, "title"),
        total: text_of(root, "totalResults").parse().ok(),
        ..Feed::default()
    };
    for link in root.children().filter(|n| n.tag_name().name() == "link") {
        let href = link.attribute("href").unwrap_or_default();
        match link.attribute("rel") {
            Some("next") => feed.next = web_address(base, href),
            Some("search") => {
                if let Some(template) = template(base, href) {
                    feed.search = Some(Search::Template(template));
                } else if feed.search.is_none() {
                    feed.search = web_address(base, href).map(Search::Description);
                }
            }
            _ => {}
        }
    }
    feed.entries = root
        .children()
        .filter(|n| n.tag_name().name() == "entry")
        .filter_map(|node| entry(base, node))
        .collect();
    Some(feed)
}

/// The address with {searchTerms} in an OpenSearch description.
pub fn description(base: &Url, bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let document = roxmltree::Document::parse(text.trim_start_matches('\u{feff}')).ok()?;
    let addresses = document
        .descendants()
        .filter(|n| n.tag_name().name() == "Url");
    let feeds = addresses.filter(|n| {
        n.attribute("type")
            .is_some_and(|kind| kind.starts_with("application/atom+xml"))
    });
    feeds
        .filter_map(|n| template(base, n.attribute("template")?))
        .next()
}

type Episodes = Vec<Episode>;

#[derive(serde::Deserialize)]
struct Episode {
    name: String,
    pages: BTreeMap<String, String>,
    translated_languages: Vec<String>,
}

fn episodes(list: &Value) -> Option<Episodes> {
    serde::Deserialize::deserialize(list).ok()
}

/// Names from the list go into addresses.
fn plain(name: &str) -> bool {
    !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn pepper_picture(episode: &str, file: &str) -> String {
    format!("https://www.peppercarrot.com/0_sources/{episode}/low-res/{file}")
}

/// Pepper&Carrot in each language, or with `open` the episodes in one.
pub fn pepper(list: &Value, open: Option<&str>) -> Option<Feed> {
    let episodes = episodes(list)?;
    let name = |language: &str| format!("Pepper&Carrot ({language})");
    let cover = |episode: &Episode| {
        let file = episode.pages.get("cover")?;
        (plain(&episode.name) && plain(file)).then(|| pepper_picture(&episode.name, file))
    };
    let told_in = |code: &str| {
        let code = code.to_string();
        episodes
            .iter()
            .filter(move |episode| episode.translated_languages.contains(&code))
    };
    let author = "David Revoy, CC BY 4.0";
    let Some(open) = open else {
        let entries = PEPPER_LANGUAGES.map(|(code, language)| Entry {
            title: name(language),
            author: author.into(),
            cover: episodes.first().and_then(cover),
            count: Some(told_in(code).count()),
            open: Some(code.into()),
            ..Entry::default()
        });
        return Some(Feed {
            title: "Pepper&Carrot".into(),
            entries: entries.into(),
            ..Feed::default()
        });
    };
    let (code, language) = PEPPER_LANGUAGES.iter().find(|(code, _)| *code == open)?;
    let entries: Vec<_> = told_in(code)
        .map(|episode| Entry {
            // "ep01_Potion-of-Flight"
            title: episode
                .name
                .trim_start_matches("ep")
                .replace(['_', '-'], " "),
            author: author.into(),
            cover: cover(episode),
            get: Some(format!("{}/{code}", episode.name)),
            ..Entry::default()
        })
        .collect();
    Some(Feed {
        title: name(language),
        total: Some(entries.len()),
        entries,
        ..Feed::default()
    })
}

/// The pages of `get`, "ep01_Potion-of-Flight/ja", in reading order.
pub fn pepper_pages(list: &Value, get: &str) -> Option<Vec<String>> {
    let (name, code) = get.split_once('/')?;
    PEPPER_LANGUAGES.iter().find(|(known, _)| *known == code)?;
    let episodes = episodes(list)?;
    let episode = episodes.iter().find(|episode| episode.name == name)?;
    // The title is page 0 and the credits the last. The cover is a wide picture without words.
    let mut files: Vec<_> = episode
        .pages
        .iter()
        .filter(|(kind, _)| *kind != "cover")
        .map(|(_, file)| file.as_str())
        .collect();
    files.sort_by(|a, b| compare_ignore_case(a, b));
    if !plain(name) || !files.iter().all(|file| plain(file)) {
        return None;
    }
    let pages = files
        .iter()
        .map(|file| pepper_picture(name, &format!("{code}_{file}")));
    Some(pages.collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> Url {
        Url::parse("http://192.168.1.5:25600/opds/v1.2/catalog").unwrap()
    }

    #[test]
    fn a_catalog_gives_series_chapters_and_the_search() {
        let feed = opds(
            &base(),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:thr="http://purl.org/syndication/thread/1.0"
  xmlns:os="http://a9.com/-/spec/opensearch/1.1/">
 <title>All  series</title><os:totalResults>41</os:totalResults>
 <link rel="self" href="/opds/v1.2/series" type="application/atom+xml"/>
 <link rel="next" href="/opds/v1.2/series?page=1" type="application/atom+xml"/>
 <link rel="search" href="search" type="application/opensearchdescription+xml"/>
 <entry><title>月 &amp; 花</title><author><name>作者</name></author>
  <link rel="http://opds-spec.org/image" href="big.jpg" type="image/jpeg"/>
  <link rel="http://opds-spec.org/image/thumbnail" href="/small.jpg" type="image/jpeg"/>
  <link rel="subsection" href="series/7" thr:count="12" type="application/atom+xml;profile=opds-catalog;kind=acquisition"/></entry>
 <entry><title>Chapter 1</title>
  <link rel="alternate" href="/book/1" type="application/atom+xml;type=entry;profile=opds-catalog"/>
  <link rel="http://opds-spec.org/acquisition" href="/1.pdf" type="application/pdf"/>
  <link rel="http://opds-spec.org/acquisition" href="/1/file" type="application/vnd.comicbook+zip"/></entry>
 <entry><title>Chapter 2</title>
  <link rel="http://opds-spec.org/acquisition" href="/2.cbr" type="application/vnd.comicbook-rar"/></entry>
 <entry><title>Shop</title>
  <link rel="http://opds-spec.org/acquisition/buy" href="/3.cbz" type="application/x-cbz"/></entry>
 <entry><title>Script</title>
  <link rel="http://opds-spec.org/acquisition" href="javascript:alert(1)" type="application/x-cbz"/></entry>
</feed>"#.as_bytes(),
        )
        .unwrap();
        let at = |path: &str| Some(format!("http://192.168.1.5:25600{path}"));
        assert_eq!((feed.title.as_str(), feed.total), ("All series", Some(41)));
        assert_eq!(feed.next, at("/opds/v1.2/series?page=1"));
        assert_eq!(
            feed.search,
            at("/opds/v1.2/search").map(Search::Description)
        );
        assert_eq!(
            feed.entries,
            [
                Entry {
                    title: "月 & 花".into(),
                    author: "作者".into(),
                    cover: at("/small.jpg"),
                    count: Some(12),
                    open: at("/opds/v1.2/series/7"),
                    ..Entry::default()
                },
                Entry {
                    title: "Chapter 1".into(),
                    get: at("/1/file"),
                    ..Entry::default()
                },
                Entry {
                    title: "Chapter 2".into(),
                    unsupported: true,
                    ..Entry::default()
                },
            ]
        );
    }

    #[test]
    fn other_documents_are_not_a_catalog() {
        for text in [
            "<html><body>Hi</body></html>",
            "<!DOCTYPE html><p>",
            "{}",
            "",
        ] {
            assert_eq!(opds(&base(), text.as_bytes()), None, "{text}");
        }
    }

    #[test]
    fn the_search_address_is_filled_in() {
        let found = description(
            &base(),
            br#"<OpenSearchDescription xmlns="http://a9.com/-/spec/opensearch/1.1/">
 <Url type="text/html" template="/web?q={searchTerms}"/>
 <Url type="application/atom+xml;profile=opds-catalog" template="/opds/v1.2/series?search={searchTerms}&amp;page={startPage?}"/>
</OpenSearchDescription>"#,
        )
        .unwrap();
        assert_eq!(
            fill(&found, "Ánh trăng & 2+"),
            "http://192.168.1.5:25600/opds/v1.2/series?search=%C3%81nh%20tr%C4%83ng%20%26%202%2B&page="
        );
        let feed = br#"<feed><link rel="search" type="application/atom+xml" href="find/{searchTerms}"/></feed>"#;
        assert_eq!(
            opds(&base(), feed).unwrap().search,
            Some(Search::Template(
                "http://192.168.1.5:25600/opds/v1.2/find/{searchTerms}".into()
            ))
        );
    }

    #[test]
    fn pepper_and_carrot_is_listed_by_language() {
        let list = json!([
            { "name": "ep01_Potion-of-Flight", "total_pages": 3, "translated_languages": ["en", "ja"], "pages": {
                "1": "P_E01P01.jpg", "10": "P_E01P10.jpg", "2": "P_E01P02.gif",
                "cover": "P_E01.jpg", "credits": "P_E01P11.jpg", "title": "P_E01P00.jpg" } },
            { "name": "ep02_Rainbow-potions", "translated_languages": ["en"], "pages": { "1": "../x.jpg" } },
        ]);
        let feed = pepper(&list, None).unwrap();
        let counts = feed.entries.iter().map(|e| e.count.unwrap());
        assert_eq!(counts.collect::<Vec<_>>(), [1, 0, 0, 2]);
        let feed = pepper(&list, Some("ja")).unwrap();
        assert_eq!(feed.title, "Pepper&Carrot (日本語)");
        assert_eq!(feed.entries[0].title, "01 Potion of Flight");
        let get = feed.entries[0].get.as_deref().unwrap();
        let pages = pepper_pages(&list, get).unwrap();
        let names: Vec<_> = pages
            .iter()
            .map(|p| p.rsplit_once('/').unwrap().1)
            .collect();
        assert_eq!(
            names,
            [
                "ja_P_E01P00.jpg",
                "ja_P_E01P01.jpg",
                "ja_P_E01P02.gif",
                "ja_P_E01P10.jpg",
                "ja_P_E01P11.jpg"
            ]
        );
        assert!(
            pages[0].starts_with(
                "https://www.peppercarrot.com/0_sources/ep01_Potion-of-Flight/low-res/"
            )
        );
        for bad in [
            "ep02_Rainbow-potions/en",
            "ep01_Potion-of-Flight/xx",
            "../ja",
            "x",
        ] {
            assert_eq!(pepper_pages(&list, bad), None, "{bad}");
        }
        assert_eq!(pepper(&list, Some("xx")), None);
        assert_eq!(pepper(&json!({}), None), None);
    }
}
