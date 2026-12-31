use std::{error::Error, mem, sync::mpsc::channel};

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use wgpu::{
    Adapter, Backends, BindGroup, BindGroupDescriptor, BindGroupEntry, BindGroupLayout,
    BindGroupLayoutDescriptor, BindGroupLayoutEntry, BindingType, BlendComponent, BlendFactor,
    BlendOperation, BlendState, Buffer, BufferBindingType, BufferDescriptor, BufferUsages, Color,
    ColorTargetState, ColorWrites, CommandEncoderDescriptor, CompareFunction, DepthBiasState,
    DepthStencilState, Device, DeviceDescriptor, DeviceType, Extent3d, Features, FragmentState,
    Instance, InstanceDescriptor, InstanceFlags, LoadOp, MapMode, MemoryHints, MultisampleState,
    Operations, Origin3d, PipelineLayout, PipelineLayoutDescriptor, PollType, PolygonMode,
    PowerPreference, PrimitiveState, Queue, RenderPassColorAttachment,
    RenderPassDepthStencilAttachment, RenderPassDescriptor, RenderPipeline,
    RenderPipelineDescriptor, RequestAdapterError, RequestAdapterOptions, SamplerBindingType,
    ShaderModule, ShaderStages, StencilState, StoreOp, TexelCopyBufferInfo, TexelCopyBufferLayout,
    TexelCopyTextureInfo, Texture, TextureAspect, TextureDescriptor, TextureDimension,
    TextureFormat, TextureSampleType, TextureUsages, TextureView, TextureViewDescriptor,
    TextureViewDimension, VertexAttribute, VertexBufferLayout, VertexState, VertexStepMode,
    include_wgsl,
    util::{BufferInitDescriptor, DeviceExt},
    vertex_attr_array,
};

use crate::{
    animation::MAX_BONES,
    gpu_memory::{allocate, check_frame_size, padded_row_bytes},
    gpu_model::GpuModel,
    model::{Instance as ModelInstance, ModelData},
    vertex::{Skin, Vertex},
};

// The shader applies gamma itself, so the target stores its output as is
const COLOR_FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;
const DEPTH_FORMAT: TextureFormat = TextureFormat::Depth32Float;

const VERTEX_ATTRIBUTES: [VertexAttribute; 6] = vertex_attr_array![
    0 => Float32x3,
    1 => Float32x2,
    2 => Uint32,
    3 => Uint32,
    4 => Uint32,
    12 => Unorm8x4,
];
const SKIN_ATTRIBUTES: [VertexAttribute; 2] = vertex_attr_array![
    13 => Uint16x4,
    14 => Unorm16x4,
];
const INSTANCE_ATTRIBUTES: [VertexAttribute; 7] = vertex_attr_array![
    5 => Float32x4,
    6 => Float32x4,
    7 => Float32x4,
    8 => Float32x4,
    9 => Float32x3,
    10 => Float32x3,
    11 => Float32x3,
];

const HEMISPHERE_SKY_COLOR: [f32; 4] = [0.50, 0.50, 0.52, 0.0];
const HEMISPHERE_GROUND_COLOR: [f32; 4] = [0.18, 0.16, 0.14, 0.0];
const FILL_LIGHT_INTENSITY: f32 = 0.18;
const RIM_LIGHT_INTENSITY: f32 = 0.22;

pub struct FrameParams<'a> {
    pub view_projection: Mat4,
    pub model: Mat4,
    pub camera_position: Vec3,
    // Direction towards the key light
    pub light_direction: Vec3,
    pub lighting: bool,
    // sRGB
    pub background: [u8; 3],
    // Empty for static models
    pub bones: &'a [Mat4],
}

