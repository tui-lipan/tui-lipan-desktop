use std::sync::Arc;
use std::time::Duration;

use tui_lipan::prelude::*;
use tui_lipan::style::ThemePalette;

pub(crate) const STEP: Duration = Duration::from_millis(45);
const STEPS: u8 = 32;

#[derive(Clone, Copy, Default)]
pub(crate) enum Appearance {
    #[default]
    Dark,
    Light,
}

impl Appearance {
    pub(crate) fn foreground(self) -> [u8; 3] {
        match self {
            Self::Dark => [230, 235, 239],
            Self::Light => [37, 45, 54],
        }
    }

    pub(crate) fn background(self) -> [u8; 3] {
        match self {
            Self::Dark => [19, 26, 34],
            Self::Light => [247, 245, 240],
        }
    }

    fn accent(self) -> Color {
        match self {
            Self::Dark => Color::Rgb(106, 211, 187),
            Self::Light => Color::Rgb(0, 110, 93),
        }
    }

    pub(crate) fn app(self) -> App {
        let rgb = |[r, g, b]: [u8; 3]| Color::Rgb(r, g, b);
        App::new()
            .title("tui-lipan renderer demo")
            .mouse(true)
            .theme(
                ThemePalette::new(
                    rgb(self.foreground()),
                    rgb(self.background()),
                    self.accent(),
                )
                .caret_blinking(false)
                .into_theme(),
            )
    }
}

pub(crate) struct Sample(pub(crate) Appearance);

#[derive(Default)]
pub(crate) struct State {
    text: Arc<str>,
    animation: Animation,
    pub(crate) exit: bool,
}

impl State {
    pub(crate) fn animating(&self) -> bool {
        matches!(self.animation, Animation::Playing(_))
    }
}

#[derive(Default)]
enum Animation {
    #[default]
    Ready,
    Playing(u8),
    Finished,
}

impl Animation {
    fn progress(&self) -> f64 {
        match *self {
            Self::Ready => 0.0,
            Self::Playing(step) => f64::from(step) / f64::from(STEPS),
            Self::Finished => 1.0,
        }
    }
}

pub(crate) enum Message {
    Edit(Arc<str>),
    Animate,
    Tick,
}

impl Component for Sample {
    type State = State;
    type Message = Message;
    type Properties = ();

    fn create_state(&self, (): &()) -> State {
        State::default()
    }

    fn init(&mut self, ctx: &mut Context<Self>) -> Update {
        ctx.request_focus("sample-input");
        Update::none()
    }

    fn update(&mut self, message: Message, ctx: &mut Context<Self>) -> Update {
        match message {
            Message::Edit(value) => ctx.state.text = value,
            Message::Animate if !ctx.state.animating() => {
                ctx.state.animation = Animation::Playing(0);
                return next_tick(ctx);
            }
            Message::Tick => {
                let Animation::Playing(step) = ctx.state.animation else {
                    return Update::none();
                };
                if step + 1 < STEPS {
                    ctx.state.animation = Animation::Playing(step + 1);
                    return next_tick(ctx);
                }
                ctx.state.animation = Animation::Finished;
            }
            Message::Animate => return Update::none(),
        }
        Update::render()
    }

    fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
        if key.is(KeyCode::Esc) {
            ctx.state.exit = true;
            ctx.quit();
            return KeyUpdate::handled(Update::none());
        }
        KeyUpdate::unhandled(Update::none())
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        let accent = Style::new().fg(self.0.accent());
        let controls = HStack::new()
            .gap(1)
            .height(Length::Auto)
            .child(
                Input::new(ctx.state.text.clone())
                    .placeholder("Type to test the caret")
                    .on_change(
                        ctx.link()
                            .callback(|event: InputEvent| Message::Edit(event.value)),
                    )
                    .key("sample-input"),
            )
            .child(Button::new("Animate").on_click(ctx.link().callback(|_| Message::Animate)));
        VStack::new()
            .padding((0, 1))
            .gap(1)
            .child(Text::new("tui-lipan renderer demo").style(accent.bold()))
            .child(controls)
            .child(
                ProgressBar::new(ctx.state.animation.progress())
                    .progress_style(ProgressStyle::Line)
                    .filled_style(accent)
                    .empty_style(Style::new().dim()),
            )
            .child(
                ScrollView::new().scrollbar(true).child(
                    VStack::new()
                        .height(Length::Auto)
                        .children(specimens(&accent)),
                ),
            )
            .into()
    }
}

