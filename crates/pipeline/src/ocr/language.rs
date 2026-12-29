//! Which language a page is in, and what to keep of a page in English.
//!
//! With the source language on Auto a page is read by the reader for Japanese
//! as if Japanese had been chosen, and by the others only when that shows no
//! Japanese page. Every reader makes something of a script it does not know,
//! but is not sure of it. The limits were taken on 47 Japanese pages with
//! dialogue, 9 to 15 of them with their balloons filled with English, Korean
//! and Chinese lines, and 9 pages of an English comic.

use super::native::{SourceLang, has_source_script};
use crate::evidence::Read;
use icu_properties::CodePointMapData;
use icu_properties::props::Script;

fn script(ch: char) -> Script {
    CodePointMapData::<Script>::new().get(ch)
}

fn is_kana(ch: char) -> bool {
    matches!(script(ch), Script::Hiragana | Script::Katakana)
}

fn latin_letters(text: &str) -> usize {
    text.chars()
        .filter(|&ch| ch.is_alphabetic() && script(ch) == Script::Latin)
        .count()
}

/// How many letters of each script some lines have.
#[derive(Default)]
struct Letters {
    kana: usize,
    hangul: usize,
    han: usize,
    latin: usize,
}

impl Letters {
    fn of<'a>(lines: impl IntoIterator<Item = &'a str>) -> Self {
        let mut found = Self::default();
        for ch in lines.into_iter().flat_map(str::chars) {
            match script(ch) {
                Script::Hiragana | Script::Katakana => found.kana += 1,
                Script::Hangul => found.hangul += 1,
                Script::Han => found.han += 1,
                Script::Latin if ch.is_alphabetic() => found.latin += 1,
                _ => {}
            }
        }
        found
    }

    /// Whether there is enough kana beside the Chinese characters. The reader
    /// for Japanese finds some in Chinese as well. Where it was sure of its
    /// readings, that was at most 4 in 100 letters of a page; Japanese pages
    /// had 15 and more, all but one over 45.
    fn enough_kana(&self) -> bool {
        self.kana > 0 && self.kana * 8 >= self.han
    }
}

/// From this confidence the reader for Japanese is sure of a reading.
const SURE: f64 = 0.8;

