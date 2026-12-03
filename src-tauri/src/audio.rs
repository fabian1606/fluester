//! Mikrofonaufnahme. Der cpal-Stream ist nicht `Send`, deshalb lebt er in
//! einem eigenen Thread, der über einen Kanal gesteuert wird.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

pub const TARGET_RATE: u32 = 16_000;

pub enum Cmd {
    Start,
    /// Beendet die Aufnahme und liefert 16-kHz-Mono zurück.
    Stop(Sender<Vec<f32>>),
    Cancel,
}

struct Active {
    _stream: cpal::Stream,
    buf: Arc<Mutex<Vec<f32>>>,
    rate: u32,
}

pub fn spawn(app: AppHandle) -> Sender<Cmd> {
    let (tx, rx) = channel::<Cmd>();
    std::thread::spawn(move || {
        let mut active: Option<Active> = None;
        for cmd in rx {
            match cmd {
                Cmd::Start => {
                    active = match start(&app) {
                        Ok(a) => Some(a),
                        Err(e) => {
                            crate::logf!("Mikrofon: {e}");
                            None
                        }
                    }
                }
                Cmd::Stop(reply) => {
                    let samples = active
                        .take()
                        .map(|a| {
                            let raw = std::mem::take(&mut *a.buf.lock().unwrap());
                            resample(&raw, a.rate)
                        })
                        .unwrap_or_default();
                    let _ = reply.send(samples);
                }
                Cmd::Cancel => active = None,
            }
        }
    });
    tx
}

fn start(app: &AppHandle) -> Result<Active, String> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or("kein Eingabegerät gefunden")?;
    let config = device.default_input_config().map_err(|e| e.to_string())?;
    let channels = config.channels() as usize;
    let rate = config.sample_rate().0;
    let buf = Arc::new(Mutex::new(Vec::<f32>::with_capacity(rate as usize * 30)));

    // Mischt auf Mono, sammelt die Samples und meldet ~30x pro Sekunde den Pegel.
    let sink = {
        let buf = buf.clone();
        let app = app.clone();
        let mut last = Instant::now();
        let (mut sum, mut n) = (0f32, 0usize);
        move |frames: &mut dyn Iterator<Item = f32>| {
            let mut b = buf.lock().unwrap();
            for s in frames {
                b.push(s);
                sum += s * s;
                n += 1;
            }
            if last.elapsed() >= Duration::from_millis(33) && n > 0 {
                let db = 20.0 * (sum / n as f32).sqrt().max(1e-6).log10();
                let level = ((db + 55.0) / 40.0).clamp(0.0, 1.0);
                let _ = app.emit("level", level);
                last = Instant::now();
                sum = 0.0;
                n = 0;
            }
        }
    };
    let err = |e| crate::logf!("Audiostream: {e}");
    let cfg: cpal::StreamConfig = config.clone().into();

    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => {
            let mut sink = sink;
            device.build_input_stream(
                &cfg,
                move |d: &[f32], _: &_| {
                    sink(&mut d.chunks(channels).map(|c| c.iter().sum::<f32>() / channels as f32))
                },
                err,
                None,
            )
        }
        cpal::SampleFormat::I16 => {
            let mut sink = sink;
            device.build_input_stream(
                &cfg,
                move |d: &[i16], _: &_| {
                    sink(&mut d.chunks(channels).map(|c| {
                        c.iter().map(|&s| s as f32 / 32768.0).sum::<f32>() / channels as f32
                    }))
                },
                err,
                None,
            )
        }
        other => return Err(format!("Sample-Format {other:?} wird nicht unterstützt")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;

    Ok(Active { _stream: stream, buf, rate })
}

/// Einfaches Resampling per Mittelung über das Quellfenster – für
/// Spracherkennung (meist 48 kHz → 16 kHz) völlig ausreichend.
fn resample(input: &[f32], from: u32) -> Vec<f32> {
    if from == TARGET_RATE {
        return input.to_vec();
    }
    let ratio = from as f64 / TARGET_RATE as f64;
    let n = (input.len() as f64 / ratio) as usize;
    (0..n)
        .map(|i| {
            let a = (i as f64 * ratio) as usize;
            let b = (((i + 1) as f64 * ratio) as usize).clamp(a + 1, input.len());
            input[a..b].iter().sum::<f32>() / (b - a) as f32
        })
        .collect()
}