fn next_tick(ctx: &Context<Sample>) -> Update {
    Update::render_with_command(
        ctx.link()
            .command_after(STEP, |link| link.send(Message::Tick)),
    )
}

fn specimen(spans: impl IntoIterator<Item = Span>) -> Element {
    Text::from_spans(spans)
        .width(Length::Flex(1))
        .overflow(Overflow::Clip)
        .into()
}

fn label(text: &str, style: &Style) -> Element {
    specimen([Span::new(text).style(style.bold())])
}

fn symbols(first: u32, last: u32) -> impl Iterator<Item = Element> {
    (first..=last).step_by(64).map(move |start| {
        let text: String = (start..=(start + 63).min(last))
            .filter_map(char::from_u32)
            .collect();
        specimen([Span::new(text)])
    })
}

fn specimens(accent: &Style) -> Vec<Element> {
    let mut rows = vec![
        specimen([Span::new(
            "The quick brown fox jumps over the lazy dog.  0123456789",
        )]),
        specimen([
            Span::new("Bold").bold(),
            Span::new("   "),
            Span::new("Italic").style(Style::new().italic()),
            Span::new("   "),
            Span::new("Bold italic").style(Style::new().bold().italic()),
            Span::new("   "),
            Span::new("Faint").style(Style::new().dim()),
            Span::new("   "),
            Span::new(" Reverse ").style(Style::new().reverse()),
        ]),
        specimen([
            Span::new("Underline")
                .style(Style::new().underline().underline_color(Color::LightCyan)),
            Span::new("   "),
            Span::new("Strikethrough").style(Style::new().strikethrough()),
        ]),
        specimen([Span::new("日本語   한글   e\u{301}  n\u{303}   🦀  👩🏽‍💻")]),
        specimen([
            // nf-cod-terminal U+EA85, nf-cod-symbol_color U+EB5C
            Span::new("Nerd Font          "),
            // nf-pl-left_hard_divider U+E0B0, nf-pl-right_hard_divider U+E0B2
            Span::new(" Powerline ").fg(Color::Black).bg(Color::Cyan),
            Span::new("").fg(Color::Cyan).bg(Color::Magenta),
            Span::new(" Forward ").fg(Color::White).bg(Color::Magenta),
            Span::new("").fg(Color::Yellow).bg(Color::Magenta),
            Span::new(" Back ").fg(Color::Black).bg(Color::Yellow),
        ]),
        label("Box drawing", accent),
        specimen([Span::new(
            "┌────┬────┐  ╔════╦════╗  ┏━━━━┳━━━━┓  ╭───────────╮",
        )]),
        specimen([Span::new(
            "├────┼────┤  ╠════╬════╣  ┣━━━━╋━━━━┫  │╲╱╲╱╲╱╲╱╲╱╲│",
        )]),
        specimen([Span::new(
            "└────┴────┘  ╚════╩════╝  ┗━━━━┻━━━━┛  ╰───────────╯",
        )]),
    ];
    rows.extend(symbols(0x2500, 0x257f));
    rows.push(label("Block elements", accent));
    rows.extend(symbols(0x2580, 0x259f));
    rows.push(label("Braille", accent));
    rows.extend(symbols(0x2800, 0x28ff));
    rows.extend(colors(accent));
    rows
}

fn colors(accent: &Style) -> impl Iterator<Item = Element> {
    const ANSI: [Color; 16] = [
        Color::Black,
        Color::Red,
        Color::Green,
        Color::Yellow,
        Color::Blue,
        Color::Magenta,
        Color::Cyan,
        Color::Gray,
        Color::DarkGray,
        Color::LightRed,
        Color::LightGreen,
        Color::LightYellow,
        Color::LightBlue,
        Color::LightMagenta,
        Color::LightCyan,
        Color::White,
    ];
    let ansi = specimen(ANSI.into_iter().map(|color| Span::new("    ").bg(color)));
    let indexed = (0..=u8::MAX).step_by(64).map(|start| {
        specimen((start..=start + 63).map(|index| Span::new(" ").bg(Color::Indexed(index))))
    });
    let rgb =
        specimen((0..64).map(|step| Span::new(" ").bg(Color::Rgb(3 * step, 255 - 4 * step, 230))));
    [
        label("ANSI colors", accent),
        ansi,
        label("Indexed colors", accent),
    ]
    .into_iter()
    .chain(indexed)
    .chain([label("RGB colors", accent), rgb])
}
