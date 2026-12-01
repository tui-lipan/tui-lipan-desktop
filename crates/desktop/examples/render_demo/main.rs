use std::error::Error;
use std::io::{self, Write};

mod native;
mod options;
mod runtime;
mod sample;

use options::{Mode, Options, USAGE};
use sample::Sample;
use tui_lipan_desktop_text::ScaleFactor;

fn main() -> Result<(), Box<dyn Error>> {
    let options =
        Options::parse().map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    match &options.mode {
        Mode::Help => writeln!(io::stdout().lock(), "{USAGE}")?,
        Mode::Terminal => options
            .appearance
            .app()
            .mount(Sample(options.appearance))
            .run()?,
        Mode::Native => native::run(&options, native::make_fonts(&options, ScaleFactor(1.0))?)?,
        Mode::Offscreen(path) => {
            let fonts = native::make_fonts(&options, ScaleFactor(options.scale))?;
            native::write_png(&options, fonts, path)?;
        }
    }
    Ok(())
}
