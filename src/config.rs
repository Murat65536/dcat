use std::{
    env, fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Deserializer, de::Error};
use termblit::OutputMode;

use crate::{
    cli::{Args, finite, parse_cell_size, positive},
    keys::Keys,
};

pub const DEFAULT_CONFIG: &str = include_str!("default_config.toml");

const OUTPUT_MODES: [OutputMode; 5] = [
    OutputMode::Kitty,
    OutputMode::Sixel,
    OutputMode::TruecolorCharacters,
    OutputMode::PaletteCharacters,
    OutputMode::BlockCharacters,
];

// Keep in step with default_config.toml
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    // None for the best supported
    #[serde(deserialize_with = "output_mode")]
    pub output: Option<OutputMode>,
    #[serde(deserialize_with = "at_least_one")]
    pub fps: u32,
    pub status_bar: bool,
    pub lighting: bool,
    #[serde(deserialize_with = "color")]
    pub background: [u8; 3],
    // In degrees, across the shorter side of the window
    #[serde(deserialize_with = "field_of_view")]
    pub field_of_view: f32,
    #[serde(deserialize_with = "finite_number")]
    pub spin: f32,
    #[serde(deserialize_with = "positive_number")]
    pub model_scale: f32,
    #[serde(deserialize_with = "optional_positive_number")]
    pub camera_distance: Option<f32>,
    pub keyboard_controls: bool,
    pub raw_keyboard: bool,
    pub mouse_orbit: bool,
    #[serde(deserialize_with = "positive_number")]
    pub mouse_sensitivity: f32,
    #[serde(deserialize_with = "cell_size")]
    pub cell_size: Option<(u32, u32)>,
    pub kitty_shared_memory: bool,
    #[serde(deserialize_with = "optional_at_least_one")]
    pub kitty_image_id: Option<u32>,
    pub controls: Controls,
    pub keys: Keys,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            output: None,
            fps: 60,
            status_bar: false,
            lighting: true,
            background: [0, 0, 0],
            field_of_view: 60.0,
            spin: 0.0,
            model_scale: 1.0,
            camera_distance: None,
            keyboard_controls: false,
            raw_keyboard: false,
            mouse_orbit: false,
            mouse_sensitivity: 0.02,
            cell_size: None,
            kitty_shared_memory: false,
            kitty_image_id: None,
            controls: Controls::default(),
            keys: Keys::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Controls {
    // In degrees
    #[serde(deserialize_with = "positive_number")]
    pub orbit_step: f32,
    #[serde(deserialize_with = "positive_number")]
    pub zoom_step: f32,
    // Relative to mouse_sensitivity
    #[serde(deserialize_with = "positive_number")]
    pub pan_speed: f32,
    #[serde(deserialize_with = "positive_number")]
    pub move_speed: f32,
    // In degrees per second
    #[serde(deserialize_with = "positive_number")]
    pub look_speed: f32,
    #[serde(deserialize_with = "positive_number")]
    pub precise_factor: f32,
    #[serde(deserialize_with = "milliseconds")]
    pub key_hold: Duration,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            orbit_step: 22.5,
            zoom_step: 0.05,
            pan_speed: 0.2,
            move_speed: 0.5,
            look_speed: 115.0,
            precise_factor: 0.25,
            key_hold: Duration::from_millis(600),
        }
    }
}

impl Config {
    pub fn load(args: &Args) -> Result<Self, String> {
        let mut config = match (&args.config, args.no_config) {
            (Some(path), _) => Self::read(path)
                .map_err(|error| format!("can't read {}: {error}", path.display()))??,
            (None, true) => Self::default(),
            (None, false) => match default_path() {
                Some(path) => match Self::read(&path) {
                    Ok(config) => config?,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Self::default(),
                    Err(error) => return Err(format!("can't read {}: {error}", path.display())),
                },
                None => Self::default(),
            },
        };
        config.apply(args)?;
        Ok(config)
    }

    // The outer error is for reading the file, the inner one for what's in it
    fn read(path: &Path) -> io::Result<Result<Self, String>> {
        let text = fs::read_to_string(path)?;
        Ok(Self::parse(&text).map_err(|error| format!("{}: {error}", path.display())))
    }

    fn parse(text: &str) -> Result<Self, String> {
        let config: Self =
            toml::from_str(text).map_err(|error| error.to_string().trim_end().to_string())?;
        config.keys.check()?;
        Ok(config)
    }

