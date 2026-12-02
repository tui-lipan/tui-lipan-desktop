# tui-lipan-desktop

Runs [tui-lipan](https://github.com/tui-lipan/tui-lipan) applications in a native window, drawn on
the GPU, without a terminal. The same widgets, layout and input handling work in both.

In development: milestone 4 (desktop frontend and gallery) is running against `tui-lipan`'s host
contract, with images, the full keyboard protocols and input-method preedit; see the
[roadmap](dev/roadmap.md).

A Linux launcher can pass its activation token to `DesktopOptions::with_activation_token`.
Use `launch_activation_token()` to read it. An existing window can request focus with
`ctx.host().activate(token, callback)`. Wayland asks for attention when the launcher supplied
no token or the compositor does not focus the window.

## Docs

| Page | Covers |
| --- | --- |
| [Getting started](docs/getting-started.md) | Running an app natively, windows |
| [Fonts](docs/fonts.md) | Fonts, cell size, glyphs, scale |
| [Input](docs/input.md) | Keyboard, mouse, IME, clipboard, drag and drop |
| [Graphics](docs/graphics.md) | Images and pixel effects |
| [Accessibility](docs/accessibility.md) | Screen readers |
| [Platforms](docs/platforms.md) | Supported systems, GPU requirements, packaging |

Contributors and agents start at [AGENTS.md](AGENTS.md).

## License

[MPL-2.0](LICENSE)