fn clear_color(background: [u8; 3]) -> Color {
    let [r, g, b] = background.map(|channel| f64::from(channel) / 255.0);
    Color { r, g, b, a: 1.0 }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FrameUniforms {
    view_projection: [[f32; 4]; 4],
    model: [[f32; 4]; 4],
    camera_position: [f32; 3],
    enable_lighting: u32,
    light_direction: [f32; 3],
    use_triplanar_mapping: u32,
    hemisphere_sky_color: [f32; 4],
    hemisphere_ground_color: [f32; 4],
    fill_light: [f32; 4],
    rim_light: [f32; 4],
}

impl FrameUniforms {
    fn new(params: &FrameParams, use_triplanar_mapping: bool) -> Self {
        let light = params.light_direction.normalize_or(Vec3::Y);
        // Fill and rim lights follow the key light
        let fill = Vec3::new(-light.x, -light.y - 0.2, -light.z).normalize_or(Vec3::NEG_Y);
        let rim = -light;

        Self {
            view_projection: params.view_projection.to_cols_array_2d(),
            model: params.model.to_cols_array_2d(),
            camera_position: params.camera_position.to_array(),
            enable_lighting: u32::from(params.lighting),
            light_direction: light.to_array(),
            use_triplanar_mapping: u32::from(use_triplanar_mapping),
            hemisphere_sky_color: HEMISPHERE_SKY_COLOR,
            hemisphere_ground_color: HEMISPHERE_GROUND_COLOR,
            fill_light: fill.extend(FILL_LIGHT_INTENSITY).to_array(),
            rim_light: rim.extend(RIM_LIGHT_INTENSITY).to_array(),
        }
    }
}

// Everything that doesn't depend on the model, to set up while it loads
pub struct Gpu {
    device: Device,
    queue: Queue,
    frame_layout: BindGroupLayout,
    material_layout: BindGroupLayout,
    pipeline_layout: PipelineLayout,
    shader: ShaderModule,
    pipelines: Pipelines,
}

struct Pipelines {
    opaque: RenderPipeline,
    blend: RenderPipeline,
    // None when the GPU can't draw lines
    wireframe: Option<RenderPipeline>,
}

pub struct Renderer {
    gpu: Gpu,
    targets: Targets,
    wireframe: bool,
    model: GpuModel,
    frame_buffer: Buffer,
    bone_buffer: Buffer,
    frame_bind_group: BindGroup,
}

struct Targets {
    render_texture: Texture,
    render_texture_view: TextureView,
    depth_texture_view: TextureView,
    output_staging_buffer: Buffer,
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
}

impl Gpu {
    pub async fn open() -> Result<Self, Box<dyn Error>> {
        let adapter = find_adapter()
            .await
            // wgpu already tried a software renderer
            .map_err(|error| {
                format!(
                    "{error}. Without a GPU, dcat needs a software renderer, \
                     such as Mesa's lavapipe (mesa-vulkan-drivers on Debian and Ubuntu)"
                )
            })?;
        let info = adapter.get_info();
        if info.device_type == DeviceType::Cpu {
            eprintln!(
                "dcat: no GPU found, using the slower software renderer {}",
                info.name
            );
        }
        let (device, queue) = adapter
            .request_device(&DeviceDescriptor {
                label: Some("Device"),
                required_features: adapter.features() & Features::POLYGON_MODE_LINE,
                // wgpu's defaults rule out large models
                required_limits: adapter.limits(),
                // Otherwise it starts by reserving a lot more than most models need
                memory_hints: MemoryHints::MemoryUsage,
                ..Default::default()
            })
            .await?;

        let frame_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("Frame Bind Group Layout"),
            entries: &[
                uniform_entry(0, ShaderStages::VERTEX_FRAGMENT),
                uniform_entry(1, ShaderStages::VERTEX),
            ],
        });
        let material_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("Material Bind Group Layout"),
            entries: &[
                uniform_entry(0, ShaderStages::FRAGMENT),
                texture_entry(1),
                texture_entry(2),
                BindGroupLayoutEntry {
                    binding: 3,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("Pipeline Layout"),
            bind_group_layouts: &[Some(&frame_layout), Some(&material_layout)],
            ..Default::default()
        });

        let shader = device.create_shader_module(include_wgsl!("shader.wgsl"));
        // Most models are still
        let pipelines = Pipelines::new(&device, &pipeline_layout, &shader, false);

        Ok(Self {
            device,
            queue,
            frame_layout,
            material_layout,
            pipeline_layout,
            shader,
            pipelines,
        })
    }
}

