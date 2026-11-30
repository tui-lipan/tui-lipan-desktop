# Documentation

Docs are read by people in a hurry and by agents with limited context. Every extra sentence hides
the important ones.

## Where things go

| Content | Place |
| --- | --- |
| Using tui-lipan-desktop | `README.md` and `docs/` |
| Rules for working on the code | `AGENTS.md` and `.agents/instructions/` |
| Reusable procedures and source maps | `.agents/skills/` |
| Plans and design decisions | `dev/` |
| Why a piece of code is the way it is | a short comment at that code |

One fact lives in one place. Elsewhere, link to it.

## When to write

The rules below limit how much you write, never whether you write.

- **Every user-visible feature ships with its docs in the same commit.** That covers new screens,
  actions, keys, settings, CLI flags, and changed defaults. A feature without docs is not done.
- No doc change is needed only for a polish, an internal change, or a fix that makes the app do
  what the docs already say.

| Area | Page |
| --- | --- |
| Overview, status, docs index | `README.md` |
| Running an app natively, the public API, windows | `docs/getting-started.md` |
| Fonts, cell size, glyphs, scale | `docs/fonts.md` |
| Keyboard, mouse, IME, clipboard, drag and drop | `docs/input.md` |
| Images and pixel effects | `docs/graphics.md` |
| Screen readers | `docs/accessibility.md` |
| Platforms, GPU requirements, packaging | `docs/platforms.md` |

Add a row and a page when a new area does not fit, and link the page from `README.md`.

## How to write

- **Write the minimum.** A new feature gets the few sentences or table rows a user needs. A small
  change is one edited sentence.
- **Skip the obvious.** Do not explain that `Enter` confirms, what a clearly labeled setting does,
  or what a function's name already says.
- **Current behavior only.** A page for an unbuilt area says so in one line; delete that line when
  the feature lands. No history ("now", "no longer", "previously"), no migration notes. Those belong
  in the commit or PR.
- **No implementation detail in user docs**: no threads, caches, protocol handshakes or internal
  names.
- **Lead with the task.** Open with one to three sentences on what the page covers, then the
  common case, then options, then limits.
- **Tables for facts, prose for explanations,** numbered steps for procedures. Short paragraphs,
  sentence-case headings.
- **Cut as you add.** Reread the section you edited and remove what your change made redundant.
- Call the product `tui-lipan-desktop` consistently. Keys in code: `Ctrl+P`, `Esc`.
- Screenshots in docs come from isolated windows with neutral content (`desktop-capture` skill),
  never from a personal session.
