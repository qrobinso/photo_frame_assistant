//! In-process timing worker for scripts/benchmark.py. File I/O is outside the clock.
use clap::Parser;
use pfa::render::{Layout, Output, Panel, Profile, render};
use std::{error::Error, fs, hint::black_box, path::PathBuf, time::Instant};

#[derive(Parser)]
struct Args {
    input: PathBuf,
    output: PathBuf,
    kind: String,
    orientation: String,
    iterations: usize,
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    let input = fs::read(args.input)?;
    let output = match args.kind.as_str() {
        "rgb565" => Output::Rgb565(320, 240),
        "compressed" | "epaper" => Output::Packed {
            panel: if args.kind == "compressed" {
                Panel::Waveshare
            } else {
                Panel::Seeed
            },
            landscape: args.orientation == "landscape",
            profile: Profile::default(),
            dither: true,
        },
        _ => return Err("unknown output format".into()),
    };
    for i in 0..args.iterations {
        let start = Instant::now();
        let artifact = black_box(render(&input, output, Layout::Fill)?);
        let elapsed = start.elapsed();
        println!("{}", elapsed.as_nanos());
        if i + 1 == args.iterations {
            fs::write(&args.output, artifact.bytes())?;
        }
    }
    Ok(())
}
