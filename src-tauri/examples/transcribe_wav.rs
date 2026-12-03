//! Modell-Check ohne Mikrofon: cargo run --example transcribe_wav -- datei.wav (16 kHz mono)
use transcribe_rs::onnx::{parakeet::{ParakeetModel, ParakeetParams}, Quantization};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let wav = std::env::args().nth(1).expect("Pfad zu einer 16-kHz-WAV-Datei angeben");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/model");
    let t = std::time::Instant::now();
    let mut model = ParakeetModel::load(&dir, &Quantization::Int8)?;
    println!("Modell geladen in {:.1?}", t.elapsed());
    let samples = transcribe_rs::audio::read_wav_samples(std::path::Path::new(&wav))?;
    let t = std::time::Instant::now();
    let text = model.transcribe_with(&samples, &ParakeetParams::default())?.text;
    println!("{:.1}s Audio in {:.1?}: {}", samples.len() as f32 / 16000.0, t.elapsed(), text.trim());
    Ok(())
}