// Starting OpenGL is slow, so it's only tried when nothing else has a real GPU
async fn find_adapter() -> Result<Adapter, RequestAdapterError> {
    match request_adapter(Backends::PRIMARY).await {
        Ok(adapter) if adapter.get_info().device_type != DeviceType::Cpu => Ok(adapter),
        _ => request_adapter(Backends::all()).await,
    }
}

async fn request_adapter(backends: Backends) -> Result<Adapter, RequestAdapterError> {
    let instance = Instance::new(InstanceDescriptor {
        backends,
        // dcat has no indirect draws, and preparing to check them takes a while
        flags: InstanceFlags::default() - InstanceFlags::VALIDATION_INDIRECT_CALL,
        ..InstanceDescriptor::new_without_display_handle()
    });
    instance
        .request_adapter(&RequestAdapterOptions {
            power_preference: PowerPreference::HighPerformance,
            ..Default::default()
        })
        .await
}

impl Pipelines {
    fn new(
        device: &Device,
        layout: &PipelineLayout,
        shader: &ShaderModule,
        animated: bool,
    ) -> Self {
        let pipeline = |label, polygon_mode, depth_write| {
            create_pipeline(
                device,
                layout,
                shader,
                animated,
                label,
                polygon_mode,
                depth_write,
            )
        };
        Self {
            opaque: pipeline("Opaque Pipeline", PolygonMode::Fill, true),
            blend: pipeline("Blend Pipeline", PolygonMode::Fill, false),
            wireframe: device
                .features()
                .contains(Features::POLYGON_MODE_LINE)
                .then(|| pipeline("Wireframe Pipeline", PolygonMode::Line, true)),
        }
    }
}

impl Renderer {
    pub fn new(
        mut gpu: Gpu,
        model: &ModelData,
        width: u32,
        height: u32,
    ) -> Result<Self, Box<dyn Error>> {
        let device = &gpu.device;
        if !model.skins.is_empty() {
            gpu.pipelines = Pipelines::new(device, &gpu.pipeline_layout, &gpu.shader, true);
        }
        let targets = Targets::new(device, width, height)?;
        let gpu_model = GpuModel::new(device, &gpu.queue, model, &gpu.material_layout)?;

        let frame_buffer = device.create_buffer_init(&BufferInitDescriptor {
            label: Some("Frame Uniform Buffer"),
            contents: bytemuck::bytes_of(&FrameUniforms::zeroed()),
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
        });
        let bone_buffer = device.create_buffer(&BufferDescriptor {
            label: Some("Bone Uniform Buffer"),
            size: (MAX_BONES * mem::size_of::<Mat4>()) as u64,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let frame_bind_group = device.create_bind_group(&BindGroupDescriptor {
            label: Some("Frame Bind Group"),
            layout: &gpu.frame_layout,
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: frame_buffer.as_entire_binding(),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: bone_buffer.as_entire_binding(),
                },
            ],
        });

        Ok(Self {
            gpu,
            targets,
            wireframe: false,
            model: gpu_model,
            frame_buffer,
            bone_buffer,
            frame_bind_group,
        })
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), Box<dyn Error>> {
        if (width, height) != (self.targets.width, self.targets.height) {
            self.targets = Targets::new(&self.gpu.device, width, height)?;
        }
        Ok(())
    }

    // Stays filled if the GPU can't draw lines
    pub fn toggle_wireframe(&mut self) {
        self.wireframe = !self.wireframe && self.gpu.pipelines.wireframe.is_some();
    }

    pub fn wireframe(&self) -> bool {
        self.wireframe
    }

