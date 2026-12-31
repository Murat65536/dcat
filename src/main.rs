use std::process::ExitCode;

use clap::Parser;

use crate::{
    app::App,
    cli::Args,
    config::{Config, DEFAULT_CONFIG},
};

pub mod animation;
pub mod app;
pub mod camera;
pub mod cli;
pub mod config;
pub mod gpu_memory;
pub mod gpu_model;
pub mod input;
pub mod keys;
pub mod material;
pub mod model;
pub mod plain_file;
pub mod profile;
pub mod renderer;
pub mod scene;
pub mod still;
pub mod texture;
pub mod vertex;

fn main() -> ExitCode {
    let args = Args::parse();
    profile::start();
    profiling::register_thread!();

    if args.print_config {
        print!("{DEFAULT_CONFIG}");
        return ExitCode::SUCCESS;
    }
    let config = match Config::load(&args) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("dcat: {error}");
            return ExitCode::FAILURE;
        }
    };
    if args.controls {
        print!("{}", config.describe_controls());
        return ExitCode::SUCCESS;
    }
    if args.detect_output {
        println!("{}", config.chosen_output_mode().name());
        return ExitCode::SUCCESS;
    }

    // Dropping the app restores the terminal, so errors print normally
    let result = if let Some(path) = &args.image {
        still::save_image(&args, &config, path)
    } else if args.once {
        still::print_once(&args, &config)
    } else {
        App::new(args, config).and_then(|mut app| app.run())
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dcat: {error}");
            ExitCode::FAILURE
        }
    }
}