    fn apply(&mut self, args: &Args) -> Result<(), String> {
        fn set<T: Copy>(setting: &mut T, given: Option<T>) {
            if let Some(value) = given {
                *setting = value;
            }
        }
        set(&mut self.fps, args.fps);
        set(&mut self.status_bar, args.status_bar);
        set(&mut self.lighting, args.no_lighting.map(|off| !off));
        set(&mut self.spin, args.spin);
        set(&mut self.model_scale, args.model_scale);
        set(&mut self.keyboard_controls, args.keyboard_controls);
        set(&mut self.raw_keyboard, args.raw_keyboard);
        set(&mut self.mouse_orbit, args.mouse_orbit);
        set(&mut self.mouse_sensitivity, args.mouse_sensitivity);
        set(&mut self.kitty_shared_memory, args.kitty_shared_memory);
        self.output = args.output_mode().or(self.output);
        self.camera_distance = args.camera_distance.or(self.camera_distance);
        self.cell_size = args.cell_size.or(self.cell_size);
        // One from the file would make each --once replace the last one's image
        let kitty_image_id = self.kitty_image_id.filter(|_| !args.once);
        self.kitty_image_id = args.kitty_image_id.or(kitty_image_id);

        if args.raw_keyboard == Some(true) && !self.keyboard_controls {
            return Err("--raw-keyboard only works with --keyboard-controls".into());
        }
        Ok(())
    }

    pub fn describe_controls(&self) -> String {
        self.keys.describe(self.raw_keyboard)
    }

    pub fn chosen_output_mode(&self) -> OutputMode {
        self.output.unwrap_or_else(termblit::detect)
    }

    pub fn terminal_options(&self) -> termblit::Options {
        termblit::Options {
            cell_size: self.cell_size,
            kitty_image_id: self.kitty_image_id,
            kitty_shared_memory: self.kitty_shared_memory,
            mouse_capture: self.mouse_orbit,
            key_releases: self.keyboard_controls,
            diff_frames: false,
        }
    }
}

fn default_path() -> Option<PathBuf> {
    let directory = |variable| {
        env::var_os(variable)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let config = if cfg!(windows) {
        directory("APPDATA")
    } else {
        directory("XDG_CONFIG_HOME").or_else(|| Some(env::home_dir()?.join(".config")))
    };
    Some(config?.join("dcat").join("config.toml"))
}

fn output_mode<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<OutputMode>, D::Error> {
    let name = String::deserialize(deserializer)?;
    if name == "auto" {
        return Ok(None);
    }
    let mode = OUTPUT_MODES.into_iter().find(|mode| mode.name() == name);
    mode.map(Some).ok_or_else(|| {
        let names = OUTPUT_MODES.map(OutputMode::name).join(", ");
        D::Error::custom(format!("unknown output \"{name}\", expected auto, {names}"))
    })
}

fn color<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 3], D::Error> {
    let text = String::deserialize(deserializer)?;
    parse_color(&text).ok_or_else(|| {
        D::Error::custom(format!("expected a color like \"#1e1e2e\", not \"{text}\""))
    })
}

fn parse_color(text: &str) -> Option<[u8; 3]> {
    let digits = text.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, red, green, blue] = u32::from_str_radix(digits, 16).ok()?.to_be_bytes();
    Some([red, green, blue])
}

fn cell_size<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<(u32, u32)>, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse_cell_size(&text).map(Some).map_err(D::Error::custom)
}

fn field_of_view<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    let degrees = f32::deserialize(deserializer)?;
    if !(10.0..=150.0).contains(&degrees) {
        return Err(D::Error::custom("must be from 10 to 150"));
    }
    Ok(degrees)
}

fn finite_number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    finite(f32::deserialize(deserializer)?).map_err(D::Error::custom)
}

fn positive_number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    positive(f32::deserialize(deserializer)?).map_err(D::Error::custom)
}

fn optional_positive_number<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<f32>, D::Error> {
    positive_number(deserializer).map(Some)
}

fn at_least_one<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    match u32::deserialize(deserializer)? {
        0 => Err(D::Error::custom("must be at least 1")),
        number => Ok(number),
    }
}

fn optional_at_least_one<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u32>, D::Error> {
    at_least_one(deserializer).map(Some)
}

