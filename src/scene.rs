use std::{error::Error, io};

use glam::{Mat4, Vec3};
use pollster::block_on;
use termblit::OutputMode;

use crate::{
    camera::{Camera, Framing, start_position},
    cli::Args,
    config::Config,
    material::TextureOverrides,
    model::{AnimationData, ModelData},
    renderer::{FrameParams, Renderer},
};

pub struct Scene {
    pub renderer: Renderer,
    pub camera: Camera,
    pub base_model_matrix: Mat4,
    pub animation: Option<AnimationData>,
}

impl Scene {
    pub fn load(
        args: &Args,
        config: &Config,
        width: u32,
        height: u32,
    ) -> Result<Self, Box<dyn Error>> {
        let model_path = args
            .model_path
            .as_deref()
            .ok_or("No model file specified")?;
        let mut model = {
            profiling::scope!("Load model");
            ModelData::load(
                model_path,
                TextureOverrides {
                    diffuse: args.texture.as_deref(),
                    normal: args.normal_map.as_deref(),
                },
            )?
        };
        let renderer = {
            profiling::scope!("Create renderer");
            block_on(Renderer::new(&model, width, height))?
        };

        let framing = Framing::from_bounds(&model.bounds);
        let camera_position = start_position(config.camera_distance);
        Ok(Self {
            renderer,
            camera: Camera::new(
                camera_position,
                Vec3::ZERO,
                config.field_of_view.to_radians(),
                width,
                height,
            ),
            base_model_matrix: framing.model_matrix(model.coordinate_system, config.model_scale),
            animation: model.animation.take(),
        })
    }
}

pub fn frame_params<'a>(
    config: &Config,
    camera: &Camera,
    model: Mat4,
    bones: &'a [Mat4],
) -> FrameParams<'a> {
    FrameParams {
        view_projection: camera.projection_matrix() * camera.view_matrix(),
        model,
        camera_position: camera.position,
        light_direction: -camera.forward(),
        lighting: config.lighting,
        background: config.background,
        bones,
    }
}

pub fn render_size(args: &Args, config: &Config, mode: OutputMode) -> io::Result<(u32, u32)> {
    if let (Some(width), Some(height)) = (args.width, args.height) {
        return Ok((width, height));
    }
    let options = config.terminal_options();
    if args.once {
        Ok(termblit::print_size(mode, &options))
    } else {
        termblit::screen_size(mode, &options, config.status_bar)
    }
}
