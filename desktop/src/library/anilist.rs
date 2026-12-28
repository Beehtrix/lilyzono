//! Asks AniList about a comic. Its list of official sites also says in which
//! language each has chapters to read, which MangaDex knows of two sites only.

use super::{
    Library,
    about::{Place, Title, list, place, text},
    web::{self, Problem},
};
use serde_json::{Value, json};

const API: &str = "https://graphql.anilist.co";
const LIMIT: u64 = 4 * 1024 * 1024;
/// Before the number in the id of a title that MangaDex does not have.
pub const OWN: &str = "al-";
const ABOUT: &str = "id title { romaji english native } synonyms countryOfOrigin status chapters
    startDate { year } genres staff(perPage: 6) { edges { role node { name { full } } } }
    externalLinks { url type language isDisabled }";

/// The code of a language AniList writes out.
fn code(language: &str) -> &'static str {
    match language {
        "Japanese" => "ja",
        "Korean" => "ko",
        "Chinese" => "zh",
        "English" => "en",
        "Vietnamese" => "vi",
        "French" => "fr",
        "German" => "de",
        "Spanish" => "es",
        "Portuguese" => "pt",
        "Indonesian" => "id",
        "Thai" => "th",
        "Italian" => "it",
        "Russian" => "ru",
        _ => "",
    }
}

pub fn title(media: &Value) -> Option<Title> {
    let [english, romaji, original] =
        ["english", "romaji", "native"].map(|name| text(&media["title"][name]));
    let main = [&english, &romaji, &original]
        .into_iter()
        .find(|name| !name.is_empty())?
        .clone();
    let mut authors = Vec::new();
    for edge in list(&media["staff"]["edges"]) {
        let role = text(&edge["role"]);
        let name = text(&edge["node"]["name"]["full"]);
        // Not translators, letterers and assistants.
        if (role.starts_with("Story") || role == "Art" || role.starts_with("Original"))
            && !name.is_empty()
            && !authors.contains(&name)
        {
            authors.push(name);
        }
    }
    let names = [&english, &romaji, &original].into_iter().cloned();
    let names = names.chain(list(&media["synonyms"]).map(text));
    Some(Title {
        id: format!("{OWN}{}", media["id"].as_u64()?),
        names: names.filter(|name| !name.is_empty()).collect(),
        original: if original == main {
            String::new()
        } else {
            original
        },
        title: main,
        language: match media["countryOfOrigin"].as_str() {
            Some("JP") => "ja",
            Some("KR") => "ko",
            Some("CN" | "TW" | "HK") => "zh",
            _ => "",
        }
        .into(),
        authors,
        genres: list(&media["genres"]).map(text).collect(),
        status: match media["status"].as_str() {
            Some("RELEASING") => "ongoing",
            Some("FINISHED") => "completed",
            Some("HIATUS") => "hiatus",
            Some("CANCELLED") => "cancelled",
            _ => "",
        }
        .into(),
        year: media["startDate"]["year"].as_i64(),
        chapters: media["chapters"].as_u64().map(|count| count.to_string()),
    })
}

/// Official sites with chapters, and those that only tell about the comic.
pub fn places(media: &Value) -> Vec<Place> {
    list(&media["externalLinks"])
        .filter(|link| link["isDisabled"] != true)
        .filter_map(|link| {
            let read = link["type"] == "STREAMING";
            let language = code(link["language"].as_str().unwrap_or_default());
            (read || link["type"] == "INFO")
                .then(|| place(link["url"].as_str()?, language, read))
                .flatten()
        })
        .collect()
}

impl Library {
    fn anilist(&self, query: &str, variables: Value) -> Result<Value, Problem> {
        let body = json!({ "query": query, "variables": variables }).to_string();
        let mut bytes = Vec::new();
        web::ask(self.agent(), &web::address(API)?, body, LIMIT, &mut bytes)?;
        let mut answer: Value = serde_json::from_slice(&bytes).map_err(|_| Problem::new("feed"))?;
        Ok(answer["data"].take())
    }

    /// What AniList has under this name.
    pub(super) fn anilist_search(&self, words: &str, most: usize) -> Result<Vec<Value>, Problem> {
        let query = format!(
            "query ($words: String, $most: Int) {{ Page(perPage: $most) {{ media(search: $words,
                type: MANGA, format_not: NOVEL, isAdult: false) {{ {ABOUT} }} }} }}"
        );
        let mut found = self.anilist(&query, json!({ "words": words, "most": most }))?;
        match found["Page"]["media"].take() {
            Value::Array(media) => Ok(media),
            _ => Err(Problem::new("feed")),
        }
    }

    pub(super) fn anilist_media(&self, id: u64) -> Result<Value, Problem> {
        let query = format!("query ($id: Int) {{ Media(id: $id, type: MANGA) {{ {ABOUT} }} }}");
        Ok(self.anilist(&query, json!({ "id": id }))?["Media"].take())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moon() -> Value {
        json!({
            "id": 7, "title": { "romaji": "Tsuki", "english": null, "native": "月の話" },
            "synonyms": ["Moon"], "countryOfOrigin": "JP", "status": "HIATUS", "chapters": null,
            "startDate": { "year": 2019 }, "genres": ["Drama"],
            "staff": { "edges": [
                { "role": "Story & Art", "node": { "name": { "full": "A. Lune" } } },
                { "role": "Translator (English)", "node": { "name": { "full": "B. Sol" } } },
            ] },
            "externalLinks": [
                { "url": "https://mangaplus.shueisha.co.jp/titles/1", "type": "STREAMING", "language": "English", "isDisabled": false },
                { "url": "https://www.viz.com/moon", "type": "STREAMING", "language": "English", "isDisabled": false },
                { "url": "https://shonenjumpplus.com/episode/1", "type": "STREAMING", "language": "Japanese", "isDisabled": true },
                { "url": "https://scans.example.org/moon", "type": "STREAMING", "language": "English", "isDisabled": false },
                { "url": "https://comic-days.com/moon", "type": "INFO", "language": "Japanese", "isDisabled": false },
                { "url": "https://x.com/moon", "type": "SOCIAL", "language": "Japanese", "isDisabled": false },
            ],
        })
    }

    #[test]
    fn a_comic_is_told_with_its_names_and_makers() {
        let moon = title(&moon()).unwrap();
        assert_eq!(
            (
                moon.id.as_str(),
                moon.title.as_str(),
                moon.original.as_str()
            ),
            ("al-7", "Tsuki", "月の話")
        );
        assert_eq!(
            (moon.language.as_str(), moon.status.as_str()),
            ("ja", "hiatus")
        );
        assert_eq!(moon.authors, ["A. Lune"]);
        assert_eq!(title(&json!({ "id": 1, "title": {} })), None);
    }

    #[test]
    fn sites_with_chapters_are_told_from_the_others() {
        let found = places(&moon());
        let told: Vec<_> = found
            .iter()
            .map(|place| (place.kind, place.language.as_str(), place.site.as_str()))
            .collect();
        assert_eq!(
            told,
            [
                ("read", "en", "mangaplus.shueisha.co.jp"),
                ("volumes", "en", "viz.com"),
                ("about", "ja", "comic-days.com"),
            ]
        );
    }
}
