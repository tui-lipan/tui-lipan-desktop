use std::ffi::OsString;
use std::path::PathBuf;
use std::str::FromStr;

use crate::sample::Appearance;

pub(crate) const USAGE: &str = "\
render_demo [--terminal | --offscreen FILE] [--light]
            [--grid COLSxROWS] [--font-family NAME] [--font-size PX] [--scale FACTOR]

The native window uses the display scale. --scale applies to PNG output.
Configure the grid and fonts in the terminal itself when using --terminal.";

pub(crate) struct Options {
    pub(crate) appearance: Appearance,
    pub(crate) mode: Mode,
    pub(crate) grid: [u16; 2],
    pub(crate) font_family: Option<String>,
    pub(crate) font_size: f32,
    pub(crate) scale: f64,
}

pub(crate) enum Mode {
    Native,
    Terminal,
    Offscreen(PathBuf),
    Help,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            appearance: Appearance::Dark,
            mode: Mode::Native,
            grid: [80, 36],
            font_family: None,
            font_size: 16.0,
            scale: 1.0,
        }
    }
}

impl Options {
    pub(crate) fn parse() -> Result<Self, String> {
        let mut options = Self::default();
        let mut args = std::env::args_os().skip(1);
        let mut explicit_scale = false;
        while let Some(arg) = args.next() {
            let option = arg.to_str().ok_or("option names must be UTF-8")?;
            match option {
                "-h" | "--help" => {
                    return Ok(Self {
                        mode: Mode::Help,
                        ..options
                    });
                }
                "--light" => options.appearance = Appearance::Light,
                "--terminal" => options.set_mode(Mode::Terminal)?,
                "--offscreen" => {
                    options.set_mode(Mode::Offscreen(value(&mut args, option)?.into()))?;
                }
                "--grid" => options.grid = grid(&utf8_value(&mut args, option)?)?,
                "--font-family" => options.font_family = Some(utf8_value(&mut args, option)?),
                "--font-size" => options.font_size = number(&mut args, option)?,
                "--scale" => {
                    options.scale = number(&mut args, option)?;
                    explicit_scale = true;
                }
                _ => return Err(format!("unknown option {option}")),
            }
        }
        if explicit_scale && !matches!(options.mode, Mode::Offscreen(_)) {
            return Err(String::from("--scale requires --offscreen"));
        }
        Ok(options)
    }

    fn set_mode(&mut self, mode: Mode) -> Result<(), String> {
        if matches!(self.mode, Mode::Native) {
            self.mode = mode;
            Ok(())
        } else {
            Err(String::from("choose one of --terminal and --offscreen"))
        }
    }
}

fn value(args: &mut impl Iterator<Item = OsString>, option: &str) -> Result<OsString, String> {
    args.next()
        .ok_or_else(|| format!("{option} requires a value"))
}

fn utf8_value(args: &mut impl Iterator<Item = OsString>, option: &str) -> Result<String, String> {
    value(args, option)?
        .into_string()
        .map_err(|_| format!("{option} requires UTF-8 text"))
}

fn grid(value: &str) -> Result<[u16; 2], String> {
    let parse = || {
        let (cols, rows) = value.split_once('x')?;
        let cols = cols.parse::<u16>().ok().filter(|&n| n > 0)?;
        let rows = rows.parse::<u16>().ok().filter(|&n| n > 0)?;
        Some([cols, rows])
    };
    parse().ok_or_else(|| String::from("--grid requires positive COLSxROWS"))
}

fn number<F: FromStr + Copy + Into<f64>>(
    args: &mut impl Iterator<Item = OsString>,
    option: &str,
) -> Result<F, String> {
    let raw = utf8_value(args, option)?;
    raw.parse::<F>()
        .ok()
        .filter(|&value| {
            let n = value.into();
            n.is_finite() && n > 0.0
        })
        .ok_or_else(|| format!("{option} requires a positive finite number"))
}