fn milliseconds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
    let milliseconds = at_least_one(deserializer)?;
    Ok(Duration::from_millis(milliseconds.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn with_args(config: &str, args: &[&str]) -> Result<Config, String> {
        let args = ["dcat"].iter().chain(args).chain(&["m.glb"]);
        let mut config = Config::parse(config)?;
        config.apply(&Args::try_parse_from(args).unwrap())?;
        Ok(config)
    }

    fn uncommented() -> String {
        let setting = |line: &'static str| match line.strip_prefix('#') {
            Some(rest) if rest.starts_with(|c: char| c.is_ascii_lowercase()) => rest,
            _ => line,
        };
        DEFAULT_CONFIG
            .lines()
            .map(setting)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn default_config_shows_the_defaults() {
        assert_eq!(Config::parse("").unwrap(), Config::default());
        assert_eq!(Config::parse(DEFAULT_CONFIG).unwrap(), Config::default());

        // Examples rather than defaults
        let expected = Config {
            camera_distance: Some(1.25),
            cell_size: Some((9, 18)),
            kitty_image_id: Some(1),
            ..Config::default()
        };
        assert_eq!(Config::parse(&uncommented()).unwrap(), expected);
    }

    #[test]
    fn default_config_shows_every_setting() {
        let debug = format!("{:#?}", Config::default());
        let names = debug
            .lines()
            .filter_map(|line| line.trim().split_once(": "));
        let text = uncommented();
        for (name, _) in names {
            let shown = text.lines().any(|line| {
                line.starts_with(&format!("{name} = "))
                    || line == format!("[{name}]")
                    || line == format!("[keys.{name}]")
                    || line.starts_with(&format!("[{name}."))
            });
            assert!(shown, "{name} isn't in default_config.toml");
        }
    }

    #[test]
    fn settings_are_read() {
        let config = Config::parse(
            r##"
            output = "sixel"
            fps = 30
            lighting = false
            background = "#1e1E2e"
            spin = -1
            camera_distance = 3

            [controls]
            move_speed = 2
            key_hold = 250

            [keys.general]
            quit = ["esc", "x"]

            [keys.first_person]
            forward = "z"
            left = "q"
            "##,
        )
        .unwrap();
        assert_eq!(config.output, Some(OutputMode::Sixel));
        assert_eq!(config.fps, 30);
        assert!(!config.lighting);
        assert_eq!(config.background, [0x1e, 0x1e, 0x2e]);
        assert_eq!(config.spin, -1.0);
        assert_eq!(config.camera_distance, Some(3.0));
        assert_eq!(config.controls.move_speed, 2.0);
        assert_eq!(config.controls.key_hold, Duration::from_millis(250));
        assert_eq!(config.keys.general.quit.to_string(), "esc, x");
        assert_eq!(config.keys.first_person.forward.to_string(), "z");
        assert_eq!(config.controls.zoom_step, 0.05);
        assert_eq!(config.keys.first_person.back.to_string(), "s");
        assert_eq!(config.keys.raw_keyboard.forward.to_string(), "w");
    }

    #[test]
    fn mistakes_are_errors() {
        for (text, message) in [
            ("fsp = 30", "unknown field `fsp`"),
            ("fps = 0", "must be at least 1"),
            ("fps = \"fast\"", "invalid type"),
            ("spin = nan", "must be finite"),
            ("model_scale = 0", "must be greater than 0"),
            ("camera_distance = -1", "must be greater than 0"),
            ("field_of_view = 180", "must be from 10 to 150"),
            ("background = \"red\"", "expected a color"),
            ("background = \"#12345é\"", "expected a color"),
            ("output = \"vga\"", "unknown output \"vga\""),
            ("cell_size = \"9\"", "expected WIDTHxHEIGHT"),
            ("kitty_image_id = 0", "must be at least 1"),
            ("[keys.orbit]\nleft = \"lefft\"", "unknown key \"lefft\""),
            ("[keys.orbit]\nleft = 1", "expected a key like"),
            ("[keys.orbit]\nleft = \"q\"", "are both \"q\""),
            ("[keys.orbit]\nforward = \"w\"", "unknown field `forward`"),
        ] {
            let error = Config::parse(text).unwrap_err();
            assert!(error.contains(message), "{text}: {error}");
        }
        let error = Config::parse("fps = 30\nspin = nan").unwrap_err();
        assert!(error.contains("line 2"), "{error}");
    }

    #[test]
    fn the_command_line_overrides_the_config() {
        let file = "output = \"kitty\"\nfps = 30\nstatus_bar = true\nlighting = false\n\
                    camera_distance = 2\nspin = 1";
        let config = with_args(file, &[]).unwrap();
        assert_eq!(config, Config::parse(file).unwrap());

        let config = with_args(
            file,
            &[
                "-S",
                "--fps",
                "20",
                "--status-bar=false",
                "--no-lighting=false",
                "--spin",
                "0",
            ],
        )
        .unwrap();
        assert_eq!(config.output, Some(OutputMode::Sixel));
        assert_eq!(config.fps, 20);
        assert!(!config.status_bar && config.lighting);
        assert_eq!(config.spin, 0.0);
        assert_eq!(config.camera_distance, Some(2.0));

        let config = with_args("", &["-s", "--no-lighting", "--mouse-orbit"]).unwrap();
        assert!(config.status_bar && !config.lighting && config.mouse_orbit);
    }

    #[test]
    fn printed_frames_only_use_an_image_id_from_the_command_line() {
        let id = |args: &[&str]| {
            with_args("kitty_image_id = 7", args)
                .unwrap()
                .kitty_image_id
        };
        assert_eq!(id(&[]), Some(7));
        assert_eq!(id(&["--once"]), None);
        assert_eq!(id(&["--once", "--kitty-image-id", "8"]), Some(8));
    }

    #[test]
    fn raw_keyboard_needs_keyboard_controls() {
        assert!(with_args("", &["--raw-keyboard"]).is_err());
        assert!(with_args("", &["--raw-keyboard", "--keyboard-controls"]).is_ok());
        assert!(with_args("keyboard_controls = true", &["--raw-keyboard"]).is_ok());
        assert!(with_args("raw_keyboard = true", &[]).is_ok());
    }

    #[test]
    fn a_given_config_file_has_to_exist() {
        let args = Args::try_parse_from(["dcat", "--config", "does/not/exist.toml", "m.glb"]);
        let error = Config::load(&args.unwrap()).unwrap_err();
        assert!(
            error.starts_with("can't read does/not/exist.toml: "),
            "{error}"
        );
    }
}
