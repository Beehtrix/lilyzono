//! Tells about a comic and where its publisher lets people read it. Facts and
//! addresses come from MangaDex and AniList, the summary from Wikipedia. No
//! chapter, page or cover is taken from them, and of the addresses only those of
//! publishers and shops are passed on (OFFICIAL), whatever else is listed.

use super::{
    Library, anilist,
    web::{self, Problem},
};
use crate::route::{Answer, Reply};
use serde::Serialize;
use serde_json::{Value, json};
use std::{cmp::Ordering, collections::HashSet, thread};
use url::Url;

const API: &str = "https://api.mangadex.org";
const LIMIT: u64 = 16 * 1024 * 1024;
const FOUND: usize = 20;
/// What the service gives at once, and how often it is asked for more.
const PART: usize = 500;
const PARTS: usize = 4;

/// Publishers, their magazines, and shops, with all their subdomains. A site
/// where anybody can post chapters of others does not belong here.
const OFFICIAL: &[&str] = &[
    "123hon.com",
    "ac.qq.com",
    "alpha-manga.com",
    "alphapolis.co.jp",
    "amazon.co.jp",
    "azuki.co",
    "bigcomicbros.net",
    "bigcomics.jp",
    "bookwalker.com",
    "bookwalker.jp",
    "championcross.jp",
    "comic-action.com",
    "comic-boost.com",
    "comic-days.com",
    "comic-earthstar.com",
    "comic-fuz.com",
    "comic-gardo.com",
    "comic-growl.com",
    "comic-meteor.jp",
    "comic-ryu.jp",
    "comic-trail.com",
    "comic-valkyrie.com",
    "comic-walker.com",
    "comic-zenon.com",
    "comic.naver.com",
    "comic.pixiv.net",
    "comic.webnewtype.com",
    "comico.jp",
    "comicpash.jp",
    "comicride.jp",
    "comikey.com",
    "coolmic.me",
    "corocoro.jp",
    "cycomi.com",
    "dongmanmanhua.cn",
    "ebookjapan.yahoo.co.jp",
    "emaqi.com",
    "firecross.jp",
    "futabanet.jp",
    "futabanex.jp",
    "ganganonline.com",
    "ganma.jp",
    "gekkansunday.net",
    "heros-web.com",
    "ichicomi.com",
    "ichijin-plus.com",
    "inkr.com",
    "j-novel.club",
    "jumptoon.com",
    "kadokawa.co.jp",
    "kimicomi.com",
    "kodansha.co.jp",
    "kodansha.com",
    "kodansha.us",
    "kuaikanmanhua.com",
    "kuragebunch.com",
    "lezhin.com",
    "lezhin.jp",
    "lezhinus.com",
    "magcomi.com",
    "manga-mee.jp",
    "manga-one.com",
    "manga-park.com",
    "manga-up.com",
    "manga.bilibili.com",
    "manga.nicovideo.jp",
    "mangabox.me",
    "mangacross.jp",
    "mangamo.com",
    "mangaplaza.com",
    "mangas.io",
    "mangaz.com",
    "manta.net",
    "onepeacebooks.com",
    "ono.live",
    "page.kakao.com",
    "piccoma.com",
    "pocketcomics.com",
    "seiga.nicovideo.jp",
    "series.naver.com",
    "sevenseasentertainment.com",
    "shogakukan.co.jp",
    "shonen-sirius.com",
    "shonenjump.com",
    "shonenjumpplus.com",
    "shonenmagazine.com",
    "shueisha.co.jp",
    "square-enix-games.com",
    "square-enix.com",
    "sunday-webry.com",
    "takecomic.jp",
    "takeshobo.co.jp",
    "tapas.io",
    "tappytoon.com",
    "titan-comics.com",
    "to-corona-ex.com",
    "tokyopop.com",
    "tonarinoyj.jp",
    "udonentertainment.com",
    "urasunday.com",
    "viz.com",
    "web-ace.jp",
    "webcomicsapp.com",
    "webnovel.com",
    "websunday.net",
    "webtoon.kakao.com",
    "webtoons.com",
    "yanmaga.jp",
    "yawaspi.com",
    "yenpress.com",
    "ynjn.jp",
    "younganimal.com",
    "youngchampion.jp",
    "youngjump.jp",
    "zerosumonline.com",
];

