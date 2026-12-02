//! Record what winit reports for keyboard input, as JSON lines of `RecordedInput`, for the key
//! fixtures. Run it in a compositor of its own (`scripts/record-key-fixtures`), type, and it exits
//! once input has stopped for `--idle-ms`.
//!
//! ```text
//! record-keys --out fixture.jsonl [--idle-ms 1500]
//! ```

use std::fs::File;
use std::io::{BufWriter, Write};
use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tui_lipan_desktop_window::{KeyReport, ModifiersReport, RecordedInput};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{Ime, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

struct Recorder {
    out: BufWriter<File>,
    idle: Duration,
    last: Option<Instant>,
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
}

impl Recorder {
    fn record(&mut self, input: &RecordedInput) {
        let line = serde_json::to_string(input).unwrap_or_default();
        let _ = writeln!(self.out, "{line}");
        self.last = Some(Instant::now());
    }
}

impl Recorder {
    /// A plain frame, so the compositor maps the window and gives it the keyboard.
    fn present(&mut self) {
        let (Some(window), Some(surface)) = (self.window.as_ref(), self.surface.as_mut()) else {
            return;
        };
        let size = window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return;
        };
        if surface.resize(width, height).is_err() {
            return;
        }
        if let Ok(mut buffer) = surface.buffer_mut() {
            buffer.fill(0x0020_2020);
            let _ = buffer.present();
        }
    }
}

impl ApplicationHandler for Recorder {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, _cause: StartCause) {
        if let Some(last) = self.last {
            if last.elapsed() >= self.idle {
                let _ = self.out.flush();
                event_loop.exit();
            } else {
                event_loop.set_control_flow(ControlFlow::WaitUntil(last + self.idle));
            }
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attributes = Window::default_attributes()
            .with_title("record-keys")
            .with_inner_size(LogicalSize::new(400.0, 200.0));
        let Ok(window) = event_loop.create_window(attributes) else {
            event_loop.exit();
            return;
        };
        window.set_ime_allowed(true);
        window.set_ime_cursor_area(PhysicalPosition::new(10, 10), PhysicalSize::new(10, 20));
        let window = Rc::new(window);
        self.surface = softbuffer::Context::new(window.clone())
            .and_then(|context| softbuffer::Surface::new(&context, window.clone()))
            .ok();
        window.request_redraw();
        self.window = Some(window);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::KeyboardInput { event, .. } => {
                self.record(&RecordedInput::Key(KeyReport::from(&event)));
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.record(&RecordedInput::Modifiers(ModifiersReport::from(modifiers)));
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                self.record(&RecordedInput::Preedit { text, cursor });
            }
            WindowEvent::Ime(Ime::Commit(text)) => self.record(&RecordedInput::Commit(text)),
            WindowEvent::Ime(Ime::Disabled) => self.record(&RecordedInput::ImeDisabled),
            WindowEvent::CloseRequested => {
                let _ = self.out.flush();
                event_loop.exit();
            }
            WindowEvent::RedrawRequested => self.present(),
            WindowEvent::Resized(_) => {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            _ => {}
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut out = None;
    let mut idle = Duration::from_millis(1500);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out = args.next(),
            "--idle-ms" => idle = Duration::from_millis(args.next().ok_or("--idle-ms")?.parse()?),
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    let out = BufWriter::new(File::create(out.ok_or("--out is required")?)?);
    let event_loop = EventLoop::new()?;
    let mut recorder = Recorder {
        out,
        idle,
        last: None,
        window: None,
        surface: None,
    };
    event_loop.run_app(&mut recorder)?;
    Ok(())
}