    pub fn render_into(
        &self,
        params: &FrameParams,
        pixels: &mut Vec<u8>,
    ) -> Result<(), Box<dyn Error>> {
        let targets = &self.targets;
        {
            profiling::scope!("GPU submit");
            let uniforms = FrameUniforms::new(params, !self.model.has_uvs());
            self.gpu
                .queue
                .write_buffer(&self.frame_buffer, 0, bytemuck::bytes_of(&uniforms));
            if !params.bones.is_empty() {
                let bones = &params.bones[..params.bones.len().min(MAX_BONES)];
                self.gpu
                    .queue
                    .write_buffer(&self.bone_buffer, 0, bytemuck::cast_slice(bones));
            }

            let opaque_pipeline = match (&self.gpu.pipelines.wireframe, self.wireframe) {
                (Some(wireframe), true) => wireframe,
                _ => &self.gpu.pipelines.opaque,
            };

            let mut command_encoder = self
                .gpu
                .device
                .create_command_encoder(&CommandEncoderDescriptor::default());
            {
                let mut render_pass = command_encoder.begin_render_pass(&RenderPassDescriptor {
                    label: Some("Render Pass"),
                    color_attachments: &[Some(RenderPassColorAttachment {
                        view: &targets.render_texture_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations {
                            load: LoadOp::Clear(clear_color(params.background)),
                            store: StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                        view: &targets.depth_texture_view,
                        depth_ops: Some(Operations {
                            // Reversed depth: 0 is infinitely far away
                            load: LoadOp::Clear(0.0),
                            store: StoreOp::Discard,
                        }),
                        stencil_ops: None,
                    }),
                    occlusion_query_set: None,
                    timestamp_writes: None,
                    multiview_mask: None,
                });
                render_pass.set_bind_group(0, &self.frame_bind_group, &[]);
                let blend_pipeline = match (&self.gpu.pipelines.wireframe, self.wireframe) {
                    (Some(wireframe), true) => wireframe,
                    _ => &self.gpu.pipelines.blend,
                };
                self.model.draw(
                    &mut render_pass,
                    opaque_pipeline,
                    blend_pipeline,
                    params.model,
                    params.camera_position,
                );
            }

            command_encoder.copy_texture_to_buffer(
                TexelCopyTextureInfo {
                    texture: &targets.render_texture,
                    mip_level: 0,
                    origin: Origin3d::ZERO,
                    aspect: TextureAspect::All,
                },
                TexelCopyBufferInfo {
                    buffer: &targets.output_staging_buffer,
                    layout: TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(targets.padded_bytes_per_row),
                        rows_per_image: Some(targets.height),
                    },
                },
                Extent3d {
                    width: targets.width,
                    height: targets.height,
                    depth_or_array_layers: 1,
                },
            );
            self.gpu.queue.submit(Some(command_encoder.finish()));
        }

        let buffer_slice = targets.output_staging_buffer.slice(..);
        {
            profiling::scope!("GPU wait");
            let (sender, receiver) = channel();
            buffer_slice.map_async(MapMode::Read, move |r| sender.send(r).unwrap());
            self.gpu.device.poll(PollType::wait_indefinitely())?;
            receiver.recv()??;
        }
        {
            profiling::scope!("Readback copy");
            // Rows are padded to the copy alignment
            let mapped = buffer_slice.get_mapped_range()?;
            let row_bytes = targets.width as usize * 4;
            pixels.clear();
            pixels.reserve(row_bytes * targets.height as usize);
            for row in mapped.chunks_exact(targets.padded_bytes_per_row as usize) {
                pixels.extend_from_slice(&row[..row_bytes]);
            }
        }
        targets.output_staging_buffer.unmap();
        Ok(())
    }
}

fn uniform_entry(binding: u32, visibility: ShaderStages) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::Buffer {
            ty: BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn texture_entry(binding: u32) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility: ShaderStages::FRAGMENT,
        ty: BindingType::Texture {
            sample_type: TextureSampleType::Float { filterable: true },
            view_dimension: TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn create_pipeline(
    device: &Device,
    layout: &PipelineLayout,
    shader: &ShaderModule,
    animated: bool,
    label: &str,
    polygon_mode: PolygonMode,
    depth_write: bool,
) -> RenderPipeline {
    device.create_render_pipeline(&RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: VertexState {
            module: shader,
            entry_point: Some(if animated { "vs_animated" } else { "vs_main" }),
            compilation_options: Default::default(),
            buffers: &[
                Some(VertexBufferLayout {
                    array_stride: mem::size_of::<Vertex>() as u64,
                    step_mode: VertexStepMode::Vertex,
                    attributes: &VERTEX_ATTRIBUTES,
                }),
                Some(VertexBufferLayout {
                    array_stride: mem::size_of::<ModelInstance>() as u64,
                    step_mode: VertexStepMode::Instance,
                    attributes: &INSTANCE_ATTRIBUTES,
                }),
                animated.then_some(VertexBufferLayout {
                    array_stride: mem::size_of::<Skin>() as u64,
                    step_mode: VertexStepMode::Vertex,
                    attributes: &SKIN_ATTRIBUTES,
                }),
            ],
        },
        fragment: Some(FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(ColorTargetState {
                format: COLOR_FORMAT,
                blend: Some(BlendState {
                    color: BlendComponent {
                        src_factor: BlendFactor::SrcAlpha,
                        dst_factor: BlendFactor::OneMinusSrcAlpha,
                        operation: BlendOperation::Add,
                    },
                    alpha: BlendComponent {
                        src_factor: BlendFactor::One,
                        dst_factor: BlendFactor::OneMinusSrcAlpha,
                        operation: BlendOperation::Add,
                    },
                }),
                write_mask: ColorWrites::ALL,
            })],
        }),
        // Many models aren't closed or have inconsistent winding, so draw both sides
        primitive: PrimitiveState {
            polygon_mode,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: Some(DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(depth_write),
            depth_compare: Some(CompareFunction::Greater),
            stencil: StencilState::default(),
            bias: DepthBiasState::default(),
        }),
        multisample: MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

impl Targets {
    fn new(device: &Device, width: u32, height: u32) -> Result<Self, String> {
        check_frame_size(width, height, &device.limits())?;
        let create_texture = |label, format, usage| {
            allocate(device, "frame", || {
                device.create_texture(&TextureDescriptor {
                    label: Some(label),
                    size: Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
            })
        };

        let render_texture = create_texture(
            "Render Texture",
            COLOR_FORMAT,
            TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        )?;
        let render_texture_view = render_texture.create_view(&TextureViewDescriptor::default());

        let depth_texture = create_texture(
            "Depth Texture",
            DEPTH_FORMAT,
            TextureUsages::RENDER_ATTACHMENT,
        )?;
        let depth_texture_view = depth_texture.create_view(&TextureViewDescriptor::default());

        let padded_bytes_per_row = padded_row_bytes(width);
        let output_staging_buffer = allocate(device, "frame", || {
            device.create_buffer(&BufferDescriptor {
                label: Some("Output Staging Buffer"),
                size: padded_bytes_per_row * u64::from(height),
                usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
        })?;

        Ok(Self {
            render_texture,
            render_texture_view,
            depth_texture_view,
            output_staging_buffer,
            width,
            height,
            // Fits, as the width is within the GPU's texture limit
            padded_bytes_per_row: padded_bytes_per_row as u32,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // WGSL layouts the Rust uniform structs must match
    #[test]
    fn uniform_sizes_match_shader() {
        assert_eq!(mem::size_of::<FrameUniforms>(), 224);
    }

    #[test]
    fn shader_is_valid() {
        let module = naga::front::wgsl::parse_str(include_str!("shader.wgsl")).unwrap();
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap();
    }
}