/// Those of them that sell volumes and have no chapters to read. Without "www.", and only the
/// site itself: chapters are often on another one under the same name.
const SHOPS: &[&str] = &[
    "amazon.co.jp",
    "books.shueisha.co.jp",
    "bookwalker.com",
    "bookwalker.jp",
    "ebookjapan.yahoo.co.jp",
    "global.bookwalker.jp",
    "kodansha.us",
    "onepeacebooks.com",
    "sevenseasentertainment.com",
    "square-enix-games.com",
    "titan-comics.com",
    "tokyopop.com",
    "udonentertainment.com",
    "viz.com",
    "yenpress.com",
];
/// Pages of publishers and magazines that only tell about their comics.
const TELLING: &[&str] = &[
    "bigcomicbros.net",
    "gekkansunday.net",
    "kadokawa.co.jp",
    "kodansha.co.jp",
    "kodansha.com",
    "shogakukan.co.jp",
    "shonenjump.com",
    "shonenmagazine.com",
    "shueisha.co.jp",
    "square-enix.com",
    "takeshobo.co.jp",
    "websunday.net",
    "youngjump.jp",
];

/// The address when it is one of a publisher or a shop.
pub fn official(address: &str) -> Option<Url> {
    let mut url = web::address(address).ok()?;
    let host = url.host_str()?;
    let known = OFFICIAL.iter().any(|site| {
        host.strip_suffix(site)
            .is_some_and(|before| before.is_empty() || before.ends_with('.'))
    });
    // The app opens nothing that is not encrypted.
    (known && url.set_scheme("https").is_ok()).then_some(url)
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Title {
    pub id: String,
    pub title: String,
    /// In the language it was written in.
    pub original: String,
    pub language: String,
    pub authors: Vec<String>,
    pub genres: Vec<String>,
    /// ongoing, completed, hiatus or cancelled.
    pub status: String,
    pub year: Option<i64>,
    /// How many chapters there are, once it is over.
    pub chapters: Option<String>,
    #[serde(skip)]
    pub names: Vec<String>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Place {
    /// read: it has chapters. volumes: it sells them. about: it only tells about the comic.
    pub kind: &'static str,
    /// Empty when it is not known.
    pub language: String,
    pub site: String,
    pub url: String,
}

#[derive(Debug, PartialEq, Serialize)]
struct Chapter {
    number: Option<String>,
    title: String,
    language: String,
    site: String,
    url: String,
}

#[derive(Debug, PartialEq, Serialize)]
struct Summary {
    text: String,
    url: String,
}

pub fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().trim().to_string()
}

pub fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn site(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    host.trim_start_matches("www.").to_string()
}

fn title(manga: &Value) -> Option<Title> {
    let about = &manga["attributes"];
    // [{"ja": "…"}, {"en": "…"}], the main one first.
    let names: Vec<(&str, String)> = std::iter::once(&about["title"])
        .chain(list(&about["altTitles"]))
        .filter_map(Value::as_object)
        .flatten()
        .map(|(language, name)| (language.as_str(), text(name)))
        .filter(|(_, name)| !name.is_empty())
        .collect();
    let named = |wanted: &str| {
        let found = names.iter().find(|(language, _)| *language == wanted);
        found.map(|(_, name)| name.clone())
    };
    let language = text(&about["originalLanguage"]);
    let main = named("en").or_else(|| Some(names.first()?.1.clone()))?;
    let mut authors = Vec::new();
    for person in list(&manga["relationships"]) {
        let name = text(&person["attributes"]["name"]);
        if matches!(person["type"].as_str(), Some("author" | "artist"))
            && !name.is_empty()
            && !authors.contains(&name)
        {
            authors.push(name);
        }
    }
    let genres = list(&about["tags"])
        .map(|tag| &tag["attributes"])
        .filter(|tag| tag["group"] == "genre")
        .map(|tag| text(&tag["name"]["en"]))
        .filter(|name| !name.is_empty())
        .collect();
    let status = text(&about["status"]);
    let last = text(&about["lastChapter"]);
    Some(Title {
        id: text(&manga["id"]),
        original: named(&language)
            .filter(|name| *name != main)
            .unwrap_or_default(),
        title: main,
        language,
        authors,
        genres,
        year: about["year"].as_i64(),
        chapters: (status == "completed" && !matches!(last.as_str(), "" | "0")).then_some(last),
        status,
        names: names.into_iter().map(|(_, name)| name).collect(),
    })
}

/// Drawn or coloured by fans: no publisher shows it.
fn by_fans(manga: &Value) -> bool {
    list(&manga["attributes"]["tags"]).any(|tag| {
        let name = tag["attributes"]["name"]["en"].as_str();
        matches!(name, Some("Doujinshi" | "Fan Colored"))
    })
}

/// An official site, and whether it has chapters. `read` is what the source says; shops and
/// pages about a comic are known here.
pub fn place(address: &str, language: &str, read: bool) -> Option<Place> {
    let url = official(address)?;
    let site = site(&url);
    // Viz has its shop and its chapters on one site.
    let chapters = site == "viz.com" && url.path().contains("/chapters/");
    let kind = if SHOPS.contains(&site.as_str()) && !chapters {
        "volumes"
    } else if !read || TELLING.contains(&site.as_str()) {
        "about"
    } else {
        "read"
    };
    Some(Place {
        kind,
        language: language.into(),
        site,
        url: url.into(),
    })
}

/// Where the publisher shows it, and where its volumes are sold, as MangaDex has it.
fn places(manga: &Value) -> Vec<Place> {
    let about = &manga["attributes"];
    let (links, language) = (&about["links"], text(&about["originalLanguage"]));
    let store = match text(&links["bw"]) {
        path if path.is_empty() => path,
        path => format!("https://bookwalker.jp/{path}"),
    };
    [
        (text(&links["raw"]), language.as_str()),
        (text(&links["engtl"]), "en"),
        (store, "ja"),
        (text(&links["ebj"]), "ja"),
        (text(&links["amz"]), "ja"),
    ]
    .into_iter()
    .filter_map(|(address, language)| place(&address, language, true))
    .collect()
}

/// Sites with chapters first, those in the language it was written in before the others. A site
/// is there once for each language and kind.
fn in_order(places: Vec<Place>, original: &str) -> Vec<Place> {
    let mut seen = HashSet::new();
    let mut kept: Vec<Place> = places
        .into_iter()
        .filter(|p| seen.insert((p.kind, p.language.clone(), p.site.clone())))
        .collect();
    let kind = |p: &Place| {
        ["read", "volumes", "about"]
            .iter()
            .position(|k| *k == p.kind)
    };
    kept.sort_by_key(|p| (kind(p), p.language != original, p.language != "en"));
    kept
}

/// A chapter that is read on the site of its publisher.
fn chapter(entry: &Value) -> Option<Chapter> {
    let about = &entry["attributes"];
    if about["isUnavailable"] == true {
        return None;
    }
    let url = official(about["externalUrl"].as_str()?)?;
    Some(Chapter {
        number: about["chapter"].as_str().map(str::to_string),
        title: text(&about["title"]),
        language: text(&about["translatedLanguage"]),
        site: site(&url),
        url: url.into(),
    })
}

/// Newest first, one of each number in a language.
fn arrange(chapters: Vec<Chapter>) -> Vec<Chapter> {
    let mut seen = HashSet::new();
    let mut kept: Vec<_> = chapters
        .into_iter()
        .filter(|c| {
            let name = c.number.clone().unwrap_or_else(|| c.title.clone());
            seen.insert((c.language.clone(), name))
        })
        .collect();
    let number = |c: &Chapter| c.number.as_ref().and_then(|n| n.parse::<f64>().ok());
    kept.sort_by(|a, b| number(b).partial_cmp(&number(a)).unwrap_or(Ordering::Equal));
    kept
}

fn plain(name: &str) -> String {
    // "Berserk (manga)"
    let name = name.split(" (").next().unwrap_or_default();
    let letters = name.chars().filter(|c| c.is_alphanumeric());
    letters.flat_map(char::to_lowercase).collect()
}

/// The beginning of the article about this comic, not of one with a similar name.
fn article(found: &Value, title: &Title) -> Option<Summary> {
    const COMIC: [&str; 6] = [
        "manga",
        "manhwa",
        "manhua",
        "webtoon",
        "truyện tranh",
        "comic",
    ];
    let mut pages: Vec<&Value> = list(&found["query"]["pages"])
        .filter(|page| {
            let about = format!("{} {}", text(&page["description"]), text(&page["extract"]));
            let about = about.to_lowercase();
            COMIC.iter().any(|word| about.contains(word))
        })
        .collect();
    pages.sort_by_key(|page| page["index"].as_i64());
    let names: HashSet<String> = title.names.iter().map(|name| plain(name)).collect();
    let same = |page: &&&Value| names.contains(&plain(&text(&page["title"])));
    // An article begins with the name and, in brackets, the original one.
    let begins = |page: &&&Value| {
        let start: String = text(&page["extract"]).chars().take(250).collect();
        !title.original.is_empty() && start.contains(&title.original)
    };
    let page = pages
        .iter()
        .find(same)
        .or_else(|| pages.iter().find(begins))?;
    let extract = text(&page["extract"]);
    let url = web::address(page["canonicalurl"].as_str()?).ok()?;
    (!extract.is_empty()).then(|| Summary {
        text: extract.split_whitespace().collect::<Vec<_>>().join(" "),
        url: url.into(),
    })
}

/// The number AniList has for a comic of MangaDex.
fn anilist_id(manga: &Value) -> Option<u64> {
    manga["attributes"]["links"]["al"].as_str()?.parse().ok()
}

/// What MangaDex found, and then what only AniList has.
fn together(dex: &[Value], media: &[Value]) -> Vec<Title> {
    let known: HashSet<u64> = dex.iter().filter_map(anilist_id).collect();
    let more = media
        .iter()
        .filter(|media| media["id"].as_u64().is_some_and(|id| !known.contains(&id)));
    let dex = dex.iter().filter(|manga| !by_fans(manga));
    dex.filter_map(title)
        .chain(more.filter_map(anilist::title))
        .collect()
}

impl Library {
    fn json(&self, address: &str, query: &[(&str, &str)]) -> Result<Value, Problem> {
        let mut url = web::address(address)?;
        url.query_pairs_mut().extend_pairs(query);
        let (_, bytes) = self.read(&url, None, LIMIT)?;
        serde_json::from_slice(&bytes).map_err(|_| Problem::new("feed"))
    }

    fn mangadex_search(&self, words: &str) -> Result<Vec<Value>, Problem> {
        let mut found = self.json(
            &format!("{API}/manga"),
            &[
                ("title", words),
                ("limit", &FOUND.to_string()),
                ("includes[]", "author"),
                ("includes[]", "artist"),
                ("contentRating[]", "safe"),
                ("contentRating[]", "suggestive"),
                ("order[relevance]", "desc"),
            ],
        )?;
        match found["data"].take() {
            Value::Array(comics) => Ok(comics),
            _ => Err(Problem::new("feed")),
        }
    }

    /// Asks both at once. One of them is enough when the other does not answer.
    fn titles_found(&self, words: &str) -> Result<Vec<Title>, Problem> {
        let (dex, anilist) = thread::scope(|scope| {
            let anilist = scope.spawn(|| self.anilist_search(words, FOUND));
            let dex = self.mangadex_search(words);
            (dex, anilist.join().unwrap_or(Err(Problem::new("feed"))))
        });
        match (dex, anilist) {
            (Err(problem), Err(_)) => Err(problem),
            (dex, anilist) => Ok(together(
                &dex.unwrap_or_default(),
                &anilist.unwrap_or_default(),
            )),
        }
    }

    /// Comics with this name.
    pub(super) fn titles(&self, words: &str) -> Reply {
        Ok(Answer::Json(match self.titles_found(words) {
            Ok(titles) => json!({ "titles": titles }),
            Err(problem) => json!(problem),
        }))
    }

    fn chapters_of(&self, id: &str) -> Result<Vec<Chapter>, Problem> {
        let mut chapters = Vec::new();
        for part in 0..PARTS {
            let found = self.json(
                &format!("{API}/manga/{id}/feed"),
                &[
                    ("limit", &PART.to_string()),
                    ("offset", &(part * PART).to_string()),
                    // Only those that are read elsewhere.
                    ("includeExternalUrl", "1"),
                    ("order[chapter]", "desc"),
                ],
            )?;
            chapters.extend(list(&found["data"]).filter_map(chapter));
            let total = found["total"].as_u64().unwrap_or(0);
            if (part as u64 + 1) * PART as u64 >= total {
                break;
            }
        }
        Ok(arrange(chapters))
    }

    /// In Vietnamese when there is such an article and it was asked for.
    fn summary(&self, title: &Title, language: &str) -> Option<Summary> {
        let own = (language == "vi").then_some("vi");
        let words = if title.original.is_empty() {
            &title.title
        } else {
            &title.original
        };
        own.into_iter().chain(["en"]).find_map(|language| {
            let found = self.json(
                &format!("https://{language}.wikipedia.org/w/api.php"),
                &[
                    ("action", "query"),
                    ("format", "json"),
                    ("formatversion", "2"),
                    ("generator", "search"),
                    ("gsrsearch", words),
                    ("gsrlimit", "5"),
                    ("prop", "extracts|description|info"),
                    ("inprop", "url"),
                    ("exintro", "1"),
                    ("explaintext", "1"),
                    ("exsentences", "3"),
                    ("exlimit", "max"),
                ],
            );
            // Only the summary is missing when Wikipedia does not answer.
            article(&found.ok()?, title)
        })
    }

    fn about_mangadex(&self, id: &str, language: &str) -> Result<Value, Problem> {
        let found = self.json(
            &format!("{API}/manga/{id}"),
            &[("includes[]", "author"), ("includes[]", "artist")],
        )?;
        let manga = &found["data"];
        let about = title(manga).ok_or(Problem::new("feed"))?;
        let (chapters, summary, more) = thread::scope(|scope| {
            let summary = scope.spawn(|| self.summary(&about, language));
            // Its sites are only missing when AniList does not answer.
            let more = scope.spawn(|| self.anilist_media(anilist_id(manga)?).ok());
            (
                self.chapters_of(id),
                summary.join().ok().flatten(),
                more.join().ok().flatten(),
            )
        });
        let mut all = places(manga);
        all.extend(more.iter().flat_map(anilist::places));
        let places = in_order(all, &about.language);
        Ok(json!({
            "title": about, "places": places, "chapters": chapters?, "summary": summary,
        }))
    }

    fn about_anilist(&self, id: u64, language: &str) -> Result<Value, Problem> {
        let media = self.anilist_media(id)?;
        let about = anilist::title(&media).ok_or(Problem::new("feed"))?;
        let places = in_order(anilist::places(&media), &about.language);
        let summary = self.summary(&about, language);
        Ok(json!({ "title": about, "places": places, "chapters": [], "summary": summary }))
    }

    /// What there is to know about one of the comics found.
    pub(super) fn title(&self, id: &str, language: &str) -> Reply {
        let told = if let Some(own) = id.strip_prefix(anilist::OWN) {
            let Ok(own) = own.parse() else {
                return crate::route::refuse("Bad request");
            };
            self.about_anilist(own, language)
        } else if !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            self.about_mangadex(id, language)
        } else {
            return crate::route::refuse("Bad request");
        };
        Ok(Answer::Json(told.unwrap_or_else(|problem| json!(problem))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moon() -> Value {
        json!({
            "id": "0a-1",
            "attributes": {
                "title": { "ja-ro": "Tsuki" },
                "altTitles": [{ "ja": "月の話" }, { "vi": "Chuyện trăng" }, { "en": "Moon Story" }],
                "originalLanguage": "ja", "status": "completed", "year": 2019, "lastChapter": "42",
                "tags": [
                    { "attributes": { "name": { "en": "Drama" }, "group": "genre" } },
                    { "attributes": { "name": { "en": "Gore" }, "group": "content" } },
                ],
                "links": {
                    "raw": "http://shonenjumpplus.com/episode/1", "engtl": "https://scans.example.org/moon",
                    "bw": "series/7/list", "amz": "https://www.amazon.co.jp/dp/B0", "mal": "13",
                },
            },
            "relationships": [
                { "type": "author", "attributes": { "name": "A. Lune" } },
                { "type": "artist", "attributes": { "name": "A. Lune" } },
                { "type": "cover_art" },
            ],
        })
    }

    #[test]
    fn a_comic_is_told_with_its_names_and_makers() {
        let moon = title(&moon()).unwrap();
        assert_eq!(
            (moon.title.as_str(), moon.original.as_str()),
            ("Moon Story", "月の話")
        );
        assert_eq!(moon.authors, ["A. Lune"]);
        assert_eq!(moon.genres, ["Drama"]);
        assert_eq!(
            (moon.year, moon.chapters.as_deref()),
            (Some(2019), Some("42"))
        );
        assert_eq!(title(&json!({ "attributes": {} })), None);
        assert!(!by_fans(&self::moon()));
        let tags = json!([{ "attributes": { "name": { "en": "Doujinshi" }, "group": "format" } }]);
        assert!(by_fans(&json!({ "attributes": { "tags": tags } })));
    }

    #[test]
    fn only_addresses_of_publishers_are_passed_on() {
        let found: Vec<_> = places(&moon())
            .into_iter()
            .map(|place| format!("{} {} {}", place.kind, place.language, place.url))
            .collect();
        assert_eq!(
            found,
            [
                "read ja https://shonenjumpplus.com/episode/1",
                "volumes ja https://bookwalker.jp/series/7/list",
                "volumes ja https://www.amazon.co.jp/dp/B0",
            ]
        );
        for no in [
            "https://notviz.com/1",
            "https://viz.com.example.org/1",
            "https://viz.com@example.org/1",
            "https://mangadex.org/chapter/1",
            "javascript:alert(1)//viz.com",
            "file://viz.com/x",
            "",
        ] {
            assert_eq!(official(no), None, "{no}");
        }
        assert!(official("https://mangaplus.shueisha.co.jp/viewer/1").is_some());
    }

    #[test]
    fn sites_without_chapters_come_after_those_with_some() {
        let all = [
            ("https://www.shonenjump.com/j/rensai/1.html", "ja", true),
            ("https://www.viz.com/moon", "en", true),
            ("https://www.viz.com/shonenjump/chapters/moon", "en", true),
            ("https://mangaplus.shueisha.co.jp/titles/2", "fr", true),
            ("https://mangaplus.shueisha.co.jp/titles/1", "en", true),
            ("https://shonenjumpplus.com/episode/1", "ja", true),
            ("https://shonenjumpplus.com/episode/2", "ja", true),
            ("https://ynjn.jp/title/1", "ja", false),
        ];
        let all = all
            .iter()
            .filter_map(|(url, code, read)| place(url, code, *read));
        let told: Vec<_> = in_order(all.collect(), "ja")
            .into_iter()
            .map(|p| format!("{} {} {}", p.kind, p.language, p.url))
            .collect();
        assert_eq!(
            told,
            [
                "read ja https://shonenjumpplus.com/episode/1",
                "read en https://www.viz.com/shonenjump/chapters/moon",
                "read en https://mangaplus.shueisha.co.jp/titles/1",
                "read fr https://mangaplus.shueisha.co.jp/titles/2",
                "volumes en https://www.viz.com/moon",
                "about ja https://www.shonenjump.com/j/rensai/1.html",
                "about ja https://ynjn.jp/title/1",
            ]
        );
    }

    #[test]
    fn a_comic_both_have_is_there_once() {
        let mut dex = moon();
        dex["attributes"]["links"]["al"] = json!("7");
        let media = |id: u32, name: &str| json!({ "id": id, "title": { "romaji": name } });
        let all = [media(7, "Tsuki"), media(8, "Hoshi")];
        let names = |dex: &[Value]| -> Vec<String> {
            together(dex, &all).into_iter().map(|t| t.title).collect()
        };
        assert_eq!(names(&[dex]), ["Moon Story", "Hoshi"]);
        assert_eq!(names(&[]), ["Tsuki", "Hoshi"]);
    }

    #[test]
    fn chapters_are_those_on_official_sites_newest_first() {
        let entry = |number: Value, language: &str, url: Value, gone: bool| {
            json!({ "attributes": { "chapter": number, "title": "T", "translatedLanguage": language,
                "externalUrl": url, "isUnavailable": gone } })
        };
        let plus = |id: u32| json!(format!("https://mangaplus.shueisha.co.jp/viewer/{id}"));
        let all = [
            entry(json!("9"), "vi", plus(1), false),
            entry(json!("10.5"), "vi", plus(2), false),
            entry(json!("10.5"), "vi", plus(3), false),
            entry(json!("10.5"), "en", plus(4), false),
            entry(json!(null), "en", plus(5), false),
            entry(json!("11"), "en", plus(6), true),
            entry(json!("12"), "en", json!(null), false),
            entry(
                json!("13"),
                "en",
                json!("https://scans.example.org/13"),
                false,
            ),
        ];
        let found = arrange(all.iter().filter_map(chapter).collect());
        let told: Vec<_> = found
            .iter()
            .map(|c| {
                (
                    c.number.as_deref(),
                    c.language.as_str(),
                    c.url.rsplit('/').next().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            told,
            [
                (Some("10.5"), "vi", "2"),
                (Some("10.5"), "en", "4"),
                (Some("9"), "vi", "1"),
                (None, "en", "5"),
            ]
        );
    }

    #[test]
    fn the_summary_is_of_the_same_comic() {
        let moon = title(&moon()).unwrap();
        let page = |index: u32, name: &str, extract: &str| {
            json!({ "index": index, "title": name, "extract": extract,
                "canonicalurl": format!("https://vi.wikipedia.org/wiki/{index}") })
        };
        let look = |pages: Vec<Value>| {
            article(&json!({ "query": { "pages": pages } }), &moon).map(|found| found.url)
        };
        let at = |index: u32| Some(format!("https://vi.wikipedia.org/wiki/{index}"));
        // The film, the comic, and a satellite.
        assert_eq!(
            look(vec![
                page(3, "Trăng", "Mặt Trăng là vệ tinh."),
                page(2, "Moon Story (manga)", "Một bộ manga."),
                page(1, "Phim", "Phim 月の話 dựa trên manga."),
            ]),
            at(2)
        );
        assert_eq!(
            look(vec![page(
                1,
                "Truyện khác tên",
                "Khác (月の話) là truyện tranh."
            )]),
            at(1)
        );
        assert_eq!(look(vec![page(1, "Moon Story", "A 1950 film.")]), None);
        assert_eq!(look(vec![page(1, "Toriko", "Một bộ manga.")]), None);
        assert_eq!(look(vec![]), None);
    }

    #[test]
    #[ignore = "asks api.mangadex.org, graphql.anilist.co and wikipedia.org"]
    fn a_known_comic_is_found_with_its_official_chapters() {
        let home = tempfile::tempdir().unwrap();
        let library = super::super::create(home.path(), 0);
        let started = std::time::Instant::now();
        let found = library.titles_found("one piece").unwrap();
        println!("found {} in {:?}", found.len(), started.elapsed());
        assert_eq!(found[0].title, "One Piece");
        let started = std::time::Instant::now();
        let Ok(Answer::Json(told)) = library.title(&found[0].id, "vi") else {
            panic!("no answer");
        };
        println!("told in {:?}", started.elapsed());
        println!("{} {}", told["summary"], told["places"]);
        assert!(told["summary"]["url"].as_str().unwrap().contains("vi.wiki"));
        assert!(list(&told["chapters"]).any(|c| c["language"] == "vi"));
        assert!(list(&told["places"]).any(|p| p["kind"] == "read" && p["language"] == "ja"));
        assert!(library.title("../x", "vi").is_err());
        assert!(library.title("al-x", "vi").is_err());
    }
}
