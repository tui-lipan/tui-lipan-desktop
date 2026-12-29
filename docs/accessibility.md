# Accessibility

Native windows expose an accessibility tree to platform assistive technologies through
[AccessKit](https://accesskit.dev/) (AT-SPI on Linux, NSAccessibility on macOS, UI Automation on
Windows). The tree is built directly from `tui-lipan`'s `SemanticTree`—never inferred from screen
cells—and stays inactive with zero per-frame work until a screen reader or accessibility client
connects.

## What is exposed

- **Controls and structure**: roles, accessible names, descriptions, values, checked/selected/
  expanded/disabled/read-only/invalid/busy/modal states, numeric ranges (`Slider`, `NumberInput`,
  `ProgressBar`), tables with column headers, tab lists, lists, trees, links, and focus.
- **Editable text**: `Input` and `TextArea` expose text runs, caret position, and selection ranges.
  Masked inputs expose their mask character rather than the underlying secret; sensitive inputs
  expose no text.
- **Diffs**: each `DiffView` line is read after its line number and change sign, such as `12 +`.
- **Charts**: `Chart`, `Sparkline`, `Heatmap` and diagrams are images described by a text summary.
- **Terminal panes**: embedded `Terminal` panes expose their visible viewport rows, soft-wrap
  breaks, cursor position, and active viewport selection as read-only multi-line text.
  With `native-pane`, a trusted local host can [request the pane's outline](https://docs.tui-lipan.dev/hosting.html#embedding-a-local-app)
  and set `PaneFrameHandle::accessibility(true)`. The reader then gets the visible controls
  instead of a second copy of the terminal text. Focus follows the active pane. Password fields
  keep their role. Editor contents and control actions stay private.
- **Live regions**: nodes marked polite or assertive announce text changes to assistive technology.
  `Spinner` defaults to a polite busy status region.
- **Actions**: assistive technology requests (focus, activate/click, set text, replace selected
  text, set numeric value, increment/decrement, expand/collapse, scroll, set text selection) route
  back into `tui-lipan` as `HostEvent::SemanticAction` and trigger the same callbacks and state
  updates as keyboard and pointer input.

## Authoring accessible apps

Built-in widgets populate roles, names, ranges, text, and actions automatically. Use `Element`
modifiers when a widget needs an explicit label or live announcements:

```rust
use tui_lipan::automation::SemanticLive;
use tui_lipan::prelude::*;

Element::from(Text::new("Build succeeded"))
    .semantic_live(SemanticLive::Polite);

Element::from(Button::new("×"))
    .semantic_name("Close panel");
```

- `Element::semantic_name(name)` sets or overrides the accessible name (useful for icon-only
  buttons or unnamed containers). Avoid setting it directly on a `Text` node whose displayed text
  carries the message; it replaces that text as the accessible name.
- `Element::semantic_live(SemanticLive::Polite | SemanticLive::Assertive)` marks a node as a live
  region so updates to its text are announced.
- `ctx.announce(message, SemanticLive::Polite)` announces status that no widget on screen shows,
  such as a mode change or a finished copy, without a frame.

## Linux (AT-SPI)

On Linux, AccessKit watches `org.a11y.Status.IsEnabled` on the session D-Bus and connects to the
AT-SPI bus lazily when accessibility is enabled (for example by Orca or desktop accessibility
settings). When accessibility is disabled, no semantic snapshots are built and idle windows emit no
wakeups or frames.

## Screen reader results

Checked with Orca 51.2 on Wayland (headless Sway 1.12) and a tui-lipan build with
[#761](https://github.com/tui-lipan/tui-lipan/issues/761) to
[#764](https://github.com/tui-lipan/tui-lipan/issues/764) fixed. Orca got its key events from a
stand-in for the compositor's keyboard monitor, which Sway lacks. VoiceOver, Narrator and NVDA are
unchecked.

| Task | Orca |
| --- | --- |
| Hear each form label once | Yes. In a `Radio`, the group's label is repeated with each option. |
| Hear an error once when it appears | Yes, with the focus in the field or elsewhere |
| Hear a tooltip on its control | Yes |
| Hear whether a popover is open | No. Focus moving in and out is read, the state is not. |
| Hear the active palette result from the query | Yes, while typing and with the arrow keys |
| Read a chart summary, silent on updates | Yes, with Orca's object navigation |
| Tell added from removed diff lines | Yes, with the arrow keys, Say All or flat review |
| Hear the option an arrow key selects in a `Radio` | Yes |

With a masked input focused inside a native pane, Orca 51.2 announced the label and
“password text” once. The AT-SPI tree and Speech Dispatcher logs contained no password.
This check used a private Wayland session with headless Sway 1.12 and audio disabled.

## Current limits

- Terminal panes expose the visible viewport rather than full scrollback history.
- On Linux, AccessKit does not report expanded or invalid states, or which options form a group.
