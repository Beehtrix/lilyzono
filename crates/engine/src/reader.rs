//! Finds and reads the text of a page: the light comic detector and MangaOCR, which Studio
//! otherwise runs in the browser on the processor, one balloon after another.
//!
//! On a graphics card both work in 16-bit floats (see [`onnx_float`]) and up to [`BATCH`] crops
//! are read at once. The decoder has no cache and takes all of a reading's tokens at each step, so
//! its sessions have a fixed length: DirectML prepares a graph once for each size it sees. Without
//! a usable card the published 8-bit models run on the processor, each crop on its own, because
//! dynamic quantization would let the crops of a batch change each other's text.
//!
//! The models are the ones Studio uses, from the same pinned commits. Cutting crops and choosing
//! views stays with the caller; what is done to the pixels and the tokens is in crates/pipeline.

use crate::{
    Device, Engine, RETRY_AFTER, cpu_threads, files, lock,
    onnx_float::{Changes, Numbers, POSITION, rewrite},
    packs,
};
use half::{f16, slice::HalfFloatSliceExt};
use lilyzono_pipeline::{
    detections::{self, Detection, View},
    ocr::manga::{self, Reading, Vocabulary},
};
use ort::{
    ep,
    session::{Session, builder::GraphOptimizationLevel},
    value::{DynValue, Tensor},
};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};

const DETECTOR: files::Pinned = files::Pinned {
    name: "comic-detector-v4-s-int8.onnx",
    url: "https://huggingface.co/ogkalu/comic-text-and-bubble-detector/resolve/16e8a622f91fabc6b5b65c96d32d1183f8843546/detector-v4-s_int8.onnx",
    sha256: "5fe9e4f576e49d4e7e8b0e029d6d3cdc252abd4694113e1cae120e62c931ea79",
    bytes: 11_120_765,
};
const ENCODER: files::Pinned = files::Pinned {
    name: "manga-ocr-encoder-q8.onnx",
    url: "https://huggingface.co/kimchireader/manga-ocr-onnx-q8/resolve/8e15f1319f1ed70b9560a39f42340dd19ee49f92/onnx/encoder_model_quantized.onnx",
    sha256: "b526dccf064fcb0bcfdb425a64c0a3b1a4f45c4b9961eb1dc0f14e143b8c4b2d",
    bytes: 87_007_436,
};
const DECODER: files::Pinned = files::Pinned {
    name: "manga-ocr-decoder-q8.onnx",
    url: "https://huggingface.co/kimchireader/manga-ocr-onnx-q8/resolve/8e15f1319f1ed70b9560a39f42340dd19ee49f92/onnx/decoder_model_merged_quantized.onnx",
    sha256: "31fabafa8ced08010d8c4851880afe1d8c062284606ea8ef3eb779637f022dd9",
    bytes: 29_643_116,
};
const VOCABULARY: files::Pinned = files::Pinned {
    name: "manga-ocr-vocab.txt",
    url: "https://huggingface.co/kimchireader/manga-ocr-onnx-q8/resolve/8e15f1319f1ed70b9560a39f42340dd19ee49f92/vocab.txt",
    sha256: "344fbb6b8bf18c57839e924e2c9365434697e0227fac00b88bb4899b78aa594d",
    bytes: 24_072,
};

/// The detector ends in choosing its best boxes with 64-bit integers, which DirectML refuses.
/// [`detections::found`] does that from these two: the scores of each box, and their edges.
const FOUND: [(&str, &[u64]); 2] = [("view_74", &[1, 900]), ("stack_10", &[1, 300, 4])];
/// The decoder's last hidden states. Only the newest place needs scores.
const LAST_HIDDEN: &str =
    "/decoder/bert/encoder/layer.1/output/LayerNorm/LayerNormalization_output_0";

const BATCH: usize = 16;
/// Lengths of the decoder's sessions on a card. Few texts outgrow the third, so the last is
/// opened when one does.
const LENGTHS: [usize; 4] = [16, 32, 64, manga::LONGEST];
/// Places the encoder makes of a crop.
const PLACES: usize = 197;
const PIXELS: usize = 3 * manga::SIDE * manga::SIDE;
/// A card that takes longer than this for a batch of pictures is slower than a processor.
const SLOWEST: Duration = Duration::from_millis(1000);
/// How long [`Engine::wake_reader`] keeps a card busy.
const AWAKE: Duration = Duration::from_millis(250);
/// A picture a view is made of, or a crop, has at most this many pixels.
const LARGEST: usize = 1 << 26;

