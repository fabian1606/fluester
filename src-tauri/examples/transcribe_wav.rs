//! Modell-Check ohne Mikrofon: cargo run --release --example transcribe_wav -- datei.wav (16 kHz mono)
//! Nutzt dieselbe Stückelung wie die App, funktioniert also auch mit langen Aufnahmen.
use transcribe_rs::onnx::{parakeet::ParakeetModel, Quantization};
use transcribe_rs::transcriber::{EnergyAdaptiveChunked, EnergyAdaptiveConfig, Transcriber};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let wav = std::env::args().nth(1).expect("Pfad zu einer 16-kHz-WAV-Datei angeben");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/model");
    let t = std::time::Instant::now();
    let mut model = ParakeetModel::load(&dir, &Quantization::Int8)?;
    println!("Modell geladen in {:.1?}", t.elapsed());
    let samples = transcribe_rs::audio::read_wav_samples(std::path::Path::new(&wav))?;
    let t = std::time::Instant::now();
    let mut chunker = EnergyAdaptiveChunked::new(
        EnergyAdaptiveConfig { target_chunk_secs: 45.0, search_window_secs: 8.0, padding_secs: 0.2, ..Default::default() },
        Default::default(),
    );
    let text = chunker.transcribe(&mut model, &samples)?.text;
    println!("{:.1}s Audio in {:.1?}:\n{}", samples.len() as f32 / 16000.0, t.elapsed(), text.trim());
    Ok(())
}
