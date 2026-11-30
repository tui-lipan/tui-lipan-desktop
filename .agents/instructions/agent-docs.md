# Agent docs

`AGENTS.md`, `.agents/instructions/` and `.agents/skills/` are how one agent's knowledge reaches
the next. Keep them accurate, short and current: stale guidance is worse than none.

## What goes where

- **`AGENTS.md`**: what the project is, how we work, rules that apply to every change, and the
  routing tables. Nothing area-specific.
- **`.agents/instructions/<area>.md`**: rules for one area, phrased as what to do. Rules, not
  tutorials.
- **`.agents/skills/<name>/SKILL.md`**: reusable know-how for a recurring task: procedures, source
  maps, commands, gotchas, verified facts. Supporting files go in `references/` and `scripts/`.

## Keeping them current

- Update them in the same commit as the change that makes them wrong.
- When you solve something the next agent would otherwise rediscover (where a thing lives in
  an upstream dependency, how to drive a flow in rozi, a pitfall), add it to the matching skill. If no skill fits
  and the task will recur, create one and list it in `AGENTS.md`.
- When something proves wrong, fix or delete it. Do not add a correction next to the stale text.
- Record facts you verified. Mark anything inferred but unchecked as such, and check it when you
  can.

## Writing them

- Concise and imperative. One rule once. Link instead of repeating.
- No history, no dates, except in a skill's facts that are tied to a pinned revision.
- A skill's `description` says what it does and when to load it, specifically enough that an agent
  picks it at the right moment.
- `tui-lipan-*` skills are synced copies from `../tui-lipan`: change them there, then run
  `scripts/sync-tui-lipan-skills`. `scripts/check` rejects local edits.
