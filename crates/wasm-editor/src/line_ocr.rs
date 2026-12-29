//! Korean, Chinese and English OCR for Studio's WebAssembly core. The processing lives
//! in lilyzono-pipeline; this file only moves data across the WASM boundary.
//! Pixels come from `prepare_rgba`, model output from `ocr_token_input` and
//! text from `ocr_text_input`. Languages are numbered as in
//! `SourceLang::from_code`.
use lilyzono_pipeline::ocr::{
    language,
    lines::{self, Language},
    native::SourceLang,
};
use std::cell::RefCell;

#[derive(Default)]
struct State {
    /// By [`Language`].
    dictionaries: [Vec<String>; 3],
    images: Vec<f64>,
    tensor: Vec<f32>,
    kept: Vec<u32>,
    sample: Vec<f64>,
}
thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

const fn reader(language: u32) -> Language {
    match language {
        1 => Language::Korean,
        2 => Language::Chinese,
        _ => Language::English,
    }
}

/// Keeps the dictionary in the text buffer for `ocr_line_decode` and returns
/// how many characters it has.
#[unsafe(no_mangle)]
pub extern "C" fn ocr_line_dictionary(language: u32) -> usize {
    let dictionary = lines::parse_dictionary(&super::ocr::take_text());
    let length = dictionary.len();
    STATE.with_borrow_mut(|s| s.dictionaries[reader(language) as usize] = dictionary);
    length
}

/// Decodes the model's output into the text buffer and returns the text's
/// length in bytes. `ocr_line_kept` lists the characters it came from.
#[unsafe(no_mangle)]
pub extern "C" fn ocr_line_decode(language: u32, classes: usize) -> usize {
    STATE.with_borrow_mut(|s| {
        let dictionary = &s.dictionaries[reader(language) as usize];
        let decoded = super::ocr::with_logits(|output| lines::decode(output, classes, dictionary));
        s.kept.clear();
        for (step, class) in decoded.kept {
            s.kept.extend([step as u32, class as u32]);
        }
        super::ocr::put_text(decoded.text)
    })
}

/// How many characters `ocr_line_kept` holds, as pairs of step and class.
#[unsafe(no_mangle)]
pub extern "C" fn ocr_line_kept_count() -> usize {
    STATE.with_borrow(|s| s.kept.len() / 2)
}

#[unsafe(no_mangle)]
pub extern "C" fn ocr_line_kept() -> *const u32 {
    STATE.with_borrow(|s| s.kept.as_ptr())
}

/// Splits the region in the `prepare_rgba` buffer into lines. Returns the
/// length of `ocr_line_images`: 1 for light text, then for every line the size
/// of its image, the number of copies and eight numbers for each: left, top,
/// width and height in the region, then in the image. 0 when the buffer has
/// another size.
#[unsafe(no_mangle)]
pub extern "C" fn ocr_line_split(width: usize, height: usize, language: u32) -> usize {
    let len = width.saturating_mul(height).saturating_mul(4);
    let found = super::imaging::with_rgba(|rgba| {
        (rgba.len() == len).then(|| lines::split(rgba, width, height, reader(language)))
    });
    let Some(found) = found else { return 0 };
    STATE.with_borrow_mut(|s| {
        s.images.clear();
        s.images.push(f64::from(u8::from(found.invert)));
        for line in &found.lines {
            let image = lines::line_image(line);
            s.images
                .extend([image.width, image.height, image.draws.len() as f64]);
            for draw in image.draws {
                let from = draw.source;
                s.images.extend([
                    from.left as f64,
                    from.top as f64,
                    (from.right - from.left) as f64,
                    (from.bottom - from.top) as f64,
                    draw.left,
                    draw.top,
                    draw.width,
                    draw.height,
                ]);
            }
        }
        s.images.len()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn ocr_line_images() -> *const f64 {
    STATE.with_borrow(|s| s.images.as_ptr())
}

/// Height of the model's input.
#[unsafe(no_mangle)]
pub extern "C" fn ocr_line_height() -> usize {
    lines::LINE_HEIGHT
}

/// Builds the model's input from a line's image in the `prepare_rgba` buffer
/// and returns its width, or 0 when the buffer has another size.
#[unsafe(no_mangle)]
pub extern "C" fn ocr_line_tensor(width: usize, height: usize, invert: bool) -> usize {
    let len = width.saturating_mul(height).saturating_mul(4);
    let tensor = super::imaging::with_rgba(|rgba| {
        (len > 0 && rgba.len() == len).then(|| lines::tensor(rgba, width, height, invert))
    });
    tensor.map_or(0, |tensor| {
        STATE.with_borrow_mut(|s| s.tensor = tensor.data);
        tensor.width
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn ocr_line_input() -> *const f32 {
    STATE.with_borrow(|s| s.tensor.as_ptr())
}

/// Room for `count` regions, each 1 for dialogue and its area.
#[unsafe(no_mangle)]
pub extern "C" fn ocr_sample_input(count: usize) -> *mut f64 {
    STATE.with_borrow_mut(|s| {
        s.sample.resize(count * 2, 0.0);
        s.sample.as_mut_ptr()
    })
}

/// Replaces the regions with the indexes of those to read first when the
/// language is unknown, and returns how many there are.
#[unsafe(no_mangle)]
pub extern "C" fn ocr_language_sample() -> usize {
    STATE.with_borrow_mut(|s| {
        let regions: Vec<_> = s
            .sample
            .chunks_exact(2)
            .map(|region| (region[0] != 0.0, region[1]))
            .collect();
        let sample = lines::language_sample(&regions);
        for (slot, &index) in s.sample.iter_mut().zip(&sample) {
            *slot = index as f64;
        }
        sample.len()
    })
}

/// Whether the text in the text buffer, read with the Korean model, is Korean.
#[unsafe(no_mangle)]
pub extern "C" fn ocr_is_korean(confidence: f64) -> bool {
    lines::is_korean(&super::ocr::take_text(), confidence)
}

/// Whether the text in the text buffer has a character of the language's script.
#[unsafe(no_mangle)]
pub extern "C" fn ocr_has_script(source: u32) -> bool {
    let text = super::ocr::take_text();
    SourceLang::from_code(source).is_some_and(|source| language::has_script(&text, source))
}
