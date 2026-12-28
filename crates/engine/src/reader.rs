//! Finds and reads the text of a page: the light comic detector and MangaOCR, which Studio
//! otherwise runs in the browser on the processor, one balloon after another.
//!
//! On a graphics card both work in 16-bit floats (see [`onnx_float`]) and up to 40 crops are read
//! at once. All sizes are fixed: DirectML prepares a graph once for each size it sees. Without a
//! usable card the published 8-bit detector and encoder run on the processor, some views or crops
//! side by side. The decoder remembers what it worked out for the tokens before (see
//! [`onnx_steps`]).
//!
//! The models are the ones Studio uses, from the same pinned commits. Cutting crops and choosing
//! views stays with the caller; what is done to the pixels and the tokens is in crates/pipeline.

use crate::{
    Device, Engine, RETRY_AFTER, cpu_threads, files, lock,
    onnx_float::{Numbers, rewrite},
    onnx_steps::{self, MASK, PLACES, SCORES, Sizes, TOKEN},
    packs,
};
use half::{f16, slice::HalfFloatSliceExt};
use lilyzono_pipeline::{
    detections::{self, Detection, View},
    ocr::manga::{self, Reading, Vocabulary},
};
use ort::{
    ep,
    memory::{AllocationDevice, AllocatorType, MemoryInfo, MemoryType},
    session::{Session, builder::GraphOptimizationLevel},
    value::{DynValue, Tensor},
};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc,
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
/// What a card reads at once. Its work for a token hardly grows with the number of readings, that
/// for a picture does.
const CARD: Sizes = Sizes {
    looked: 8,
    looks: 5,
    seen: SEEN,
    memory: manga::LONGEST,
    steps: 8,
};
/// What the processor reads at once. Pictures one by one, because dynamic quantization would let
/// those of a run change each other's text.
const PROCESSOR: Sizes = Sizes {
    looked: 1,
    looks: 8,
    seen: SEEN,
    memory: manga::LONGEST,
    steps: 4,
};
/// Added to the score of a place that is not to be looked at. 16-bit floats have it.
const HIDDEN: f32 = -65504.0;
/// Places the encoder makes of a crop.
const SEEN: usize = 197;
const PIXELS: usize = 3 * manga::SIDE * manga::SIDE;
/// A card that takes longer than this for a batch of pictures is slower than a processor.
const SLOWEST: Duration = Duration::from_millis(1000);
/// How long [`Engine::wake_reader`] keeps a card busy, unless something is read before.
const WAKING: Duration = Duration::from_millis(250);
/// How often a card that is to stay awake gets a view to look at. On an RTX 4060 Laptop nine views
/// took 230 ms after a rest, 180 ms with a view every 100 ms, 120 ms at 50 ms and 90 ms at 25 ms,
/// where it draws 16 W instead of 7 W.
const GLANCE: Duration = Duration::from_millis(25);
/// A picture a view is made of, or a crop, has at most this many pixels.
const LARGEST: usize = 1 << 26;

struct Models {
    provider: &'static str,
    numbers: Numbers,
    /// Several for the processor, which is done sooner with some views or pictures side by side
    /// than with all threads on one. A session runs one thing at a time.
    detectors: Vec<Session>,
    encoders: Vec<Session>,
    decoder: Decoder,
    /// A view of nothing.
    white: DynValue,
}

