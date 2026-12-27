//! Convert Microsoft Flight Simulator 2020/2024 airports into X-Plane 12 scenery.

pub mod bgl;
pub mod cli;
pub mod convert;
pub mod decals;
pub mod fixes;
pub mod geo;
pub mod jetways;
pub mod materials;
pub mod meshtiles;
pub mod model;
pub mod model3d;
pub mod objects;
pub mod package;
pub mod pipeline;
pub mod poles;
pub mod simobjects;
pub mod standins;
pub mod stock_lights;
pub mod stock_materials;
pub mod texture;
pub mod xplane;
pub mod watchdog;

use anyhow::Context;

/// Set up logging from the `-v` count.
pub fn init_logging(verbosity: u8) {
    let level = match verbosity {
        0 => "warn",
        1 => "info",
        2 => "debug",
        _ => "trace",
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(format!("msfs2xp={level}")));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .without_time()
        .try_init();
}

/// Dispatch a parsed command line. Returns the process exit code.
pub fn run(cli: cli::Cli) -> anyhow::Result<i32> {
    match cli.cmd {
        cli::Cmd::Inspect(args) => {
            let data = std::fs::read(&args.file).with_context(|| format!("reading {}", args.file.display()))?;
            let text = bgl::inspect::inspect(
                &data,
                args.icao.as_deref(),
                bgl::inspect::InspectOptions { hex: args.hex },
            );
            print!("{text}");
            Ok(0)
        }
        cli::Cmd::Convert(args) => pipeline::run_convert(&args),
        cli::Cmd::List(args) => pipeline::run_list(&args),
        cli::Cmd::Validate(args) => pipeline::run_validate(&args),
        cli::Cmd::Ktx2ToPng(args) => {
            use std::io::Write as _;
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "Converting KTX2: {}", args.input.display())?;
            stdout.flush()?;
            drop(stdout);
            let output = texture::convert_ktx2_file_to_png(&args.input, args.out.as_deref())?;
            println!("PNG written: {}", output.display());
            Ok(0)
        }
        cli::Cmd::Ktx2BatchToPng(args) => {
            std::fs::create_dir_all(&args.out)
                .with_context(|| format!("creating output folder {}", args.out.display()))?;
            let mut failed = 0usize;
            for input in &args.inputs {
                println!("Converting KTX2: {}", input.display());
                let stem = input.file_stem().and_then(|name| name.to_str()).unwrap_or("texture");
                let output = args.out.join(format!("{stem}.png"));
                match texture::convert_ktx2_file_to_png(input, Some(&output)) {
                    Ok(path) => println!("PNG written: {}", path.display()),
                    Err(error) => {
                        failed += 1;
                        eprintln!("ERROR converting {}: {error}", input.display());
                    }
                }
            }
            println!("Batch complete: {} succeeded, {} failed.", args.inputs.len() - failed, failed);
            Ok(if failed == 0 { 0 } else { 1 })
        }
        cli::Cmd::DecodeKtx2PngWorker(args) => {
            texture::decode_ktx2_file_to_png_worker(&args.input, &args.output)?;
            Ok(0)
        }
        cli::Cmd::Preview(_) => {
            eprintln!("preview is not implemented yet");
            Ok(2)
        }
    }
}
