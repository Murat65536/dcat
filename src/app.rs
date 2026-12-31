use std::{
    error::Error,
    io::{self, IsTerminal},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use glam::{Mat4, Vec2, Vec3};
use image::{DynamicImage, RgbaImage};
use input_query::{InputHandler, MouseCapture};
use pollster::block_on;
use termblit::{Frame, OutputMode, Terminal};

use crate::{
    animation::AnimationPlayer,
    camera::{Camera, Framing, start_position},
    cli::Args,
    config::Config,
    input::{HeldKey, HeldKeys},
    keys::{GeneralAction, Key, OrbitAction},
    model::{AnimationData, ModelData, TextureOverrides},
    profile,
    renderer::{FrameParams, Renderer},
};

// Waiting for input can wake up late, so the end of each frame is spent spinning
const SPIN_MARGIN: Duration = Duration::from_millis(2);

// crossterm waits in whole milliseconds and spins for the rest, but doesn't look
// for input at all without any time left
const MIN_INPUT_WAIT: Duration = Duration::from_micros(100);

// A typical cell, so dragging feels the same in every terminal
const CELL_PIXELS: Vec2 = Vec2::new(10.0, 20.0);

// In raw mode Ctrl+C is a key press, but these still come from `kill`
#[cfg(unix)]
const QUIT_SIGNALS: [i32; 3] = [
    signal_hook::consts::SIGINT,
    signal_hook::consts::SIGTERM,
    signal_hook::consts::SIGHUP,
];
#[cfg(not(unix))]
const QUIT_SIGNALS: [i32; 2] = [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM];

// The first signal quits cleanly, a second one immediately
fn register_quit_signals() -> io::Result<Arc<AtomicBool>> {
    let flag = Arc::new(AtomicBool::new(false));
    for signal in QUIT_SIGNALS {
        // Registered first, so the first signal only sets the flag
        signal_hook::flag::register_conditional_shutdown(signal, 1, Arc::clone(&flag))?;
        signal_hook::flag::register(signal, Arc::clone(&flag))?;
    }
    Ok(flag)
}

// Everything that changes the drawn frame, to skip frames that match the last
#[derive(PartialEq)]
struct SceneState {
    camera: (Vec3, Vec3),
    spin_angle: f32,
    move_speed: f32,
    wireframe: bool,
    animation: Option<(usize, f32)>,
    size: (u32, u32),
}

pub struct App {
    args: Args,
    config: Config,
    output_mode: OutputMode,
    renderer: Renderer,
    // Dropped before the terminal, which must still be in raw mode
    mouse: Option<MouseCapture>,
    terminal: Terminal,
    width: u32,
    height: u32,
    frame_time: Duration,
    resize_pending: bool,
    should_quit: bool,
    last_drawn: Option<SceneState>,
    quit_signal: Arc<AtomicBool>,
    in_terminal: bool,

    camera: Camera,
    base_model_matrix: Mat4,
    spin_angle: f32,
    move_speed: f32,
    held_keys: HeldKeys,
    last_mouse: Vec2,

    animation: Option<AnimationData>,
    player: AnimationPlayer,
    bone_matrices: Vec<Mat4>,
}

struct Scene {
    renderer: Renderer,
    camera: Camera,
    base_model_matrix: Mat4,
    animation: Option<AnimationData>,
}

impl Scene {
    fn load(args: &Args, config: &Config, width: u32, height: u32) -> Result<Self, Box<dyn Error>> {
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

fn frame_params<'a>(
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

fn render_size(args: &Args, config: &Config, mode: OutputMode) -> io::Result<(u32, u32)> {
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

impl App {
    pub fn new(args: Args, config: Config) -> Result<Self, Box<dyn Error>> {
        let output_mode = config.chosen_output_mode();
        let (width, height) = render_size(&args, &config, output_mode)?;

        // Load before taking over the terminal, so errors print normally
        let Scene {
            renderer,
            camera,
            base_model_matrix,
            animation,
        } = Scene::load(&args, &config, width, height)?;

        // Opened before the terminal, so a warning prints normally
        let keyboard = (config.keyboard_controls && config.raw_keyboard)
            .then(InputHandler::new)
            .and_then(|keyboard| {
                keyboard
                    .inspect_err(|error| eprintln!("dcat: --raw-keyboard: {error}"))
                    .ok()
            });

        let quit_signal = register_quit_signals()?;
        let mut terminal = Terminal::new(output_mode, &config.terminal_options())?;
        let mouse = config.mouse_orbit.then(MouseCapture::new).transpose()?;
        let keyboard = keyboard.filter(|_| !terminal.reports_key_releases());
        if keyboard.is_some() {
            terminal.report_focus()?;
        }
        let held_keys = HeldKeys::new(
            &config.keys,
            config.controls.key_hold,
            terminal.reports_key_releases(),
            keyboard,
        );

        Ok(Self {
            frame_time: Duration::from_secs_f64(1.0 / f64::from(config.fps)),
            move_speed: config.controls.move_speed,
            args,
            config,
            output_mode,
            renderer,
            mouse,
            terminal,
            width,
            height,
            resize_pending: false,
            should_quit: false,
            last_drawn: None,
            quit_signal,
            in_terminal: io::stdout().is_terminal(),
            camera,
            base_model_matrix,
            spin_angle: 0.0,
            held_keys,
            last_mouse: Vec2::ZERO,
            animation,
            player: AnimationPlayer::new(),
            bone_matrices: Vec::new(),
        })
    }

    fn quit_requested(&self) -> bool {
        self.should_quit || self.quit_signal.load(Ordering::Relaxed) || self.terminal_closed()
    }

    // There's no signal for this when started by another program, like a file manager
    fn terminal_closed(&self) -> bool {
        self.in_terminal && !io::stdout().is_terminal()
    }

    pub fn run(&mut self) -> Result<(), Box<dyn Error>> {
        // So the first frame reports a normal frame time
        let mut last_frame = Instant::now() - self.frame_time;
        let mut next_frame = Instant::now();

        while !self.quit_requested() {
            profiling::scope!("Frame");
            let frame_start = Instant::now();
            let delta_time = (frame_start - last_frame).as_secs_f32();
            last_frame = frame_start;

            {
                profiling::scope!("Update");
                if self.resize_pending {
                    self.resize()?;
                }

                if self.config.keyboard_controls {
                    self.apply_held_keys(delta_time, frame_start);
                } else {
                    self.spin_angle += self.config.spin * delta_time;
                }
            }
            if let Some(data) = &self.animation
                && let Some(animation) = data.animations.get(self.player.current)
            {
                profiling::scope!("Animate");
                self.player.advance(animation, delta_time);
                data.skeleton.pose(
                    Some((animation, self.player.time())),
                    &mut self.bone_matrices,
                );
            }

            let state = SceneState {
                camera: (self.camera.position, self.camera.target),
                spin_angle: self.spin_angle,
                move_speed: self.move_speed,
                wireframe: self.renderer.wireframe(),
                animation: self
                    .animation
                    .as_ref()
                    .map(|_| (self.player.current, self.player.time())),
                size: (self.width, self.height),
            };
            if self.last_drawn.as_ref() != Some(&state) {
                self.draw(delta_time)?;
                self.last_drawn = Some(state);
            }
            profile::plot!("FPS", fps(delta_time));
            profile::plot!("Framebuffer pixels", self.width * self.height);

            // Keep to a fixed schedule, starting over after a frame that ran long
            next_frame += self.frame_time;
            let now = Instant::now();
            if next_frame < now {
                next_frame = now;
            }
            {
                profiling::scope!("Frame pacing");
                self.handle_events_until(next_frame)?;
            }
            profiling::finish_frame!();
        }
        Ok(())
    }

    fn draw(&mut self, delta_time: f32) -> Result<(), Box<dyn Error>> {
        let mut pixels = self.terminal.take_buffer();
        {
            profiling::scope!("Render");
            self.renderer.render_into(
                &frame_params(
                    &self.config,
                    &self.camera,
                    Mat4::from_rotation_y(self.spin_angle) * self.base_model_matrix,
                    &self.bone_matrices,
                ),
                &mut pixels,
            )?;
        }

        let status = self.config.status_bar.then(|| self.status_line(delta_time));
        {
            // Waits for the previous frame to be written
            profiling::scope!("Queue frame");
            self.terminal
                .draw(pixels, self.width, self.height, status)?;
        }
        Ok(())
    }

    fn handle_events_until(&mut self, deadline: Instant) -> Result<(), Box<dyn Error>> {
        while !self.quit_requested() {
            let timeout = deadline
                .saturating_duration_since(Instant::now())
                .saturating_sub(SPIN_MARGIN);
            let timeout = Duration::from_millis(timeout.as_millis() as u64) + MIN_INPUT_WAIT;
            if !event::poll(timeout)? {
                break;
            }
            match event::read()? {
                Event::Key(key) => self.handle_key(key),
                Event::Mouse(mouse) => self.handle_mouse(mouse),
                Event::Resize(..) => self.resize_pending = true,
                Event::FocusGained => self.held_keys.set_focused(true),
                Event::FocusLost => self.held_keys.set_focused(false),
                _ => {}
            }
        }
        spin_sleep::sleep_until(deadline);
        Ok(())
    }

    fn handle_key(&mut self, event: KeyEvent) {
        // Keys only arrive while the terminal has focus
        self.held_keys.set_focused(true);

        let key = Key::from_code(event.code);
        match event.kind {
            KeyEventKind::Press | KeyEventKind::Repeat => {
                self.held_keys.press(key, Instant::now());
            }
            KeyEventKind::Release => self.held_keys.release(key),
        }

        if event.kind == KeyEventKind::Release {
            return;
        }

        // Always works, whatever the config says
        if key == Key::from_code(KeyCode::Char('c'))
            && event.modifiers.contains(KeyModifiers::CONTROL)
        {
            self.should_quit = true;
        } else if let Some(action) = self.config.keys.general.action(key) {
            self.general_action(action);
        } else if !self.config.keyboard_controls
            && let Some(action) = self.config.keys.orbit.action(key)
        {
            self.orbit_action(action);
        }
    }

    fn general_action(&mut self, action: GeneralAction) {
        let mut step_animation = |forward| {
            let count = self
                .animation
                .as_ref()
                .map_or(0, |data| data.animations.len());
            self.player.step(forward, count);
        };
        match action {
            GeneralAction::Quit => self.should_quit = true,
            GeneralAction::ToggleWireframe => self.renderer.toggle_wireframe(),
            GeneralAction::ToggleAnimation => self.player.toggle_playing(),
            GeneralAction::PreviousAnimation => step_animation(false),
            GeneralAction::NextAnimation => step_animation(true),
        }
    }

    fn orbit_action(&mut self, action: OrbitAction) {
        let step = self.config.controls.orbit_step.to_radians();
        let zoom_step = self.config.controls.zoom_step;
        match action {
            OrbitAction::Up => self.camera.orbit(0.0, -step),
            OrbitAction::Down => self.camera.orbit(0.0, step),
            OrbitAction::Left => self.camera.orbit(step, 0.0),
            OrbitAction::Right => self.camera.orbit(-step, 0.0),
            OrbitAction::ZoomIn => self.camera.zoom(zoom_step),
            OrbitAction::ZoomOut => self.camera.zoom(-zoom_step),
        }
    }

    fn handle_mouse(&mut self, event: MouseEvent) {
        let Some(mouse) = &self.mouse else {
            return;
        };
        let cells = mouse.position(event.column, event.row);
        let position = Vec2::new(cells.column, cells.row) * CELL_PIXELS;
        let drag = (position - self.last_mouse) * self.config.mouse_sensitivity;
        self.last_mouse = position;

        let zoom_step = self.config.controls.zoom_step;
        match event.kind {
            MouseEventKind::Drag(MouseButton::Left) => self.camera.orbit(drag.x, -drag.y),
            MouseEventKind::Drag(MouseButton::Right | MouseButton::Middle) => {
                let pan = drag * self.config.controls.pan_speed;
                self.camera.pan(pan.x, pan.y);
            }
            MouseEventKind::ScrollUp => self.camera.zoom(zoom_step),
            MouseEventKind::ScrollDown => self.camera.zoom(-zoom_step),
            _ => {}
        }
    }

    fn apply_held_keys(&mut self, delta_time: f32, now: Instant) {
        self.held_keys.update();
        let held = |key| self.held_keys.is_held(key, now);

        if held(HeldKey::Slower) {
            self.move_speed /= 1.0 + delta_time;
        }
        if held(HeldKey::Faster) {
            self.move_speed *= 1.0 + delta_time;
        }

        let mut step = self.move_speed * delta_time;
        if held(HeldKey::Precise) {
            step *= self.config.controls.precise_factor;
        }
        let axis = |positive, negative| match (held(positive), held(negative)) {
            (true, false) => 1.0,
            (false, true) => -1.0,
            _ => 0.0,
        };

        let forward = axis(HeldKey::Forward, HeldKey::Back);
        let right = axis(HeldKey::Right, HeldKey::Left);
        let up = axis(HeldKey::Up, HeldKey::Down);
        let look_yaw = axis(HeldKey::LookRight, HeldKey::LookLeft);
        let look_pitch = axis(HeldKey::LookUp, HeldKey::LookDown);

        self.camera.move_forward(forward * step);
        self.camera.move_right(right * step);
        self.camera.move_up(up * step);

        let look_step = self.config.controls.look_speed.to_radians() * delta_time;
        self.camera
            .rotate(look_yaw * look_step, look_pitch * look_step);
    }

    fn resize(&mut self) -> Result<(), Box<dyn Error>> {
        self.resize_pending = false;
        let (width, height) = render_size(&self.args, &self.config, self.output_mode)?;
        if (width, height) != (self.width, self.height) {
            self.width = width;
            self.height = height;
            self.renderer.resize(width, height)?;
            self.camera.set_viewport(width, height);
        }
        // The terminal may have shrunk even if the render size is fixed
        self.terminal.clear()?;
        self.last_drawn = None;
        Ok(())
    }

    fn status_line(&self, delta_time: f32) -> String {
        let position = self.camera.position;
        let animation = self
            .animation
            .as_ref()
            .and_then(|data| data.animations.get(self.player.current))
            .map(|animation| format!(" | ANIM: {}", animation.name))
            .unwrap_or_default();
        format!(
            " FPS: {:.1} | SPEED: {:.2} | POS: {:.2}, {:.2}, {:.2}{animation} ",
            fps(delta_time),
            self.move_speed,
            position.x,
            position.y,
            position.z
        )
    }
}

fn fps(delta_time: f32) -> f32 {
    if delta_time > 0.0 {
        1.0 / delta_time
    } else {
        0.0
    }
}