struct Models {
    provider: &'static str,
    numbers: Numbers,
    detector: Session,
    encoder: Session,
    /// By length on a card; on the processor one takes every length.
    decoders: Vec<(usize, Option<Session>)>,
    decoder: Vec<u8>,
    vocabulary: Vocabulary,
}

#[derive(Default)]
pub(crate) struct Reader {
    /// Indexed by [`Device`].
    models: [Mutex<Option<Models>>; 2],
    /// What the models for the card were opened with, for `/status`, which must not wait.
    loaded: Mutex<Option<&'static str>>,
    preparing: AtomicBool,
    /// Bytes that came of the files that are being fetched, and of how many.
    fetching: Mutex<Option<(u64, u64)>>,
    failed_at: Mutex<Option<Instant>>,
    /// Why the processor reads in place of the card, or nothing does.
    trouble: Mutex<Option<String>>,
    /// Requests that wait or run, so that keeping the card awake gives way.
    asked: AtomicUsize,
}

impl Reader {
    pub fn loaded(&self) -> Option<&'static str> {
        *lock(&self.loaded)
    }

    /// For `/status`.
    pub fn status(&self) -> Value {
        let error = lock(&self.trouble).clone();
        if let Some(provider) = self.loaded() {
            json!({"phase": "ready", "provider": provider, "error": error})
        } else if let Some((received, total)) = *lock(&self.fetching) {
            json!({"phase": "downloading", "received": received, "total": total})
        } else if self.preparing.load(SeqCst) {
            json!({"phase": "loading"})
        } else if lock(&self.failed_at).is_some() {
            json!({"phase": "failed", "error": error})
        } else {
            json!({"phase": "idle"})
        }
    }
}

/// One crop: RGBA pixels, row by row.
pub struct Crop<'a> {
    pub width: usize,
    pub height: usize,
    pub rgba: &'a [u8],
}

