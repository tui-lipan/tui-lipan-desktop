# Git

## Checkpoints

Commit each coherent, green step as soon as it lands: a generator that works, a crate layer that
builds and passes its tests, a feature end to end, a refactor, a doc or skill update. Small,
reviewable commits beat one large one; never leave the tree red between commits.

Before committing:

1. `scripts/check` passes.
2. `git status --short` and `git diff --stat`: stage explicit paths only. Never sweep in unrelated
   files, scratch output or captures.
3. The change meets the definition of done in `AGENTS.md`: user docs for anything users can see,
   agent docs and skills, and roadmap status.

The `commit-msg` hook warns when a `feat` or `fix` commit changes `crates/` without touching
`README.md` or `docs/`. Treat the warning as a question: add the docs, or be sure users cannot see
the change.

## Messages

- Conventional commits, imperative, at most 72 characters, no trailing period:
  `feat(text): draw box characters without the font`.
- Types: `feat`, `fix`, `refactor`, `perf`, `test`, `docs`, `build`, `ci`, `chore`.
- Breaking changes are welcome. Mark them with `!` and add a `### Breaking changes` paragraph
  saying what breaks and how to migrate.
- The body explains why, when the subject cannot.

## Sign-off

Every commit carries a DCO `Signed-off-by`. Enable the hooks once per clone with
`git config core.hooksPath .githooks`: they add the sign-off and refuse a lockfile rewritten by a
local tui-lipan patch. Never use `--no-verify` to get past them.

## Releases

No workflow publishes this repo; a maintainer releases by hand when asked.

1. Open a `build!: prepare vX.Y.Z` PR. Bump the four workspace crates and their workspace
   dependencies in `Cargo.toml`, the `tui-lipan` requirement, and both install lines in `README.md`.
   Regenerate `Cargo.lock` from the registry with no local override, then run `scripts/check`.
   The Summary lists what shipped since the last tag and the Breaking changes apps must follow.
2. After the squash merge, tag the merge commit `vX.Y.Z` on `main` and push the tag.
3. Publish in dependency order, each after the previous one is on crates.io:
   `tui-lipan-desktop-text`, `tui-lipan-desktop-render`, `tui-lipan-desktop-window`, then
   `tui-lipan-desktop` (`cargo publish -p <crate>`).
4. `gh release create vX.Y.Z --title "tui-lipan-desktop X.Y.Z"` with the install snippet, one
   bullet per change linking its PR, and the Breaking changes, as earlier releases do.
5. Unblock the dependents: rozi's draft PRs waiting on this release.

## Safety

- Never force-push, rewrite pushed history, or run destructive commands without explicit approval.
- Push, tag and release only when asked.

## Pull requests

Work lands directly on `main` with checkpoint commits until the project moves to pull requests.
From then on:

- Titles follow the commit rules; PRs are squash-merged.
- The body follows `.github/PULL_REQUEST_TEMPLATE.md`.
- **Every PR that changes what users see includes captures** (before and after when
  something changed, a short recording for motion), made with the `desktop-capture` skill.
- Attach captures with `gh` itself: `gh pr create` and `gh pr comment` take
  `--attach './shot.png#alt text'` (repeatable). A body reference like `![alt](./shot.png)` becomes
  the uploaded file.
- A PR that needs another project's unreleased change (a new tui-lipan version, for example) opens
  as a draft (`gh pr create --draft`) with one line above `## Summary`:
  `> **Blocked:** waits for <project> <version or PR link>.`
  Once that release ships, update the dependency, delete the line and run `gh pr ready`.
