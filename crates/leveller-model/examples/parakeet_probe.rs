//! Transcribe a 16 kHz mono WAV with a transducer, to check the port against
//! the reference: `parakeet_probe <model dir> <spec id> <file.wav>`.
fn main() {
    let args: Vec<String> = std::env::args().collect();
    // SAFETY: single-threaded, before anything reads the environment.
    unsafe { std::env::set_var("AUDIO_LEVELLER_MODELS", &args[1]) };
    let spec = leveller_model::transcriber::transcriber(&args[2]).expect("a known transcriber");
    let bytes = std::fs::read(&args[3]).expect("the recording");
    let audio = leveller_wav::decode(&bytes).expect("a WAV");
    let mut samples = audio.signal.to_mono();
    if let Some(from) = args.get(4) {
        samples.drain(..from.parse::<usize>().unwrap() * 16000);
    }
    let t = std::time::Instant::now();
    let model = leveller_model::tdt::Tdt::load(spec).expect("the model");
    println!("loaded in {:?}", t.elapsed());
    let t = std::time::Instant::now();
    let words = model.transcribe(&samples, &|_| {}).expect("a transcript");
    println!("transcribed {:.1} s in {:?}", samples.len() as f64 / 16000.0, t.elapsed());
    println!("{}", words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "));
    for w in words.iter().rev().take(8) {
        println!("{:>7.2} {:>7.2} {}", w.start, w.end, w.text);
    }
}
