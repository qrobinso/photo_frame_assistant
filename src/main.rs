use clap::{Parser, Subcommand, ValueEnum};
use pfa::render::{Layout, MAX_BYTES, Output, Panel, Profile, render};
use pfa::store::migration;
use std::{
    error::Error,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Produce a single offline frame body without accessing server state.
    Render(Job),
    /// Create an empty PFA 2.0 database.
    Init {
        #[arg(long)]
        output: PathBuf,
    },
    /// Copy a legacy library.
    Prepare {
        #[arg(long)]
        snapshot: PathBuf,
        #[arg(long)]
        output: PathBuf,
        /// Snapshot of uploads for the cutover checksum baseline.
        #[arg(long)]
        uploads: Option<PathBuf>,
        /// Matching credentials and settings from the same snapshot.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Serve a PFA 2.0 database. Defaults to isolated loopback.
    Serve {
        #[arg(long, env = "DB_PATH")]
        db: PathBuf,
        #[arg(long, env = "UPLOAD_PATH")]
        uploads: PathBuf,
        #[arg(long, default_value_t = 5050)]
        port: u16,
        #[arg(long, default_value = "127.0.0.1")]
        listen: std::net::IpAddr,
        /// Private configuration directory with the matching plugin key.
        #[arg(long, env = "CONFIG_PATH")]
        config: Option<PathBuf>,
        /// Enable network providers, schedules and LAN integration.
        #[arg(long)]
        online: bool,
    },
    /// Inventory a consistent snapshot without modifying the library.
    Doctor {
        /// Path to a consistent SQLite backup.
        #[arg(long)]
        db: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
        /// Check file readability and codec support.
        #[arg(long)]
        uploads: Option<PathBuf>,
        #[arg(long, default_value_t = 5050)]
        port: u16,
    },
    /// After pausing writers, export a manual recovery bundle to a new directory.
    ExportRecovery {
        #[arg(long)]
        db: PathBuf,
        #[arg(long)]
        uploads: PathBuf,
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Compressed,
    #[value(alias = "epd")]
    Epaper,
    Rgb565,
    Jpeg,
}

#[derive(Clone, Copy, ValueEnum)]
enum Orientation {
    Portrait,
    Landscape,
}

#[derive(clap::Args)]
struct Job {
    input: PathBuf,
    #[arg(short, long)]
    output: PathBuf,
    #[arg(long = "type", value_enum)]
    format: Format,
    /// Save a PNG reconstructed from the emitted bytes.
    #[arg(long)]
    preview: Option<PathBuf>,
    /// E-paper only. Landscape rotates the composed surface for hardware.
    #[arg(long, value_enum)]
    orientation: Option<Orientation>,
    /// LCD or JPEG dimensions, e.g. 320x240.
    #[arg(long,value_parser=parse_size)]
    size: Option<(u32, u32)>,
    /// Fit with black borders instead of center cropping.
    #[arg(long)]
    fit: bool,
    /// E-paper only. Enable tone mapping with six comma-separated #RRGGBB swatches.
    #[arg(long)]
    palette: Option<Profile>,
    /// E-paper only. Disable Floyd-Steinberg diffusion.
    #[arg(long)]
    nearest: bool,
}

fn parse_size(value: &str) -> Result<(u32, u32), String> {
    let (w, h) = value.split_once('x').ok_or("expected WIDTHxHEIGHT")?;
    Ok((
        w.parse().map_err(|_| "invalid width")?,
        h.parse().map_err(|_| "invalid height")?,
    ))
}

fn create(path: &Path) -> io::Result<File> {
    File::create_new(path).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

impl Job {
    fn run(self) -> Result<(), Box<dyn Error>> {
        let output = match self.format {
            Format::Compressed | Format::Epaper => {
                if self.size.is_some() {
                    return Err("e-paper output is fixed at 1200x1600".into());
                }
                Output::Packed {
                    panel: if matches!(self.format, Format::Compressed) {
                        Panel::Waveshare
                    } else {
                        Panel::Seeed
                    },
                    landscape: matches!(self.orientation, Some(Orientation::Landscape)),
                    profile: self.palette.unwrap_or_default(),
                    dither: !self.nearest,
                }
            }
            Format::Rgb565 | Format::Jpeg => {
                if self.palette.is_some() || self.nearest || self.orientation.is_some() {
                    return Err("palette, nearest and orientation require e-paper output".into());
                }
                if matches!(self.format, Format::Jpeg) {
                    Output::Jpeg(self.size)
                } else {
                    let (w, h) = self.size.unwrap_or((320, 240));
                    Output::Rgb565(w, h)
                }
            }
        };
        let mut data = Vec::new();
        File::open(self.input)?
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut data)?;
        let artifact = render(
            &data,
            output,
            if self.fit { Layout::Fit } else { Layout::Fill },
        )?;
        let preview = self
            .preview
            .map(|p| artifact.preview().map(|img| (p, img)))
            .transpose()?;
        let mut file = create(&self.output)?;
        let result = (|| -> Result<(), Box<dyn Error>> {
            file.write_all(artifact.bytes())?;
            if let Some((path, image)) = preview {
                let mut png = create(&path)?;
                if let Err(err) = image.write_to(&mut png, image::ImageFormat::Png) {
                    let _ = fs::remove_file(path);
                    return Err(err.into());
                }
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&self.output);
        }
        result?;
        println!(
            "{} bytes written to {}",
            artifact.bytes().len(),
            self.output.display()
        );
        if let Some(token) = artifact.refresh_token(0) {
            println!("Candidate token (counter 0) {token}");
        }
        Ok(())
    }
}

fn doctor(
    db: &Path,
    config: Option<&Path>,
    uploads: Option<&Path>,
    port: u16,
) -> Result<(), Box<dyn Error>> {
    let impact = migration::doctor(db, config, uploads, port)?;
    let network = match config {
        None => "unchecked",
        Some(dir) if !dir.is_dir() => return Err("invalid configuration directory".into()),
        Some(dir) if dir.join("network_locations.json").try_exists()? => "present",
        Some(_) => "absent",
    };
    println!("PFA 0.5 removal inventory (metadata only)");
    println!("Video records: {}", impact.records);
    println!("Video playlist entries: {}", impact.entries);
    println!(
        "Playlists containing only video: {}",
        impact.video_only_playlists
    );
    println!(
        "Frames assigned to video-only playlists: {}",
        impact.affected_frames
    );
    println!("Network locations file: {network}");
    if impact.affected_frames > 0 {
        println!("Add a still image to each video-only playlist to avoid the welcome screen.");
    }
    Ok(())
}

fn main() -> ExitCode {
    let (action, result) = match Cli::parse().command {
        Commands::Init { output } => ("Initialize", migration::prepare(None, &output, None, None)),
        Commands::Prepare {
            snapshot,
            output,
            uploads,
            config,
        } => (
            "Prepare",
            migration::prepare(
                Some(&snapshot),
                &output,
                uploads.as_deref(),
                config.as_deref(),
            ),
        ),
        Commands::Serve {
            db,
            uploads,
            port,
            listen,
            config,
            online,
        } => (
            "Server",
            pfa::server::serve(&db, &uploads, port, listen, config.as_deref(), online),
        ),
        Commands::Render(job) => ("Render", job.run()),
        Commands::Doctor {
            db,
            config,
            uploads,
            port,
        } => (
            "Inventory",
            doctor(&db, config.as_deref(), uploads.as_deref(), port),
        ),
        Commands::ExportRecovery {
            db,
            config,
            uploads,
            output,
        } => (
            "Recovery export",
            migration::export_recovery(&db, &uploads, &config, &output),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{action} failed: {e}");
            ExitCode::FAILURE
        }
    }
}
