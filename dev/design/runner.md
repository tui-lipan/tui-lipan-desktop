# Host-neutral runner

`AppRunner::run` owns the loop, consumes crossterm-typed events and writes to a concrete terminal. winit owns
its own loop on the main thread. The runtime has to become something a host drives. This work is in
tui-lipan and is worthwhile without a desktop host: embedding, deterministic tests, the web backend.

## Target

```rust
impl<C: Component> HostedApp<C> {
    pub fn new(app: App, component: C, props: C::Properties, host: HostProfile) -> Result<Self>;
    pub fn set_waker(&mut self, wake: Arc<dyn Fn() + Send + Sync>);
    pub fn dispatch(&mut self, event: HostEvent) -> Result<()>;
    pub fn advance(&mut self, now: Instant) -> Result<Wait>;        // Now, Until(Instant), Idle, Exit
    pub fn frame(&mut self) -> Result<Option<PresentationFrame<'_>>>; // None when nothing changed
    pub fn presented(&mut self, generation: u64, outcome: PresentOutcome);
}
```

- `HostEvent` is tui-lipan's: key, text, preedit, pointer with sub-cell position, scroll, resize with
  cell pixel size, focus, color scheme, palette, drag and drop, close request.
- `HostProfile` states capabilities: surfaces, images, key releases, host services, and whether the
  process can be suspended or hand its terminal over.
- `HostServices` is a trait: clipboard, title, pointer shape, notifications, URLs, caret rectangle.
- The waker builds on `CommandWake`, which already runs a hook on every notification.

## What stays with the terminal host

Raw mode, alternate screen, inline and transcript surfaces, keyboard enhancement, signals and job
control, color queries, size polling, hang-up, handoff to external programs, frame output. The
terminal host becomes a loop around `HostedApp`, and `App::mount(..).run()` keeps its meaning.

Programs that need a terminal handoff get an error from a host without one; the application offers
another way (rozi opens a pane).

## Order

Each step is behavior-preserving, green and committed on its own.

1. Replace crossterm's `Event` inside the loop with owned types. Termina (Unix), crossterm (Windows)
   and the inline reader each convert directly, instead of meeting at crossterm's types.
2. Put clock reads behind the runtime clock; make every deadline visible as one value.
3. Lift input batching, pointer pacing and resize coalescing out of the loop body into units with
   explicit state.
4. Put drawing behind a presenter: the loop asks for a frame and reports the outcome.
5. Move host services behind `HostServices`.
6. Split the loop into `dispatch`, `advance`, `frame`, `presented`; the terminal host drives them.
7. Drive `TestBackend`, headless runs and `WebTerminal` from the same object, and delete their
   duplicated loops.
8. Publish the host API, documented in tui-lipan's docs.

## Must not change

Terminal output bytes, input latency, idle wakeups, suspend and resume, panic restore, and the
one-frame-per-burst behavior.

## Open

- Whether `HostedApp` can be driven on a thread other than the creator's. Assume not.
- How a blocking on-UI-thread command behaves under a host that must keep answering its window
  system.
