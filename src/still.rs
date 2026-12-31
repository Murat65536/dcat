// Drawing a single frame, for --once and --image

use std::{error::Error, path::Path};

use image::{DynamicImage, RgbaImage};
use termblit::Frame;

use crate::{
    cli::Args,
    config::Config,
    scene::{Scene, frame_params, render_size},
};

const DEFAULT_IMAGE_SIZE: (u32, u32) = (1024, 1024);

fn render_still(
    args: &Args,
    config: &Config,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let scene = Scene::load(args, config, width, height)?;
    let mut bones = Vec::new();
    if let Some(data) = &scene.animation {
        let start = data.animations.first().map(|animation| (animation, 0.0));
        data.skeleton.pose(start, &mut bones);
    }
    let mut pixels = Vec::new();
    scene.renderer.render_into(
        &frame_params(config, &scene.camera, scene.base_model_matrix, &bones),
        &mut pixels,
    )?;
    Ok(pixels)
}

pub fn print_once(args: &Args, config: &Config) -> Result<(), Box<dyn Error>> {
    let output_mode = config.chosen_output_mode();
    let (width, height) = render_size(args, config, output_mode)?;
    let pixels = render_still(args, config, width, height)?;
    let frame = Frame {
        width,
        height,
        pixels: &pixels,
    };
    termblit::print_frame(output_mode, &config.terminal_options(), frame)?;
    Ok(())
}

// Saved without alpha, which not every format takes
pub fn save_image(args: &Args, config: &Config, path: &Path) -> Result<(), Box<dyn Error>> {
    let (width, height) = args.width.zip(args.height).unwrap_or(DEFAULT_IMAGE_SIZE);
    let pixels = render_still(args, config, width, height)?;
    let image =
        RgbaImage::from_raw(width, height, pixels).ok_or("rendered frame has the wrong size")?;
    DynamicImage::ImageRgba8(image)
        .to_rgb8()
        .save(path)
        .map_err(|error| format!("can't save {}: {error}", path.display()))?;
    Ok(())
}
