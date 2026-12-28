//! Times the page reader and compares it with the same models on the processor.
//!
//! cargo run --release --example read -- <onnxruntime.dll or packs dir> <models dir> <pages dir> [gpu|cpu] [limit]
//!
//! Each page is looked at whole and in the views for small effects, and every text found is read.
//! Prints the times in milliseconds and the texts.

use lilyzono_engine::{Device, Engine, reader::Crop};
use lilyzono_pipeline::detections::{View, effect_views};
use std::{path::PathBuf, thread, time::Duration, time::Instant};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [runtime, models, pages, ..] = &args[..] else {
        eprintln!(
            "usage: read <onnxruntime library or packs dir> <models dir> <pages dir> [gpu|cpu] [limit]"
        );
        std::process::exit(2);
    };
    let cpu = args.get(3).map(String::as_str) == Some("cpu");
    let device = if cpu { Device::Cpu } else { Device::Gpu };
    let limit = args
        .get(4)
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX);
    let runtime = PathBuf::from(runtime);
    let engine = if runtime.is_dir() {
        Engine::with_packs(runtime.join("none.dll"), models.into(), runtime)
    } else {
        Engine::new(runtime, models.into())
    };
    let started = Instant::now();
    let white = vec![255u8; 64 * 64 * 4];
    let crop = Crop {
        width: 64,
        height: 64,
        rgba: &white,
    };
    let (_, provider) = engine.read_crops(&[crop], device).expect("open the reader");
    println!("{provider}, opened in {} ms", started.elapsed().as_millis());
    println!("{}", engine.status()["reader"]);
    let mut pages: Vec<PathBuf> = std::fs::read_dir(pages)
        .expect("pages dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    pages.sort();
    for page in pages.iter().take(limit) {
        let Ok(image) = image::open(page) else {
            continue;
        };
        let image = image.to_rgba8();
        let (width, height) = (image.width() as usize, image.height() as usize);
        let whole = View {
            left: 0.0,
            top: 0.0,
            width: width as f64,
            height: height as f64,
        };
        let mut views = vec![whole];
        views.extend(effect_views(width as f64, height as f64));
        if std::env::var_os("READ_REST").is_some() {
            thread::sleep(Duration::from_secs(4));
            engine.wake_reader(Duration::ZERO);
            thread::sleep(Duration::from_millis(150));
        }
        let started = Instant::now();
        let (found, _) = engine
            .read_views(image.as_raw(), width, height, &views, device)
            .expect("find text");
        let looked = started.elapsed();
        let crops: Vec<(usize, usize, Vec<u8>)> = found[0]
            .iter()
            .filter(|d| d.score >= 0.3 && d.label > 0.0)
            .map(|d| {
                let (left, top) = (d.left.max(0.0) as u32, d.top.max(0.0) as u32);
                let (w, h) = (
                    (d.right as u32).min(width as u32) - left,
                    (d.bottom as u32).min(height as u32) - top,
                );
                let part =
                    image::imageops::crop_imm(&image, left, top, w.max(1), h.max(1)).to_image();
                (
                    part.width() as usize,
                    part.height() as usize,
                    part.into_raw(),
                )
            })
            .collect();
        let crops: Vec<Crop> = crops
            .iter()
            .map(|(width, height, rgba)| Crop {
                width: *width,
                height: *height,
                rgba,
            })
            .collect();
        let started = Instant::now();
        let read = if crops.is_empty() {
            Vec::new()
        } else {
            engine.read_crops(&crops, device).expect("read").0
        };
        println!(
            "{}: {} views {} ms, {} crops {} ms",
            page.file_name().unwrap_or_default().to_string_lossy(),
            views.len(),
            looked.as_millis(),
            crops.len(),
            started.elapsed().as_millis()
        );
        for read in read {
            println!("  {:.3} {}", read.confidence, read.text);
        }
    }
}