pub struct Read {
    pub text: String,
    pub confidence: f64,
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn tensor(numbers: Numbers, dims: Vec<usize>, values: Vec<f32>) -> Result<DynValue, String> {
    Ok(match numbers {
        Numbers::HalfFloats => {
            let mut halves = vec![f16::ZERO; values.len()];
            halves.convert_from_f32_slice(&values);
            Tensor::from_array((dims, halves))
                .map_err(error)?
                .into_dyn()
        }
        _ => Tensor::from_array((dims, values))
            .map_err(error)?
            .into_dyn(),
    })
}

fn floats(numbers: Numbers, value: &DynValue, count: usize) -> Result<Vec<f32>, String> {
    let values = match numbers {
        Numbers::HalfFloats => value
            .try_extract_tensor::<f16>()
            .map_err(error)?
            .1
            .to_f32_vec(),
        _ => value.try_extract_tensor::<f32>().map_err(error)?.1.to_vec(),
    };
    // A card that stopped responding can report success and return anything.
    if values.len() != count || values.iter().any(|v| !v.is_finite()) {
        return Err("The page reader returned no result".into());
    }
    Ok(values)
}

/// Works through `items` on several threads, in order.
fn each<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = cpu_threads().min(items.len()).max(1);
    let size = items.len().div_ceil(threads).max(1);
    thread::scope(|scope| {
        let parts: Vec<_> = items
            .chunks(size)
            .map(|part| scope.spawn(|| part.iter().map(&work).collect::<Vec<R>>()))
            .collect();
        parts
            .into_iter()
            .flat_map(|part| {
                part.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    })
}

impl Models {
    fn detect(&mut self, input: Vec<f32>, view: &View) -> Result<Vec<Detection>, String> {
        let side = detections::INPUT_SIDE;
        let images = tensor(self.numbers, vec![1, 3, side, side], input)?;
        let outputs = self
            .detector
            .run(ort::inputs!["images" => images])
            .map_err(error)?;
        let [scores, boxes] = FOUND.map(|(name, dims)| {
            let count = dims.iter().product::<u64>() as usize;
            floats(self.numbers, &outputs[name], count)
        });
        Ok(detections::found(&scores?, &boxes?, view))
    }

    fn encode(&mut self, pixels: Vec<f32>) -> Result<DynValue, String> {
        let dims = vec![pixels.len() / PIXELS, 3, manga::SIDE, manga::SIDE];
        let images = tensor(self.numbers, dims, pixels)?;
        let mut outputs = self
            .encoder
            .run(ort::inputs!["pixel_values" => images])
            .map_err(error)?;
        outputs
            .remove("last_hidden_state")
            .ok_or("MangaOCR returned no hidden states".into())
    }

    /// The scores for the token after `at` tokens, for each reading of the batch.
    fn step(
        &mut self,
        engine: &Engine,
        hidden: &DynValue,
        rows: usize,
        at: usize,
        token: impl Fn(usize, usize) -> i64,
    ) -> Result<Vec<f32>, String> {
        let fixed = self.numbers != Numbers::Bytes;
        let slot = if fixed {
            LENGTHS
                .iter()
                .position(|&length| at <= length)
                .ok_or("The text is too long")?
        } else {
            0
        };
        let length = if fixed { LENGTHS[slot] } else { at };
        if self.decoders[slot].1.is_none() {
            let session = engine.reader_session(
                &self.decoder,
                self.provider,
                &[
                    ("batch_size", BATCH),
                    ("decoder_sequence_length", length),
                    ("encoder_sequence_length", PLACES),
                ],
            )?;
            self.decoders[slot].1 = Some(session);
        }
        let ids: Vec<i64> = (0..rows)
            .flat_map(|row| (0..length).map(move |i| (row, i)))
            .map(|(row, i)| if i < at { token(row, i) } else { 0 })
            .collect();
        let ids = Tensor::from_array((vec![rows, length], ids)).map_err(error)?;
        let position = Tensor::from_array((vec![1usize], vec![at as i64 - 1])).map_err(error)?;
        let decoder = self.decoders[slot].1.as_mut().expect("opened above");
        let outputs = decoder
            .run(ort::inputs![
                "input_ids" => ids,
                "encoder_hidden_states" => hidden,
                POSITION => position,
            ])
            .map_err(error)?;
        floats(
            self.numbers,
            &outputs["logits"],
            rows * self.vocabulary.len(),
        )
    }

    /// Reads these pictures, one plane each, at once.
    fn read(&mut self, engine: &Engine, pictures: &[Vec<f32>]) -> Result<Vec<Read>, String> {
        // On a card the batch always has the size its sessions were prepared for.
        let rows = if self.numbers == Numbers::Bytes {
            pictures.len()
        } else {
            BATCH
        };
        let mut pixels = Vec::with_capacity(rows * PIXELS);
        for picture in pictures {
            for _ in 0..3 {
                pixels.extend_from_slice(picture);
            }
        }
        pixels.resize(rows * PIXELS, 0.0);
        let hidden = self.encode(pixels)?;
        let mut readings: Vec<(Reading, bool)> = pictures
            .iter()
            .map(|_| (Reading::default(), true))
            .collect();
        let mut at = 1;
        while readings.iter().any(|(_, going)| *going) {
            let token = |row: usize, i: usize| {
                let tokens = readings.get(row).map(|(reading, _)| &reading.tokens);
                tokens
                    .and_then(|tokens| tokens.get(i))
                    .copied()
                    .unwrap_or(0)
            };
            let scores = self.step(engine, &hidden, rows, at, token)?;
            let size = self.vocabulary.len();
            for ((reading, going), scores) in readings.iter_mut().zip(scores.chunks(size)) {
                *going = *going && reading.next(scores);
            }
            at += 1;
        }
        Ok(readings
            .iter()
            .map(|(reading, _)| Read {
                text: reading.text(&self.vocabulary),
                confidence: reading.confidence(),
            })
            .collect())
    }

    /// Runs everything a page needs once: the first run of a session is slow, and a card may
    /// accept a model and then fail to run it.
    fn try_out(&mut self, engine: &Engine) -> Result<(), String> {
        let side = detections::INPUT_SIDE;
        let view = View {
            left: 0.0,
            top: 0.0,
            width: 1.0,
            height: 1.0,
        };
        self.detect(vec![1.0; 3 * side * side], &view)?;
        let hidden = self.encode(vec![1.0; BATCH * PIXELS])?;
        for length in &LENGTHS[..LENGTHS.len() - 1] {
            self.step(engine, &hidden, BATCH, *length, |_, _| manga::START)?;
        }
        let started = Instant::now();
        self.encode(vec![1.0; BATCH * PIXELS])?;
        if started.elapsed() > SLOWEST {
            return Err("The graphics card is slower than the processor".into());
        }
        Ok(())
    }
}

impl Engine {
    fn reader_session(
        &self,
        model: &[u8],
        provider: &str,
        dims: &[(&str, usize)],
    ) -> Result<Session, String> {
        let mut builder = Session::builder(&self.environment()?)
            .map_err(error)?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(error)?;
        for (name, size) in dims {
            builder = builder
                .with_dimension_override(*name, *size as i64)
                .map_err(error)?;
        }
        let provider = match provider {
            "cuda" => ep::CUDA::default()
                .with_arena_extend_strategy(ep::ArenaExtendStrategy::SameAsRequested)
                .build(),
            "directml" => {
                builder = builder.with_memory_pattern(false).map_err(error)?;
                ep::DirectML::default()
                    .with_performance_preference(
                        ep::directml::PerformancePreference::HighPerformance,
                    )
                    .with_device_filter(ep::directml::DeviceFilter::Gpu)
                    .build()
            }
            _ => {
                return builder
                    .with_intra_threads(cpu_threads())
                    .map_err(error)?
                    .commit_from_memory(model)
                    .map_err(error);
            }
        };
        builder
            .with_execution_providers([provider.error_on_failure()])
            .map_err(error)?
            .commit_from_memory(model)
            .map_err(error)
    }

    fn open_reader(&self, device: Device) -> Result<Models, String> {
        let pinned = [DETECTOR, ENCODER, DECODER, VOCABULARY];
        let total = pinned.iter().map(|file| file.bytes).sum();
        let mut before = 0;
        let mut contents = pinned.map(|file| {
            let path = files::ensure(&self.models_dir, &file, |received, _| {
                *lock(&self.reader.fetching) = Some((before + received, total));
            });
            before += file.bytes;
            path.and_then(|path| fs::read(&path).map_err(|e| format!("{}: {e}", path.display())))
        });
        *lock(&self.reader.fetching) = None;
        let mut file = |index: usize| std::mem::replace(&mut contents[index], Ok(Vec::new()));
        let (detector, encoder, decoder) = (file(0)?, file(1)?, file(2)?);
        let vocabulary = String::from_utf8(file(3)?).map_err(error)?;
        let open = |provider: &'static str, numbers: Numbers| {
            let cut = Changes {
                outputs: Some(&FOUND),
                ..Changes::default()
            };
            let newest = Changes {
                only_at: Some(LAST_HIDDEN),
                ..Changes::default()
            };
            let batch: &[(&str, usize)] = match numbers {
                Numbers::Bytes => &[],
                _ => &[
                    ("batch_size", BATCH),
                    ("num_channels", 3),
                    ("height", manga::SIDE),
                    ("width", manga::SIDE),
                ],
            };
            let session = |model: &[u8], changes: &Changes, dims: &[(&str, usize)]| {
                self.reader_session(&rewrite(model, changes, numbers)?, provider, dims)
            };
            let decoder = rewrite(&decoder, &newest, numbers)?;
            Ok::<Models, String>(Models {
                provider,
                numbers,
                detector: session(&detector, &cut, &[("N", 1)])?,
                encoder: session(&encoder, &Changes::default(), batch)?,
                decoders: match numbers {
                    Numbers::Bytes => {
                        vec![(0, Some(self.reader_session(&decoder, provider, &[])?))]
                    }
                    _ => LENGTHS.map(|length| (length, None)).into(),
                },
                decoder,
                vocabulary: Vocabulary::parse(&vocabulary),
            })
        };
        if device == Device::Gpu && self.active.is_none_or(|pack| pack.id != packs::OPENVINO.id) {
            // ONNX Runtime has no 16-bit versions of some of these steps for CUDA.
            let (provider, numbers) = if self.active.is_some() {
                ("cuda", Numbers::Floats)
            } else {
                ("directml", Numbers::HalfFloats)
            };
            let models = open(provider, numbers).and_then(|mut models| {
                models.try_out(self)?;
                Ok(models)
            });
            match models {
                Ok(models) => return Ok(models),
                Err(error) => *lock(&self.reader.trouble) = Some(error),
            }
        }
        open("cpu", Numbers::Bytes)
    }

    fn with_reader<R>(
        &self,
        device: Device,
        mut work: impl FnMut(&mut Models) -> Result<R, String>,
    ) -> Result<(R, &'static str), String> {
        self.reader.asked.fetch_add(1, SeqCst);
        let result = (|| {
            for again in [true, false] {
                let mut models = lock(&self.reader.models[device.index()]);
                if models.is_none() {
                    let opened = self.open_reader(device)?;
                    if device == Device::Gpu {
                        *lock(&self.reader.loaded) = Some(opened.provider);
                    }
                    *models = Some(opened);
                }
                let open = models.as_mut().expect("opened above");
                match work(open) {
                    Ok(result) => return Ok((result, open.provider)),
                    // See `Engine::with_model`: a lost card stays lost until nothing is open on it.
                    Err(_) if again && open.provider != "cpu" => {
                        *models = None;
                        drop(models);
                        self.close_card_models();
                    }
                    Err(error) => return Err(error),
                }
            }
            unreachable!("the second round returns")
        })();
        self.reader.asked.fetch_sub(1, SeqCst);
        result
    }

    /// Downloads and opens the reader in the background. Safe to call repeatedly.
    pub fn prepare_reader(self: &Arc<Self>) {
        let waiting = lock(&self.reader.failed_at).is_some_and(|at| at.elapsed() < RETRY_AFTER);
        if waiting || self.reader.loaded().is_some() || self.reader.preparing.swap(true, SeqCst) {
            return;
        }
        let engine = Arc::clone(self);
        thread::spawn(move || {
            engine.open_reader_now();
            engine.reader.preparing.store(false, SeqCst);
        });
    }

    /// Returns when the reader is open or cannot be.
    pub(crate) fn open_reader_now(&self) {
        let result = self.with_reader(Device::Gpu, |_| Ok(()));
        *lock(&self.reader.failed_at) = result.is_err().then(Instant::now);
        if let Err(error) = result {
            *lock(&self.reader.trouble) = Some(error);
        }
    }

    /// Lets go of what the reader has open on a card.
    pub(crate) fn close_card_reader(&self) {
        *lock(&self.reader.models[Device::Gpu.index()]) = None;
    }

    /// Something to read is about to come. A card that rests has slowed its clock down, and the
    /// first tenths of a second of a page would go into raising it.
    pub fn wake_reader(self: &Arc<Self>) {
        if self
            .reader
            .loaded()
            .is_none_or(|provider| provider == "cpu")
        {
            return;
        }
        let engine = Arc::clone(self);
        thread::spawn(move || {
            let started = Instant::now();
            let side = detections::INPUT_SIDE;
            let view = View {
                left: 0.0,
                top: 0.0,
                width: 1.0,
                height: 1.0,
            };
            while started.elapsed() < AWAKE && engine.reader.asked.load(SeqCst) == 0 {
                let Ok(mut models) = engine.reader.models[Device::Gpu.index()].try_lock() else {
                    return;
                };
                let Some(models) = models.as_mut() else {
                    return;
                };
                if models.detect(vec![1.0; 3 * side * side], &view).is_err() {
                    return;
                }
            }
        });
    }

    /// What the detector finds in each view of an RGBA page, surest first.
    pub fn read_views(
        &self,
        rgba: &[u8],
        width: usize,
        height: usize,
        views: &[View],
        device: Device,
    ) -> Result<(Vec<Vec<Detection>>, &'static str), String> {
        if width.saturating_mul(height) > LARGEST {
            return Err("The page is too large".into());
        }
        let inputs = each(views, |view| detections::input(rgba, width, height, view));
        let inputs: Option<Vec<Vec<f32>>> = inputs.into_iter().collect();
        let inputs = inputs.ok_or("Expected a page of RGBA bytes and views inside it")?;
        self.with_reader(device, |models| {
            let views = inputs.iter().zip(views);
            views
                .map(|(input, view)| models.detect(input.clone(), view))
                .collect()
        })
    }

    /// The Japanese text in each crop.
    pub fn read_crops(
        &self,
        crops: &[Crop],
        device: Device,
    ) -> Result<(Vec<Read>, &'static str), String> {
        let sized = |crop: &Crop| {
            let area = crop.width.checked_mul(crop.height);
            area.is_some_and(|area| (1..=LARGEST).contains(&area) && crop.rgba.len() == area * 4)
        };
        if !crops.iter().all(sized) {
            return Err("Expected crops of RGBA bytes".into());
        }
        let pictures = each(crops, |crop| {
            manga::input(&manga::gray(crop.rgba), crop.width, crop.height)
        });
        self.with_reader(device, |models| {
            let batch = if models.numbers == Numbers::Bytes {
                1
            } else {
                BATCH
            };
            let mut texts = Vec::with_capacity(pictures.len());
            for part in pictures.chunks(batch) {
                texts.extend(models.read(self, part)?);
            }
            Ok(texts)
        })
    }
}