fn sure_lines<'a>(reads: &'a [Read<'a>]) -> impl Iterator<Item = &'a str> {
    reads
        .iter()
        .filter(|read| read.confidence >= SURE)
        .map(|read| read.text)
}

/// Whether the dialogue of a page, read with the reader for Japanese, is
/// Japanese: a quarter of the balloons are surely read and have kana, and the
/// page as a whole is not in another script. Japanese pages had half of them
/// and more, but for one with hardly any text: after a Japanese page one is
/// enough.
pub fn japanese_page(reads: &[Read<'_>], after_japanese: bool) -> bool {
    let sure = sure_lines(reads)
        .filter(|text| text.chars().any(is_kana))
        .count();
    let letters = Letters::of(sure_lines(reads));
    sure > 0
        && (after_japanese || sure * 4 >= reads.len())
        && letters.enough_kana()
        && letters.kana + letters.han >= letters.latin
}

/// Whether a sample of a page's regions, read with the reader for English, is
/// in Latin letters: half of the regions surely are, with a word among them.
pub fn english_page(reads: &[Read<'_>]) -> bool {
    let sure = reads
        .iter()
        .filter(|read| read.confidence >= 0.8 && latin_letters(read.text) >= 3)
        .count();
    sure > 0 && sure * 2 >= reads.len()
}

/// The language of the lines found on a page. A few Chinese characters can be
/// Japanese as well.
pub fn of_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> Option<SourceLang> {
    let letters = Letters::of(lines);
    if letters.hangul > letters.kana {
        Some(SourceLang::Ko)
    } else if letters.enough_kana() {
        Some(SourceLang::Ja)
    } else if letters.han > 0 {
        (letters.han >= 8).then_some(SourceLang::Zh)
    } else {
        (letters.latin > 0).then_some(SourceLang::En)
    }
}

/// The language a page seems to be in from what the reader for Japanese made
/// of it. Doubtful readings count only when the others do not tell.
pub fn of_japanese_reads(reads: &[Read<'_>]) -> Option<SourceLang> {
    of_lines(sure_lines(reads)).or_else(|| of_lines(reads.iter().map(|read| read.text)))
}

/// Whether a region of an English page holds English to translate. The reader
/// finds letters in drawings and in sound effects left in Japanese, and is not
/// sure of them. Page numbers have no letters, and the address of a website
/// says nothing of the story.
pub fn readable_english(read: &Read<'_>) -> bool {
    let letters = latin_letters(read.text);
    letters > 0
        && read.confidence >= if letters < 3 { 0.85 } else { 0.7 }
        && !(read.text.split_whitespace().count() <= 3
            && read.text.split_whitespace().any(web_address))
}

fn web_address(word: &str) -> bool {
    let word = word.trim_matches(|ch: char| !ch.is_alphanumeric());
    let address = word.split_once("://").map_or(word, |(_, rest)| rest);
    let host = address.split('/').next().unwrap_or(address).to_lowercase();
    host.rsplit_once('.').is_some_and(|(name, end)| {
        name.len() >= 3
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.'))
            && !name.ends_with('.')
            && matches!(
                end,
                "com" | "net" | "org" | "io" | "me" | "to" | "cc" | "co"
            )
    })
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|ch: char| !ch.is_alphanumeric() && !matches!(ch, '\'' | '’'))
        .filter(|word| latin_letters(word) > 0)
        .map(str::to_lowercase)
}

/// Whether English outside a balloon is a line someone says or thinks. Sound
/// effects are a word or two, or one again and again.
pub fn spoken_english(read: &Read<'_>) -> bool {
    let mut different: Vec<String> = Vec::new();
    for word in words(read.text) {
        if !different.contains(&word) {
            different.push(word);
        }
    }
    read.confidence >= 0.85 && different.len() >= 3
}

/// Whether a line of an English region is a stroke of the drawing read as a
/// letter or a digit. "I" on a line of its own is read with more confidence.
pub fn stray_english_line(read: &Read<'_>) -> bool {
    read.confidence < 0.75 && read.text.chars().filter(|ch| !ch.is_whitespace()).count() <= 1
}

/// The lines of a region as one text. Korean and English put a space between
/// words; a word that is broken at the end of a line keeps its hyphen.
pub fn join_lines<'a>(lines: impl IntoIterator<Item = &'a str>, language: SourceLang) -> String {
    let mut joined = String::new();
    for line in lines {
        let broken = language == SourceLang::En
            && line.starts_with(char::is_alphabetic)
            && joined
                .strip_suffix('-')
                .is_some_and(|word| word.ends_with(char::is_alphabetic));
        if !joined.is_empty() && !broken && matches!(language, SourceLang::Ko | SourceLang::En) {
            joined.push(' ');
        }
        joined.push_str(line);
    }
    joined.trim().to_owned()
}

/// [`has_source_script`] for UTF-8.
pub fn has_script(text: &str, language: SourceLang) -> bool {
    has_source_script(&text.encode_utf16().collect::<Vec<_>>(), language)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(text: &str, confidence: f64) -> Read<'_> {
        Read { text, confidence }
    }

    #[test]
    fn other_scripts_do_not_pass_for_japanese() {
        // What the reader for Japanese made of balloons in each language.
        let japanese = [
            r("その領域を破るものが現れーーー", 0.9),
            r("領海", 0.99),
            r("...", 0.7),
            r("ね?", 1.0),
        ];
        assert!(japanese_page(&japanese, false));
        for others in [
            [r("ユリヨ!?]ゑH", 0.16), r("これも、それぞれ", 0.51)],
            [r("你到底想做什么?", 0.89), r("快飽遂里限危", 0.41)],
            [r("Happy?!", 0.95), r("5TOPIT-5DANGEROUS!", 0.83)],
        ] {
            assert!(!japanese_page(&others, true));
        }
        assert!(!japanese_page(&[], true));
        // A sure "オ" for "才" on a Chinese page, a few letters taken for kana
        // on an English one.
        let chinese = [
            r("他剛オ還在這裡", 0.85),
            r("我絶對不會放棄的", 0.9),
            r("今天的天氣真不錯", 0.9),
        ];
        assert!(!japanese_page(&chinese, true));
        let english = [r("...butア", 0.85), r("Where am I ?!?", 0.95)];
        assert!(!japanese_page(&english, true));
        // One Japanese word in a page of something else.
        let mut mostly_other = vec![r("領海", 0.9); 4];
        mostly_other.push(r("ドン", 0.99));
        assert!(!japanese_page(&mostly_other, false));
        assert!(japanese_page(&mostly_other, true));
    }

    #[test]
    fn english_needs_sure_words() {
        assert!(english_page(&[
            r("STOP! IT'S TOO DANGEROUS!", 0.96),
            r("?!", 0.9)
        ]));
        for others in [
            [r("9! H!", 0.75), r("I9! H!", 0.58)],
            [r("! !", 0.9), r("E #1 L?", 0.58)],
            [r("B", 0.17), r("", 0.0)],
        ] {
            assert!(!english_page(&others));
        }
        assert!(!english_page(&[]));
    }

    #[test]
    fn a_page_is_in_the_language_of_its_lines() {
        let of = |lines: &[&str]| of_lines(lines.iter().copied());
        assert_eq!(of(&["OK!", "行くぞ"]), Some(SourceLang::Ja));
        assert_eq!(of(&["안녕", "大人"]), Some(SourceLang::Ko));
        assert_eq!(of(&["你到底想做什么?", "太好了"]), Some(SourceLang::Zh));
        assert_eq!(
            of(&["如果現在、出發・還來得及", "他剛オ還在這裡"]),
            Some(SourceLang::Zh)
        );
        assert_eq!(of(&["領海", "OK"]), None);
        assert_eq!(of(&["Hello"]), Some(SourceLang::En));
        assert_eq!(of(&["", "?!", "12"]), None);
    }

    #[test]
    fn guessed_kana_does_not_make_a_chinese_page_japanese() {
        let reads = [
            r("昨天晩上我昕到了奇怪的声音。", 0.97),
            r("你到底想做什么?", 0.82),
            r("他例を込在連", 0.6),
            r("ええとえばーーー", 0.77),
        ];
        assert_eq!(of_japanese_reads(&reads), Some(SourceLang::Zh));
        assert_eq!(
            of_japanese_reads(&[r("はぁ", 0.5), r("領海", 0.9)]),
            Some(SourceLang::Ja)
        );
    }

    #[test]
    fn numbers_addresses_and_guesses_are_not_english() {
        for text in [
            "Eh?",
            "I",
            "WHAT?!!",
            "...let's see",
            "Go to example.com, he said to me.",
        ] {
            assert!(readable_english(&r(text, 0.9)), "{text}");
        }
        for text in [
            "24",
            "?!",
            "",
            "www.example.com",
            "READ AT EXAMPLE.NET",
            "https://example.org/12",
        ] {
            assert!(!readable_english(&r(text, 0.99)), "{text}");
        }
        // An ellipsis is not a dot in an address.
        assert!(readable_english(&r("Well...to me", 0.95)));
        assert!(!readable_english(&r("ER", 0.8)));
        assert!(!readable_english(&r("t! R ! HO L", 0.62)));
    }

    #[test]
    fn sound_effects_are_not_speech() {
        assert!(spoken_english(&r("WHERE AM I?", 0.95)));
        assert!(spoken_english(&r("I can't believe it...", 0.9)));
        for text in ["THUD", "WHOOSH WHOOSH WHOOSH", "Ba-dump ba-dump", "Happy?!"] {
            assert!(!spoken_english(&r(text, 0.99)), "{text}");
        }
        assert!(!spoken_english(&r("WHERE AM I?", 0.8)));
    }

    #[test]
    fn a_doubtful_sign_alone_on_a_line_is_not_text() {
        assert!(stray_english_line(&r("7", 0.5)));
        assert!(!stray_english_line(&r("I", 0.97)));
        assert!(!stray_english_line(&r("OK", 0.5)));
    }

    #[test]
    fn lines_are_joined_as_their_language_writes_them() {
        let join = |lines: &[&str], language| join_lines(lines.iter().copied(), language);
        assert_eq!(join(&["안녕", "하세요"], SourceLang::Ko), "안녕 하세요");
        assert_eq!(join(&["你好", "吗"], SourceLang::Zh), "你好吗");
        assert_eq!(
            join(&["IT'S DANGER-", "OUS!"], SourceLang::En),
            "IT'S DANGER-OUS!"
        );
        assert_eq!(join(&["WAIT--", "WHAT?"], SourceLang::En), "WAIT-- WHAT?");
        assert_eq!(join(&["I SEE -", "SO"], SourceLang::En), "I SEE - SO");
    }
}
