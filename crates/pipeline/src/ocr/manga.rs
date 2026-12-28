//! The parts of MangaOCR around its model: a crop as the model takes it, and the text its answers
//! spell. In the browser `@huggingface/transformers` 4 does the same.

use super::{before_loop, clean_text};

/// Side of the picture the model takes.
pub const SIDE: usize = 224;
/// Tokens of a reading, the first one included.
pub const LONGEST: usize = 192;
/// What every reading begins with.
pub const START: i64 = 2;
const END: usize = 3;
/// `[PAD]`, `[UNK]`, `[CLS]`, `[SEP]` and `[MASK]` say nothing.
const SPECIAL: usize = 5;

/// `RawImage.grayscale` of an RGBA crop.
pub fn gray(rgba: &[u8]) -> Vec<u8> {
    let luma = |px: &[u8; 4]| {
        let [r, g, b, _] = px.map(f64::from);
        crate::cleanup::js_round(0.2989 * r + 0.587 * g + 0.114 * b) as u8
    };
    rgba.as_chunks::<4>().0.iter().map(luma).collect()
}

/// A gray crop drawn on the model's square as a canvas does, from -1 for black to 1 for white.
pub fn input(gray: &[u8], width: usize, height: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(SIDE * SIDE);
    crate::detections::stretch(
        (width, height),
        (0.0, 0.0, width as f64, height as f64),
        SIDE,
        |at| f64::from(gray[at]),
        |value| out.push(((value.round() / 255.0 - 0.5) / 0.5) as f32),
    );
    out
}

/// The characters by token.
pub struct Vocabulary(Vec<String>);

impl Vocabulary {
    /// Of `vocab.txt`, one token per line.
    pub fn parse(lines: &str) -> Vocabulary {
        Vocabulary(lines.lines().map(str::to_owned).collect())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// One crop being read.
pub struct Reading {
    pub tokens: Vec<i64>,
    kept: usize,
    log_confidence: f64,
}

impl Default for Reading {
    fn default() -> Self {
        Reading {
            tokens: vec![START],
            kept: 1,
            log_confidence: 0.0,
        }
    }
}

impl Reading {
    /// Takes the model's scores for the next token. False when the reading is over.
    pub fn next(&mut self, scores: &[f32]) -> bool {
        let mut best = 0;
        for (token, &score) in scores.iter().enumerate() {
            if score > scores[best] {
                best = token;
            }
        }
        if best == END || scores.is_empty() {
            return false;
        }
        let top = f64::from(scores[best]);
        let total: f64 = scores.iter().map(|&v| (f64::from(v) - top).exp()).sum();
        self.log_confidence -= total.ln();
        self.tokens.push(best as i64);
        self.kept = before_loop(&self.tokens);
        self.kept == self.tokens.len() && self.tokens.len() < LONGEST
    }

    pub fn text(&self, vocabulary: &Vocabulary) -> String {
        let read: String = self.tokens[..self.kept]
            .iter()
            .filter(|&&token| token as usize >= SPECIAL)
            .filter_map(|&token| vocabulary.0.get(token as usize))
            .map(String::as_str)
            .collect();
        clean_text(&read)
    }

    /// The mean probability of the tokens.
    pub fn confidence(&self) -> f64 {
        match self.tokens.len() - 1 {
            0 => 0.0,
            count => (self.log_confidence / count as f64).exp(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scores(best: usize) -> Vec<f32> {
        (0..8).map(|i| if i == best { 9.0 } else { 0.0 }).collect()
    }

    #[test]
    fn a_reading_ends_at_the_end_token() {
        let vocabulary = Vocabulary::parse("[PAD]\n[UNK]\n[CLS]\n[SEP]\n[MASK]\n、\nあ\nい\n");
        assert_eq!(vocabulary.len(), 8);
        let mut reading = Reading::default();
        assert_eq!(reading.confidence(), 0.0);
        for token in [5, 6, 1, 7] {
            assert!(reading.next(&scores(token)));
        }
        assert!(!reading.next(&scores(3)));
        // Without the leading comma and the unknown token.
        assert_eq!(reading.text(&vocabulary), "あい");
        let expected = 1.0 / (1.0 + 7.0 * (-9.0f64).exp());
        assert!((reading.confidence() - expected).abs() < 1e-9);
    }

    #[test]
    fn a_loop_ends_the_reading_and_is_cut() {
        let vocabulary = Vocabulary::parse("[PAD]\n[UNK]\n[CLS]\n[SEP]\n[MASK]\n、\nじ\nー\n");
        let mut reading = Reading::default();
        assert!(reading.next(&scores(6)));
        let steps = (0..).take_while(|_| reading.next(&scores(7))).count();
        assert_eq!(steps, 15);
        assert_eq!(reading.text(&vocabulary), "じーーー");
    }

    #[test]
    fn crops_become_gray_squares() {
        assert_eq!(gray(&[255, 255, 255, 255, 255, 0, 0, 255]), [255, 76]);
        let flat = input(&[255; 12], 4, 3);
        assert_eq!(flat.len(), SIDE * SIDE);
        assert!(flat.iter().all(|&v| v == 1.0));
        // Two pixels: the middle of each keeps its value, and it is mixed between them.
        let two = input(&[0, 255], 2, 1);
        assert_eq!((two[0], two[SIDE - 1]), (-1.0, 1.0));
        assert!(two[SIDE / 2].abs() < 0.02);
    }
}
