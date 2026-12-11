//! `audio-leveller align`: check a recording against its script without the
//! window.
//!
//! A subcommand rather than a flag, because it shares nothing with levelling:
//! it takes a script and a recording, not a chain, and what it prints is what
//! the reader found, not what each stage decided. It writes the same project
//! the Script Reader window opens, so a chapter analysed here (on a faster
//! machine, or in a batch overnight) opens instantly there.

use std::fmt::Write as _;
use std::path::PathBuf;

use leveller_io::reader::{Phase, Project, analyse_recording, project_dir};
use leveller_model::transcriber::{WAV2VEC2_READING, transcriber};
use leveller_reader::analysis::Class;

pub const USAGE: &str = "\
Usage: audio-leveller align <script.txt> <recording.wav> [options]

Listens to the recording, lines it up against the script, and lists what
differs: misreadings, skipped and added words, and retakes. The project is
saved beside the recording, where the Script Reader window finds it.

Options:
  --model <id>      the model that says which words were heard:
                    wav2vec2-base-960h (the default), parakeet-tdt-0.6b-v3
                    or fluid-speech-pro
  --report <file>   also write the whole analysis as JSON to a file
  --json            print the analysis as JSON instead of the summary
  --quiet           suppress progress output
  -h, --help        show this help

The speech model is fetched once with:
  cargo xtask fetch-model wav2vec2-base-960h
and the others the same way, by their ids.";

#[derive(Debug, Default, PartialEq)]
struct Args {
    script: Option<PathBuf>,
    recording: Option<PathBuf>,
    report: Option<PathBuf>,
    model: Option<String>,
    json: bool,
    quiet: bool,
    help: bool,
}

fn parse<I: IntoIterator<Item = String>>(argv: I) -> Result<Args, String> {
    let mut args = Args::default();
    let mut argv = argv.into_iter();
    let mut positional = Vec::new();
    while let Some(arg) = argv.next() {
        match arg.as_str() {
            "--" => {}
            "--report" => args.report = Some(argv.next().ok_or("--report needs a value")?.into()),
            "--model" => args.model = Some(argv.next().ok_or("--model needs a value")?),
            "--json" => args.json = true,
            "--quiet" | "-q" => args.quiet = true,
            "--help" | "-h" => args.help = true,
            flag if flag.starts_with('-') => return Err(format!("unknown option {flag}\n\n{USAGE}")),
            _ => positional.push(PathBuf::from(arg)),
        }
    }
    let mut positional = positional.into_iter();
    args.script = positional.next();
    args.recording = positional.next();
    if let Some(extra) = positional.next() {
        return Err(format!("unexpected argument {}\n\n{USAGE}", extra.display()));
    }
    Ok(args)
}

pub fn run<I: IntoIterator<Item = String>>(argv: I) -> Result<(), String> {
    let args = parse(argv)?;
    if args.help {
        println!("{USAGE}");
        return Ok(());
    }
    let (Some(script_path), Some(recording)) = (args.script, args.recording) else {
        return Err(USAGE.to_string());
    };
    let script = std::fs::read_to_string(&script_path)
        .map_err(|e| format!("could not read {}: {e}", script_path.display()))?;

    let quiet = args.quiet || args.json;
    let last = std::sync::Mutex::new(None::<Phase>);
    let progress = |phase: Phase, fraction: f64| {
        if quiet {
            return;
        }
        let mut last = last.lock().expect("the progress lock");
        if *last != Some(phase) {
            *last = Some(phase);
            eprintln!("{}...", phase.label());
        } else if matches!(phase, Phase::Listening | Phase::Transcribing) {
            eprint!("\r  {:>3.0}%", fraction * 100.0);
            if fraction >= 1.0 {
                eprintln!();
            }
        }
    };
    let model = match &args.model {
        Some(id) => transcriber(id).ok_or_else(|| format!("no model called {id}\n\n{USAGE}"))?,
        None => &WAV2VEC2_READING,
    };
    let (project, _, _) = analyse_recording(&recording, &script, None, model, &progress).map_err(|e| e.to_string())?;

    let json = || serde_json::to_string_pretty(&project.analysis).map_err(|e| format!("could not render the analysis: {e}"));
    if let Some(path) = &args.report {
        std::fs::write(path, json()?).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    }
    if args.json {
        println!("{}", json()?);
    } else {
        print!("{}", summary(&project));
        println!("Project: {}", project_dir(&recording).display());
    }
    Ok(())
}

/// Script text on one line: an excerpt keeps the author's line breaks.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn time(seconds: f64) -> String {
    // Round to tenths first, so 59.96 reads "1:00.0" and not "0:60.0".
    let tenths = (seconds.max(0.0) * 10.0).round() as u64;
    format!("{}:{:02}.{}", tenths / 600, tenths % 600 / 10, tenths % 10)
}

/// What a person wants to know first: how many passes, how many problems of
/// each kind, and where each one is.
fn summary(project: &Project) -> String {
    let doc = project.script_doc();
    let a = &project.analysis;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} · {} words · {} passes · heard {:.0}% clearly",
        time(a.duration),
        doc.words.len(),
        a.passes.len(),
        (f64::from(a.clarity).exp() * 100.0).clamp(0.0, 100.0)
    );
    let unread: usize = a.unread.iter().map(|(x, y)| y - x).sum();
    if unread > 0 {
        let _ = writeln!(out, "{unread} words never read");
    }
    if !a.groups.is_empty() {
        let _ = writeln!(out, "\nRetakes ({}):", a.groups.len());
        for g in &a.groups {
            let start = g.passes.first().map_or(0.0, |&k| a.passes[k].start);
            let _ = writeln!(
                out,
                "  {}  {} passes  “{}”",
                time(start),
                g.passes.len(),
                one_line(&doc.excerpt(g.from, (g.from + 8).min(g.to)))
            );
        }
    }
    for class in Class::ALL {
        let found: Vec<_> = a.divergences.iter().filter(|d| d.class == class).collect();
        if found.is_empty() {
            continue;
        }
        let _ = writeln!(out, "\n{} ({}):", class.label(), found.len());
        for d in found {
            let expected = if d.from < d.to { one_line(&doc.excerpt(d.from, d.to)) } else { String::new() };
            let what = match (expected.is_empty(), d.heard.is_empty()) {
                (true, _) => format!("+ “{}”", d.heard),
                (false, true) => format!("− “{expected}”"),
                (false, false) => format!("“{expected}” → “{}”", d.heard),
            };
            let _ = writeln!(out, "  {}  {what}  ({:.0}%)", time(d.start), d.confidence * 100.0);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_str(args: &[&str]) -> Result<Args, String> {
        parse(args.iter().map(|s| (*s).to_string()))
    }

    #[test]
    fn takes_a_script_then_a_recording() {
        let args = parse_str(&["ch3.txt", "ch3.wav", "--report", "out.json"]).unwrap();
        assert_eq!(args.script, Some(PathBuf::from("ch3.txt")));
        assert_eq!(args.recording, Some(PathBuf::from("ch3.wav")));
        assert_eq!(args.report, Some(PathBuf::from("out.json")));
        assert!(parse_str(&["a", "b", "c"]).is_err());
        assert!(parse_str(&["--bypass", "x"]).is_err());
    }

    #[test]
    fn times_read_as_minutes_and_seconds() {
        assert_eq!(time(7.42), "0:07.4");
        assert_eq!(time(125.0), "2:05.0");
        assert_eq!(time(59.96), "1:00.0");
    }
}
