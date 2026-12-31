//! Compare the same view in four PNGs without opening a window.
//! cargo run -p tui-lipan-desktop --features native-render --example render_modes

use std::fs;

use tui_lipan::HeadingMode;
use tui_lipan::prelude::*;
use tui_lipan_desktop::{OffscreenOptions, render_offscreen};

struct Reader;

impl Component for Reader {
    type Properties = ();
    type State = ();
    type Message = ();

    fn create_state(&self, (): &()) {}

    fn update(&mut self, (): (), _: &mut Context<Self>) -> Update {
        Update::none()
    }

    fn view(&self, _: &Context<Self>) -> Element {
        let night = Color::rgb(16, 22, 36);
        let paper = Color::rgb(27, 36, 54);
        let ink = Color::rgb(228, 235, 248);
        let mut columns = HStack::new().gap(1);
        for (mode, title, accent, prose) in [
            (
                HeadingMode::Independent,
                "Independent",
                Color::rgb(121, 218, 198),
                "A heading can stand on its own. The frame below keeps a complete outline and leaves the heading in its original cells.",
            ),
            (
                HeadingMode::Joined,
                "Joined",
                Color::rgb(167, 174, 255),
                "A joined heading shares the frame's outline. Follow the sides of the title strip down to the border around this paragraph.",
            ),
            (
                HeadingMode::Detached,
                "Detached",
                Color::rgb(248, 192, 133),
                "A small gap separates this heading from its frame. The gap fits inside the border row, leaving just as much room for prose.",
            ),
        ] {
            let heading = HStack::new()
                .height(Length::Px(1))
                .padding((0, 2))
                .style(Style::new().bg(accent))
                .child(Text::new(title).style(Style::new().fg(night).bold()));
            let panel = Frame::new()
                .border(true)
                .border_style(BorderStyle::Rounded)
                .centered_border(true)
                .heading_mode(mode)
                .style(Style::new().fg(accent).bg(paper))
                .padding(1)
                .child(
                    DocumentView::new(prose)
                        .style(Style::new().fg(ink))
                        .scrollbar(false),
                );
            columns = columns.child(VStack::new().child(heading).child(panel));
        }
        let bar = StatusBar::new()
            .rounded(true)
            .inset_ends(true)
            .style(Style::new().bg(paper))
            .left(Text::new("  Reading room").style(Style::new().fg(ink).bold()))
            .right(Text::new("Heading styles  ").style(Style::new().fg(ink)));
        VStack::new()
            .style(Style::new().bg(night))
            .padding(1)
            .gap(1)
            .child(bar)
            .child(columns)
            .into()
    }
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all("captures/render_modes")?;
    for (name, native_rendering, native_text, native_paragraphs) in [
        ("grid", false, false, false),
        ("controls", true, false, false),
        ("prose", true, false, true),
        ("all", true, true, true),
    ] {
        let options = OffscreenOptions {
            columns: 94,
            rows: 15,
            native_rendering,
            native_text,
            native_paragraphs,
            ..OffscreenOptions::default()
        };
        let png = render_offscreen(App::new(), Reader, options)?;
        fs::write(format!("captures/render_modes/{name}.png"), png)?;
    }
    Ok(())
}
