# tui-lipan-desktop agent guide

tui-lipan-desktop runs [tui-lipan](../tui-lipan) applications in a native window, drawn on the GPU,
with no outer terminal. tui-lipan owns components, layout, widgets, focus and the cells they paint;
this repository owns windows, native input, text rasterization and pixel composition.
[rozi](../rozi) is its flagship application.

## How we work

- **Build the finished thing.** No MVPs, stubs or "good enough for now". Pick the best available
  design, even when it is more work. Size is not a reason to cut a corner: with agents, large work
  is cheap. A roadmap gate decides whether to go on; it never excuses unfinished work before it.
- **Breaking changes are welcome.** There is no backward compatibility to keep. Rename, reshape and
  delete freely; never leave aliases, shims or deprecated paths.
- **Fix what you touch.** If you notice related work that would improve the repository (a bad
  name, a duplicated helper, a stale doc, a missing abstraction), do it now, in its own commit.
- **Fix upstream, not here.** If tui-lipan (or rozi) is missing something worth having in a
  framework, or has a bug, change it there. Never write a local workaround. Rules:
  [framework.md](.agents/instructions/framework.md).
- **One widget implementation.** Widgets paint cells in tui-lipan, once, for every frontend. Never
  draw, lay out or hit-test a widget here. Rules: [rendering.md](.agents/instructions/rendering.md).
- **One vocabulary, best fidelity.** Draw what tui-lipan describes as well as a GPU can: smooth
  motion, soft shadows, effects composited instead of baked into cells. Every such enhancement has
  a cell fallback in tui-lipan. Never give apps desktop-only content or a reason to ask which host
  they run on: that is a GUI that looks like a TUI. Spend desktop work on what the terminal protocol
  limits (input, graphics, clipboard, windows, accessibility), not on pixel freedom.
- **Commit every checkpoint.** A checkpoint is a coherent, green step. Rules:
  [git.md](.agents/instructions/git.md).
- **Show visual changes.** Any change a user can see is captured and attached to the PR or the
  hand-off. Use the `desktop-capture` skill.
- **Drive terminals with rozi.** Use rozi for builds, long-running processes and terminal
  comparisons. Do not use tmux, screen or ad-hoc PTY scripts.
- **Keep tests slim.** Test real logic only, never what tui-lipan already tests. Rules:
  [testing.md](.agents/instructions/testing.md).
- **Document every feature, briefly.** A change users can see or configure ships with its user docs
  in the same commit. Keep them short and skip the obvious. Rules:
  [documentation.md](.agents/instructions/documentation.md).

## Definition of done

A change is done when all of these hold, in the same commit:

1. It works end to end, and `scripts/check` passes.
2. Tests cover the logic that earns them ([testing.md](.agents/instructions/testing.md)).
3. **User docs** (`README.md`, `docs/`) describe any behavior, key, setting or API users can see.
4. Agent docs and skills reflect anything the next agent needs to know.
5. Visible changes are captured.
6. `dev/roadmap.md` shows the new status when a roadmap item is finished.

## Always

- Rust 1.96, edition 2024. Do not run Cargo commands concurrently.
- Preserve changes you did not make. Never discard or overwrite someone else's work.
- Never touch the developer's live rozi sessions, config or desktop configuration; tests and probes
  use isolated directories and windows they own.
- Follow the boundaries in [architecture.md](.agents/instructions/architecture.md). `cargo deny`
  enforces them; never widen a `wrappers` list to get a build through.
- No frame without damage: an idle window draws nothing and wakes for nothing.
- The terminal frontend's output is a contract. Upstream work for this project must not change it.
- Pane output is untrusted. Nothing a pane writes reaches the OS (clipboard, URLs, files,
  notifications) except through a tui-lipan policy.

## Checks

`scripts/check` runs everything CI runs. Run it before every commit. While editing, use the
narrowest command (`cargo test -p tui-lipan-desktop-text <name>`). Use `scripts/fmt` to format.

## Read before editing

| Work | Read |
| --- | --- |
| Crate boundaries, data flow, threads | [architecture.md](.agents/instructions/architecture.md) |
| Text, glyphs, surfaces, GPU, damage | [rendering.md](.agents/instructions/rendering.md) |
| Windows, keyboard, mouse, IME, clipboard, accessibility | [window.md](.agents/instructions/window.md) |
| The frame contract with tui-lipan | [dev/design/presentation.md](dev/design/presentation.md) |
| The host-neutral runner in tui-lipan | [dev/design/runner.md](dev/design/runner.md) |
| Gates, measurements, comparisons | [dev/design/evaluation.md](dev/design/evaluation.md) |
| Tests and fixtures | [testing.md](.agents/instructions/testing.md) |
| Docs | [documentation.md](.agents/instructions/documentation.md) |
| tui-lipan changes, dependencies | [framework.md](.agents/instructions/framework.md) |
| Commits, PRs, releases | [git.md](.agents/instructions/git.md) |
| This guide, instructions or skills | [agent-docs.md](.agents/instructions/agent-docs.md) |
| What to build next | [dev/roadmap.md](dev/roadmap.md) |

## Skills

Skills in `.agents/skills/` hold reusable know-how. Load the matching one before starting, and do
not rediscover what a skill already records.

| Skill | Use for |
| --- | --- |
| `tui-lipan-host` | tui-lipan's runner, renderer, input and image seams: source map, verified facts, anchor check |
| `desktop-capture` | Capturing windows, and the matching Ghostty reference, for comparisons and hand-offs |
| `tui-lipan-app-builder` | Components, state, messages, props, focus, async commands |
| `tui-lipan-visual` | Headless renders and snapshot debugging |

**Skills are maintained like code.** When you learn something another agent would otherwise have
to rediscover (a workflow, a gotcha, a source location, a command), add it to the skill it
belongs to in the same commit. If a skill is wrong or stale, fix it. The `tui-lipan-*` skills other
than `tui-lipan-host` are synced copies: improve them in `../tui-lipan`, then run
`scripts/sync-tui-lipan-skills`.