struct Decoder {
    session: Session,
    numbers: Numbers,
    sizes: Sizes,
    /// Where it keeps values between its runs.
    device: MemoryInfo<'static>,
    /// Of the last reading. The places a new one has not reached are masked.
    memory: Vec<DynValue>,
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
    /// Until when the card is kept busy, and until when awake. None when nothing does so.
    awake: Mutex<Option<[Instant; 2]>>,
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

/// A reading, and whether it goes on.
type Going = (Reading, bool);

/// Gives each reading the scores of its next `steps` tokens, one after another, until it ends.
fn go_on(
    readings: &mut [Going],
    scores: &DynValue,
    numbers: Numbers,
    [steps, size]: [usize; 2],
) -> Result<(), String> {
    fn share<T: Sync>(
        readings: &mut [Going],
        scores: &[T],
        [steps, size]: [usize; 2],
        floats: impl Fn(&[T]) -> Vec<f32> + Copy + Send + Sync,
    ) -> bool {
        let work = move |((reading, going), scores): (&mut Going, &[T])| {
            for scores in scores.chunks(size) {
                if !*going {
                    break;
                }
                let scores = floats(scores);
                // A card that stopped responding can report success and return anything.
                if scores.iter().any(|v| !v.is_finite()) {
                    return false;
                }
                *going = reading.next(&scores);
            }
            true
        };
        let own = steps * size;
        if scores.len() < readings.len() * own {
            return false;
        }
        let part = readings.len().div_ceil(cpu_threads().max(1)).max(1);
        thread::scope(|scope| {
            let parts: Vec<_> = readings
                .chunks_mut(part)
                .zip(scores.chunks(part * own))
                .map(|(readings, scores)| {
                    scope.spawn(move || readings.iter_mut().zip(scores.chunks(own)).all(work))
                })
                .collect();
            parts.into_iter().all(|part| part.join().unwrap_or(false))
        })
    }
    let sizes = [steps, size];
    let good = match numbers {
        Numbers::HalfFloats => {
            let scores = scores.try_extract_tensor::<f16>().map_err(error)?.1;
            share(readings, scores, sizes, |half| half.to_f32_vec())
        }
        _ => {
            let scores = scores.try_extract_tensor::<f32>().map_err(error)?.1;
            share(readings, scores, sizes, <[f32]>::to_vec)
        }
    };
    good.then_some(())
        .ok_or("The page reader returned no result".into())
}

fn found_in(
    detector: &mut Session,
    numbers: Numbers,
    images: &DynValue,
    view: &View,
) -> Result<Vec<Detection>, String> {
    let outputs = detector
        .run(ort::inputs!["images" => images])
        .map_err(error)?;
    let [scores, boxes] = FOUND.map(|(name, dims)| {
        let count = dims.iter().product::<u64>() as usize;
        floats(numbers, &outputs[name], count)
    });
    Ok(detections::found(&scores?, &boxes?, view))
}

/// Works through `items` with all of these sessions, in order as far as one can tell. The first
/// error ends it.
fn share<T: Sync, R: Send>(
    sessions: &mut [Session],
    items: &[T],
    work: impl Fn(&mut Session, &T) -> Result<R, String> + Sync,
) -> Result<Vec<R>, String> {
    if let [session] = sessions {
        return items.iter().map(|item| work(session, item)).collect();
    }
    let (next, failed) = (AtomicUsize::new(0), AtomicBool::new(false));
    let mut done: Vec<(usize, Result<R, String>)> = thread::scope(|scope| {
        let (next, failed, work) = (&next, &failed, &work);
        let parts: Vec<_> = sessions
            .iter_mut()
            .take(items.len())
            .map(|session| {
                scope.spawn(move || {
                    let mut done = Vec::new();
                    while !failed.load(SeqCst) {
                        let at = next.fetch_add(1, SeqCst);
                        let Some(item) = items.get(at) else { break };
                        let result = work(session, item);
                        failed.fetch_or(result.is_err(), SeqCst);
                        done.push((at, result));
                    }
                    done
                })
            })
            .collect();
        parts
            .into_iter()
            .flat_map(|part| {
                part.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    done.sort_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, result)| result).collect()
}

/// What the decoder needs of these pictures, one plane each, by run of the encoder.
fn encode(
    encoders: &mut [Session],
    numbers: Numbers,
    looked: usize,
    pictures: &[Vec<f32>],
) -> Result<Vec<Vec<DynValue>>, String> {
    // A run always has the size its session was prepared for.
    let parts: Vec<&[Vec<f32>]> = pictures.chunks(looked).collect();
    share(encoders, &parts, |encoder, part| {
        let mut pixels = Vec::with_capacity(looked * PIXELS);
        for picture in *part {
            for _ in 0..3 {
                pixels.extend_from_slice(picture);
            }
        }
        pixels.resize(looked * PIXELS, 0.0);
        let images = tensor(numbers, vec![looked, 3, manga::SIDE, manga::SIDE], pixels)?;
        let mut outputs = encoder
            .run(ort::inputs!["pixel_values" => images])
            .map_err(error)?;
        let made = onnx_steps::picture().map(|name| outputs.remove(name));
        let made: Option<Vec<DynValue>> = made.collect();
        made.ok_or("MangaOCR returned nothing for the picture".into())
    })
}

impl Decoder {
    /// Reads so many pictures at once, from what the encoder made of them.
    fn read(&mut self, looks: &[Vec<DynValue>], count: usize) -> Result<Vec<Read>, String> {
        let mut readings: Vec<Going> = (0..count).map(|_| (Reading::default(), true)).collect();
        let Decoder {
            session,
            numbers,
            sizes,
            device,
            memory,
            vocabulary,
        } = self;
        let (numbers, sizes) = (*numbers, *sizes);
        // What is bound goes to the card then, so the pictures do only once.
        let mut binding = session.create_binding().map_err(error)?;
        for run in 0..sizes.looks {
            // The readings of a run that is not needed are not looked at.
            let look = looks.get(run).unwrap_or(&looks[0]);
            for (name, value) in onnx_steps::picture().zip(look) {
                let name = onnx_steps::look(&name, run);
                binding.bind_input(name, value).map_err(error)?;
            }
        }
        let near = MemoryInfo::default();
        binding
            .bind_output_to_device(SCORES, &near)
            .map_err(error)?;
        let mut at = 0;
        while readings.iter().any(|(_, going)| *going) {
            let token = |row| {
                let reading: Option<&Going> = readings.get(row);
                reading.and_then(|(reading, _)| reading.tokens.get(at).copied())
            };
            let ids = (0..sizes.rows()).map(|row| token(row).unwrap_or(0));
            let ids = Tensor::from_array(([sizes.rows(), 1], ids.collect::<Vec<i64>>()));
            let places = (at..at + sizes.steps).map(|place| place as i64);
            let places = Tensor::from_array(([sizes.steps, 1], places.collect::<Vec<_>>()));
            let empty = sizes.memory - at;
            let mask = (0..sizes.memory).map(|i| if i < empty { HIDDEN } else { 0.0 });
            let mask = tensor(numbers, vec![1, 1, 1, sizes.memory], mask.collect())?;
            binding
                .bind_input(TOKEN, &ids.map_err(error)?)
                .map_err(error)?;
            binding
                .bind_input(PLACES, &places.map_err(error)?)
                .map_err(error)?;
            binding.bind_input(MASK, &mask).map_err(error)?;
            for (value, (past, next, _)) in memory.iter().zip(onnx_steps::memory(sizes)) {
                binding.bind_input(past, value).map_err(error)?;
                // Anew each time: otherwise a run writes over what the last one left, which
                // is what it reads.
                binding.bind_output_to_device(next, device).map_err(error)?;
            }
            let mut outputs = session.run_binding(&binding).map_err(error)?;
            go_on(
                &mut readings,
                &outputs[SCORES],
                numbers,
                [sizes.steps, vocabulary.len()],
            )?;
            let left = onnx_steps::memory(sizes).map(|(_, next, _)| outputs.remove(next));
            let left: Option<Vec<DynValue>> = left.collect();
            *memory = left.ok_or("MangaOCR returned no memory of the text")?;
            at += sizes.steps;
        }
        Ok(readings
            .iter()
            .map(|(reading, _)| Read {
                text: reading.text(vocabulary),
                confidence: reading.confidence(),
            })
            .collect())
    }
}

impl Models {
    fn glance(&mut self) -> Result<(), String> {
        let view = View {
            left: 0.0,
            top: 0.0,
            width: 1.0,
            height: 1.0,
        };
        found_in(&mut self.detectors[0], self.numbers, &self.white, &view).map(drop)
    }

    /// Reads these pictures, one plane each.
    fn read(&mut self, pictures: &[Vec<f32>]) -> Result<Vec<Read>, String> {
        let (numbers, sizes) = (self.numbers, self.decoder.sizes);
        let (encoders, decoder) = (&mut self.encoders, &mut self.decoder);
        let mut parts = pictures.chunks(sizes.rows());
        if self.provider != "cpu" {
            let read = parts.map(|part| {
                let looks = encode(encoders, numbers, sizes.looked, part)?;
                decoder.read(&looks, part.len())
            });
            return Ok(read
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .flatten()
                .collect());
        }
        // The first are read while the encoder looks at the next.
        thread::scope(|scope| {
            let (send, looked) = mpsc::channel();
            scope.spawn(move || {
                parts.try_for_each(|part| {
                    let looks = encode(encoders, numbers, sizes.looked, part);
                    let good = looks.is_ok();
                    let heard = send.send(looks.map(|looks| (looks, part.len())));
                    (good && heard.is_ok()).then_some(())
                })
            });
            let mut texts = Vec::with_capacity(pictures.len());
            for looks in looked {
                let (looks, count) = looks?;
                texts.extend(decoder.read(&looks, count)?);
            }
            Ok(texts)
        })
    }

    /// Runs everything a page needs once: the first run of a session is slow, and a card may
    /// accept a model and then fail to run it.
    fn try_out(&mut self) -> Result<(), String> {
        self.glance()?;
        let looked = self.decoder.sizes.looked;
        let blank = vec![vec![1.0; PIXELS / 3]; looked];
        self.read(&blank)?;
        let started = Instant::now();
        encode(&mut self.encoders, self.numbers, looked, &blank)?;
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
        threads: usize,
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
                    .with_intra_threads(threads)
                    .map_err(error)?
                    // Threads that wait would take the processor from the other sessions.
                    .with_intra_op_spinning(false)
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
            let sizes = if provider == "cpu" { PROCESSOR } else { CARD };
            let all = cpu_threads();
            // On an i7-13650HX nine views took 450 ms so, and 960 one after another on 8 threads.
            let (detectors, encoders, each) = match provider {
                "cpu" => (all.min(4), all.min(3), all / 4 + 1),
                _ => (1, 1, all),
            };
            let sessions = |count: usize, model: &[u8], dims: &[(&str, usize)]| {
                let one = |_| self.reader_session(model, provider, dims, each);
                (0..count).map(one).collect::<Result<Vec<_>, _>>()
            };
            let detector = rewrite(&detector, Some(&FOUND), numbers)?;
            let [encoder, decoder] = onnx_steps::split(&encoder, &decoder, numbers, sizes)?;
            let looked = [
                ("batch_size", sizes.looked),
                ("num_channels", 3),
                ("height", manga::SIDE),
                ("width", manga::SIDE),
            ];
            let one = [("batch_size", sizes.rows()), ("decoder_sequence_length", 1)];
            let device = match provider {
                "cuda" => AllocationDevice::CUDA,
                "directml" => AllocationDevice::DIRECTML,
                _ => AllocationDevice::CPU,
            };
            let empty = onnx_steps::memory(sizes)
                .map(|(.., size)| tensor(numbers, size.into(), vec![0.0; size.iter().product()]));
            let side = detections::INPUT_SIDE;
            Ok::<Models, String>(Models {
                provider,
                numbers,
                detectors: sessions(detectors, &detector, &[("N", 1)])?,
                encoders: sessions(encoders, &encoder, &looked)?,
                decoder: Decoder {
                    session: self.reader_session(&decoder, provider, &one, all)?,
                    numbers,
                    sizes,
                    device: MemoryInfo::new(device, 0, AllocatorType::Device, MemoryType::Default)
                        .map_err(error)?,
                    memory: empty.collect::<Result<_, _>>()?,
                    vocabulary: Vocabulary::parse(&vocabulary),
                },
                white: tensor(numbers, vec![1, 3, side, side], vec![1.0; 3 * side * side])?,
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
                models.try_out()?;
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
    /// first tenths of a second of a page would go into raising it. For as long as `stay` it is
    /// kept from slowing down again.
    pub fn wake_reader(self: &Arc<Self>, stay: Duration) {
        let loaded = self.reader.loaded();
        if loaded.is_none_or(|provider| provider == "cpu") {
            return;
        }
        let now = Instant::now();
        let times = [now + WAKING, now + stay.max(WAKING)];
        if lock(&self.reader.awake).replace(times).is_some() {
            return;
        }
        let engine = Arc::clone(self);
        thread::spawn(move || {
            loop {
                let started = Instant::now();
                if !engine.glance() {
                    break;
                }
                let took = started.elapsed();
                let mut awake = lock(&engine.reader.awake);
                let now = Instant::now();
                let busy = match *awake {
                    Some([busy, end]) if now < end => now < busy,
                    _ => {
                        *awake = None;
                        return;
                    }
                };
                drop(awake);
                if !busy || engine.reader.asked.load(SeqCst) > 0 {
                    // A slow card gets as much rest as work.
                    thread::sleep(GLANCE.saturating_sub(took).max(took));
                }
            }
            *lock(&engine.reader.awake) = None;
        });
    }

    /// Lets the card look at nothing, unless it has work. False when it cannot.
    fn glance(&self) -> bool {
        if self.reader.asked.load(SeqCst) > 0 {
            return true;
        }
        let Ok(mut models) = self.reader.models[Device::Gpu.index()].try_lock() else {
            return true;
        };
        models
            .as_mut()
            .is_some_and(|models| models.glance().is_ok())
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
        self.read_views_while(rgba, [width, height], views, device, &|| true)
    }

    /// The same, but it ends early when the result is no longer `wanted`.
    pub(crate) fn read_views_while(
        &self,
        rgba: &[u8],
        [width, height]: [usize; 2],
        views: &[View],
        device: Device,
        wanted: &(dyn Fn() -> bool + Sync),
    ) -> Result<(Vec<Vec<Detection>>, &'static str), String> {
        if width.saturating_mul(height) > LARGEST {
            return Err("The page is too large".into());
        }
        if !views
            .iter()
            .all(|view| detections::fits(rgba, width, height, view))
        {
            return Err("Expected a page of RGBA bytes and views inside it".into());
        }
        let (found, provider) = self.with_reader(device, |models| {
            let numbers = models.numbers;
            let side = detections::INPUT_SIDE;
            let input = &|view| {
                let input = detections::input(rgba, width, height, view);
                let input = input.ok_or("The view is not inside the page")?;
                tensor(numbers, vec![1, 3, side, side], input)
            };
            // The first view is looked at while the others are still being made.
            thread::scope(|scope| {
                let made: Vec<_> = views
                    .iter()
                    .map(|view| (view, Mutex::new(Some(scope.spawn(move || input(view))))))
                    .collect();
                share(&mut models.detectors, &made, |detector, (view, input)| {
                    // No error: that would close the models, as if the card were lost.
                    if !wanted() {
                        return Ok(None);
                    }
                    let input = lock(input).take().ok_or("The view was looked at before")?;
                    let input = input.join().map_err(|_| "Could not prepare the view")??;
                    found_in(detector, numbers, &input, view).map(Some)
                })
                .map(|found| found.into_iter().collect::<Option<Vec<_>>>())
            })
        })?;
        Ok((found.ok_or("A newer picture has come")?, provider))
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
        self.with_reader(device, |models| models.read(&pictures))
    }
}
