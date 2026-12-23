#![allow(clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use tui_lipan::automation::ClockMode;
use tui_lipan::host::{
    HostEvent, HostProfile, HostScroll, HostedApp, PixelSize as HostPixelSize, PresentOutcome,
    ScrollDelta, Wait,
};
use tui_lipan::prelude::*;
use tui_lipan::{CellEffect, EffectCell, EffectContext, OverlayId};
use tui_lipan_desktop::{FrameScene, Palette};
use tui_lipan_desktop_render::{AdapterChoice, Renderer};
use tui_lipan_desktop_text::{FontConfig, Fonts, PixelSize, ScaleFactor};

fn test_fonts() -> Fonts {
    Fonts::with_font_data(
        FontConfig::default(),
        ScaleFactor(1.0),
        [include_bytes!("../../text/tests/fonts/JetBrainsMono-Regular.ttf").to_vec()],
    )
    .expect("embedded test font")
}

fn make_profile(cols: u16, rows: u16, cell: PixelSize, max_surfaces: usize) -> HostProfile {
    let mut profile = HostProfile::new(
        cols,
        rows,
        HostPixelSize {
            width: cell.width,
            height: cell.height,
        },
    );
    profile.clock = ClockMode::Controlled;
    profile.palette = Some(Palette::dark().to_host_colors());
    profile.max_surfaces = max_surfaces;
    profile
}

fn key(code: KeyCode) -> HostEvent {
    HostEvent::Key(KeyEvent::new(code, KeyMods::NONE))
}

struct DrivenHost<C: Component> {
    hosted: HostedApp<C>,
    fonts: Fonts,
    scene: FrameScene,
    size: PixelSize,
    renderer: Option<Renderer>,
}

impl<C: Component<Properties = ()>> DrivenHost<C> {
    fn new(component: C, cols: u16, rows: u16, max_surfaces: usize, render_gpu: bool) -> Self {
        let fonts = test_fonts();
        let cell = fonts.metrics().cell;
        let size = PixelSize {
            width: u32::from(cols) * cell.width,
            height: u32::from(rows) * cell.height,
        };
        let profile = make_profile(cols, rows, cell, max_surfaces);
        let hosted = HostedApp::new(
            App::new().focus_policy(FocusPolicy::Auto),
            component,
            (),
            profile,
            (),
        )
        .expect("hosted app");
        let scene = FrameScene::new(Palette::dark());
        let renderer =
            render_gpu.then(|| Renderer::offscreen(AdapterChoice::System).expect("offscreen GPU"));
        Self {
            hosted,
            fonts,
            scene,
            size,
            renderer,
        }
    }

    fn step_frame(&mut self) -> Option<(usize, usize)> {
        let mut last = None;
        for _ in 0..8 {
            match self.hosted.advance().expect("advance") {
                Wait::Now => {
                    if let Some(frame) = self.hosted.frame().expect("frame") {
                        let gen_id = frame.generation;
                        let surface_count = frame.surfaces.len();
                        self.scene.update(&mut self.fonts, &frame, self.size);
                        let converted = self.scene.last_converted_cells();
                        drop(frame);
                        if let Some(renderer) = &mut self.renderer {
                            let scene = self.scene.scene().expect("scene");
                            renderer
                                .render(scene, &mut self.fonts, || {})
                                .expect("render");
                        }
                        self.scene.submitted();
                        self.hosted.presented(gen_id, PresentOutcome::Presented);
                        last = Some((surface_count, converted));
                    }
                }
                Wait::Until(_) | Wait::Idle | Wait::Exit => break,
            }
        }
        last
    }

    fn pixels(&mut self) -> Vec<u8> {
        let renderer = self.renderer.as_mut().expect("gpu renderer enabled");
        renderer.pixels().expect("readback").rgba.clone()
    }

    fn surface_clip(&self, index: usize) -> Option<tui_lipan_desktop_text::PixelRect> {
        Some(self.scene.scene()?.surfaces.get(index)?.clip)
    }

    fn surface_motion(&self, index: usize) -> Option<(i32, i32, f32)> {
        let surface = self.scene.scene()?.surfaces.get(index)?;
        #[allow(clippy::cast_possible_truncation)]
        Some((
            surface.origin.x.round() as i32,
            surface.origin.y.round() as i32,
            surface.opacity,
        ))
    }
}

// --- Command palette scenario ---

struct PaletteScenario;

#[derive(Default)]
struct PaletteState {
    open: bool,
}

enum PaletteMsg {
    Toggle,
    Close,
}

impl Component for PaletteScenario {
    type Message = PaletteMsg;
    type Properties = ();
    type State = PaletteState;

    fn create_state(&self, (): &()) -> PaletteState {
        PaletteState::default()
    }

    fn init(&mut self, ctx: &mut Context<Self>) -> Update {
        let registry = ctx.command_registry();
        for (id, label) in [
            ("app.open-main", "Open src/main.rs"),
            ("app.open-lib", "Open src/lib.rs"),
            ("app.toggle-wrap", "Toggle word wrap"),
            ("editor.save", "Editor: Save"),
            ("editor.save-all", "Editor: Save all"),
        ] {
            registry.register(
                CommandEntry::builder(id)
                    .label(label)
                    .category("Commands")
                    .enabled(true)
                    .handler(Callback::new(|()| {}))
                    .build(),
            );
        }
        Update::none()
    }

    fn update(&mut self, msg: PaletteMsg, ctx: &mut Context<Self>) -> Update {
        match msg {
            PaletteMsg::Toggle => ctx.state.open = !ctx.state.open,
            PaletteMsg::Close => ctx.state.open = false,
        }
        Update::render()
    }

    fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
        if key.code == KeyCode::Char('p') && key.mods == KeyMods::NONE {
            ctx.link().send(PaletteMsg::Toggle);
            return KeyUpdate::handled(Update::render());
        }
        KeyUpdate::unhandled(Update::none())
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        let mut root = VStack::new()
            .style(Style::new().bg(Color::Rgb(18, 24, 34)).fg(Color::White))
            .padding(1)
            .gap(1)
            .child(Text::new("p: open palette | q: quit"))
            .child(
                Frame::new()
                    .title("Workspace")
                    .border(true)
                    .padding(1)
                    .child(Text::new("Background editor content line.\n".repeat(16))),
            );
        if ctx.state.open {
            root = root.child(
                CommandPalette::new()
                    .title("Commands")
                    .width(Length::Px(60))
                    .height(Length::Px(14))
                    .on_close(ctx.link().callback(|()| PaletteMsg::Close)),
            );
        }
        root.into()
    }
}

#[test]
fn command_palette_multi_surface_matches_pixels_and_cuts_converted_cells() {
    let mut single = DrivenHost::new(PaletteScenario, 100, 32, 1, true);
    let mut multi = DrivenHost::new(PaletteScenario, 100, 32, 16, true);

    single.step_frame();
    multi.step_frame();
    assert_eq!(single.pixels(), multi.pixels(), "initial base frame pixels");

    // Open palette (default Color::Reset opaque modal — must NOT be see-through!)
    single.hosted.dispatch(key(KeyCode::Char('p')));
    multi.hosted.dispatch(key(KeyCode::Char('p')));
    let (s_cnt_open, s_cells_open) = single.step_frame().expect("single open");
    let (m_cnt_open, m_cells_open) = multi.step_frame().expect("multi open");
    assert_eq!(s_cnt_open, 1);
    assert_eq!(m_cnt_open, 2);
    assert!(
        m_cells_open < s_cells_open,
        "opening palette should convert fewer cells: multi={m_cells_open} vs single={s_cells_open}"
    );
    assert_eq!(
        single.pixels(),
        multi.pixels(),
        "open command palette must match single-surface frame pixel for pixel"
    );

    // Type inside palette
    single.hosted.dispatch(key(KeyCode::Char('s')));
    multi.hosted.dispatch(key(KeyCode::Char('s')));
    let (_, s_cells_type) = single.step_frame().expect("single type");
    let (m_cnt_type, m_cells_type) = multi.step_frame().expect("multi type");
    assert_eq!(m_cnt_type, 2);
    assert!(
        m_cells_type < s_cells_type,
        "typing in palette should convert fewer cells: multi={m_cells_type} vs single={s_cells_type}"
    );
    assert_eq!(
        single.pixels(),
        multi.pixels(),
        "filtered command palette must match single-surface frame pixel for pixel"
    );

    // Close palette — 0 cells converted on multi-surface!
    single.hosted.dispatch(key(KeyCode::Esc));
    multi.hosted.dispatch(key(KeyCode::Esc));
    let (_, s_cells_close) = single.step_frame().expect("single close");
    let (m_cnt_close, m_cells_close) = multi.step_frame().expect("multi close");
    assert_eq!(m_cnt_close, 1);
    assert_eq!(
        m_cells_close, 0,
        "closing palette should convert zero cells (single converted {s_cells_close})"
    );
    assert!(s_cells_close > 0);
    assert_eq!(
        single.pixels(),
        multi.pixels(),
        "closed command palette must restore exact base pixels"
    );
}

// --- Restacking solid-bg toasts ---

struct ToastGlideScenario;

#[derive(Default)]
struct ToastGlideState {
    second: Option<OverlayId>,
}

enum ToastGlideMsg {
    PushTwo,
    DismissNewest,
}

impl Component for ToastGlideScenario {
    type Message = ToastGlideMsg;
    type Properties = ();
    type State = ToastGlideState;

    fn create_state(&self, (): &()) -> ToastGlideState {
        ToastGlideState::default()
    }

    fn update(&mut self, msg: ToastGlideMsg, ctx: &mut Context<Self>) -> Update {
        let instant_cfg = TransitionConfig {
            duration: Duration::ZERO,
            easing: Easing::Linear,
        };
        let instant = VisibilityAnimation::new()
            .enter(instant_cfg)
            .exit(instant_cfg);
        let restack = TransitionConfig {
            duration: Duration::from_millis(200),
            easing: Easing::Linear,
        };
        match msg {
            ToastGlideMsg::PushTwo => {
                ctx.toast().push(
                    Toast::new("Build succeeded (0 warnings)")
                        .frame_style(Style::new().bg(Color::Rgb(28, 44, 64)).fg(Color::White))
                        .duration(30.0)
                        .animation(instant.clone())
                        .restack(restack),
                );
                let second = ctx.toast().push(
                    Toast::new("Tests passed (42/42)")
                        .frame_style(Style::new().bg(Color::Rgb(36, 56, 44)).fg(Color::White))
                        .duration(30.0)
                        .animation(instant)
                        .restack(restack),
                );
                ctx.state.second = Some(second);
            }
            ToastGlideMsg::DismissNewest => {
                if let Some(id) = ctx.state.second.take() {
                    ctx.toast().dismiss(id);
                }
            }
        }
        Update::render()
    }

    fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
        let msg = match key.code {
            KeyCode::Char('1') => ToastGlideMsg::PushTwo,
            KeyCode::Char('2') => ToastGlideMsg::DismissNewest,
            _ => return KeyUpdate::unhandled(Update::none()),
        };
        KeyUpdate::handled(self.update(msg, ctx))
    }

    fn view(&self, _ctx: &Context<Self>) -> Element {
        VStack::new()
            .style(Style::new().bg(Color::Rgb(14, 18, 26)).fg(Color::White))
            .padding(1)
            .child(Text::new("Live dashboard background\n".repeat(24)))
            .into()
    }
}

#[test]
fn restacking_toasts_glide_with_zero_cells_converted_and_match_pixels() {
    let mut single = DrivenHost::new(ToastGlideScenario, 100, 32, 1, true);
    let mut multi = DrivenHost::new(ToastGlideScenario, 100, 32, 16, true);
    single.step_frame();
    multi.step_frame();

    single.hosted.dispatch(key(KeyCode::Char('1')));
    multi.hosted.dispatch(key(KeyCode::Char('1')));
    let (_, s_push) = single.step_frame().expect("single push");
    let (m_surfaces, m_push) = multi.step_frame().expect("multi push");
    assert_eq!(m_surfaces, 3);
    assert!(m_push < s_push, "push: multi={m_push} vs single={s_push}");
    assert_eq!(single.pixels(), multi.pixels(), "two toasts pixel parity");

    single.hosted.dispatch(key(KeyCode::Char('2')));
    multi.hosted.dispatch(key(KeyCode::Char('2')));
    single.step_frame();
    multi.step_frame();

    let cell_h = i32::try_from(multi.fonts.metrics().cell.height).expect("cell height");
    let mut single_glide_cells = 0usize;
    let mut multi_glide_cells = 0usize;
    let mut glide_frames = 0usize;
    let mut saw_subcell = false;
    for _ in 0..8 {
        single.hosted.advance_clock(Duration::from_millis(24));
        multi.hosted.advance_clock(Duration::from_millis(24));
        let s = single.step_frame();
        let m = multi.step_frame();
        if let (Some((_, sc)), Some((ms, mc))) = (s, m) {
            assert_eq!(ms, 2);
            single_glide_cells += sc;
            multi_glide_cells += mc;
            glide_frames += 1;
            let (_, oy, _) = multi.surface_motion(1).expect("toast surface");
            if oy % cell_h != 0 {
                saw_subcell = true;
            }
        }
    }
    assert!(glide_frames >= 3, "expected multiple glide frames");
    assert!(
        saw_subcell,
        "expected sub-cell pixel origin during toast glide"
    );
    assert!(
        single_glide_cells > 0,
        "single-surface must convert cells while toast glides"
    );
    assert_eq!(
        multi_glide_cells, 0,
        "multi-surface toast glide should convert 0 cells across all {glide_frames} frames (single converted {single_glide_cells})"
    );

    // At rest after glide settles: pixel-for-pixel identical to single-surface.
    single.hosted.advance_clock(Duration::from_millis(250));
    multi.hosted.advance_clock(Duration::from_millis(250));
    single.step_frame();
    multi.step_frame();
    assert_eq!(
        single.pixels(),
        multi.pixels(),
        "settled toast pixel parity"
    );
}

// --- Non-backdrop Popover & merged modal_animation parity ---

#[derive(Debug)]
struct PortalReveal {
    progress: f32,
}

impl CellEffect for PortalReveal {
    fn apply(&self, _: &mut EffectCell, _: &EffectContext) {}
    fn uses_backdrop(&self) -> bool {
        true
    }
    fn apply_with_backdrop(
        &self,
        cell: &mut EffectCell,
        backdrop: &EffectCell,
        ctx: &EffectContext,
    ) {
        let half_w = f32::from(ctx.bounds.w.saturating_sub(1)) / 2.0;
        let half_h = f32::from(ctx.bounds.h.saturating_sub(1));
        let x = f32::from(ctx.x - ctx.bounds.x) - half_w;
        let y = f32::from(ctx.y - ctx.bounds.y) * 2.0 - half_h;
        let radius = half_w.hypot(half_h) * self.progress;
        if self.progress > 0.0 && x.hypot(y) <= radius {
            return;
        }
        *cell = backdrop.clone();
    }
}

struct PopoverAndModalApp;

#[derive(Default)]
struct PopoverAndModalState {
    popover_open: bool,
    modal_open: bool,
}

enum PopoverAndModalMsg {
    TogglePopover,
    ToggleModal,
    CloseModal,
}

impl Component for PopoverAndModalApp {
    type Message = PopoverAndModalMsg;
    type Properties = ();
    type State = PopoverAndModalState;

    fn create_state(&self, (): &()) -> PopoverAndModalState {
        PopoverAndModalState::default()
    }

    fn update(&mut self, msg: PopoverAndModalMsg, ctx: &mut Context<Self>) -> Update {
        match msg {
            PopoverAndModalMsg::TogglePopover => ctx.state.popover_open = !ctx.state.popover_open,
            PopoverAndModalMsg::ToggleModal => ctx.state.modal_open = !ctx.state.modal_open,
            PopoverAndModalMsg::CloseModal => ctx.state.modal_open = false,
        }
        Update::render()
    }

    fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
        match key.code {
            KeyCode::Char('p') => {
                ctx.link().send(PopoverAndModalMsg::TogglePopover);
                KeyUpdate::handled(Update::render())
            }
            KeyCode::Char('m') => {
                ctx.link().send(PopoverAndModalMsg::ToggleModal);
                KeyUpdate::handled(Update::render())
            }
            _ => KeyUpdate::unhandled(Update::none()),
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        let popup = Frame::new()
            .title("Inspector")
            .border(true)
            .style(Style::new().bg(Color::Rgb(24, 34, 48)).fg(Color::White))
            .width(Length::Px(32))
            .child(Text::new("Solid popover surface\nNo backdrop dim"));
        let base = VStack::new()
            .style(Style::new().bg(Color::Rgb(18, 24, 34)).fg(Color::White))
            .padding(1)
            .gap(1)
            .child(
                Popover::new()
                    .trigger(Button::new("Toggle popover"))
                    .content(popup)
                    .capture_focus(false)
                    .open(ctx.state.popover_open),
            )
            .child(Text::new("Live application content beneath.\n".repeat(16)));
        let mut root = ZStack::new().child(base);
        if ctx.state.modal_open {
            let animation = VisibilityAnimation::new()
                .enter(TransitionConfig {
                    duration: Duration::from_millis(400),
                    easing: Easing::EaseOutQuad,
                })
                .exit(TransitionConfig {
                    duration: Duration::from_millis(300),
                    easing: Easing::EaseInQuad,
                })
                .effect(|ctx| {
                    VisualEffect::Custom(Arc::new(PortalReveal {
                        progress: ctx.progress,
                    }))
                });
            let modal: Element = Modal::new()
                .title("Picker")
                .width(Length::Px(44))
                .animation(animation)
                .backdrop_style(Style::new().transform_bg(ColorTransform::dim(0.35)))
                .on_close(ctx.link().callback(|()| PopoverAndModalMsg::CloseModal))
                .child(Text::new("Modal with dim backdrop + PortalReveal"))
                .into();
            root = root.child(modal.key("picker"));
        }
        root.into()
    }
}

#[test]
fn solid_popover_splits_while_modal_animation_merges_with_pixel_parity() {
    let mut single = DrivenHost::new(PopoverAndModalApp, 100, 32, 1, true);
    let mut multi = DrivenHost::new(PopoverAndModalApp, 100, 32, 16, true);
    single.step_frame();
    multi.step_frame();

    // Open solid popover -> splits, fewer cells, pixel-identical.
    single.hosted.dispatch(key(KeyCode::Char('p')));
    multi.hosted.dispatch(key(KeyCode::Char('p')));
    let (_, s_pop) = single.step_frame().expect("single popover");
    let (m_cnt, m_pop) = multi.step_frame().expect("multi popover");
    assert_eq!(m_cnt, 2);
    assert!(
        m_pop < s_pop,
        "popover open: multi={m_pop} vs single={s_pop}"
    );
    assert_eq!(single.pixels(), multi.pixels(), "popover pixel parity");

    // Close popover -> 0 cells converted on multi-surface.
    single.hosted.dispatch(key(KeyCode::Char('p')));
    multi.hosted.dispatch(key(KeyCode::Char('p')));
    let (_, s_pop_close) = single.step_frame().expect("single popover close");
    let (m_cnt_closed, m_pop_close) = multi.step_frame().expect("multi popover close");
    assert_eq!(m_cnt_closed, 1);
    assert!(s_pop_close > 0);
    assert_eq!(m_pop_close, 0);
    assert_eq!(
        single.pixels(),
        multi.pixels(),
        "popover close pixel parity"
    );

    // Open modal_animation-style modal -> merges cleanly (1 surface), pixel-identical mid-flight and at rest.
    single.hosted.dispatch(key(KeyCode::Char('m')));
    multi.hosted.dispatch(key(KeyCode::Char('m')));
    single.step_frame();
    let (m_cnt_anim0, _) = multi.step_frame().expect("modal anim start");
    assert_eq!(m_cnt_anim0, 1, "dim backdrop + PortalReveal must merge");
    assert_eq!(single.pixels(), multi.pixels(), "modal anim start parity");

    single.hosted.advance_clock(Duration::from_millis(200));
    multi.hosted.advance_clock(Duration::from_millis(200));
    single.step_frame();
    let (m_cnt_mid, _) = multi.step_frame().expect("modal anim mid");
    assert_eq!(m_cnt_mid, 1, "PortalReveal mid-flight must merge");
    assert_eq!(single.pixels(), multi.pixels(), "modal anim mid parity");

    // Settle open: PortalReveal must stay merged (1 surface, no 1->2 flip conversion).
    for _ in 0..8 {
        single.hosted.advance_clock(Duration::from_millis(40));
        multi.hosted.advance_clock(Duration::from_millis(40));
        let s = single.step_frame();
        let m = multi.step_frame();
        if let (Some((_, sc)), Some((mcnt, mc))) = (s, m) {
            assert_eq!(mcnt, 1, "PortalReveal must stay merged when settled");
            assert_eq!(
                mc, sc,
                "PortalReveal settle must convert no extra cells from a 1->2 flip"
            );
        }
    }
    assert_eq!(single.pixels(), multi.pixels(), "modal anim settled parity");

    // Close: PortalReveal stays merged (no 2->1 flip conversion).
    single.hosted.dispatch(key(KeyCode::Esc));
    multi.hosted.dispatch(key(KeyCode::Esc));
    let (_, s_exit) = single.step_frame().expect("single exit start");
    let (m_cnt_exit, m_exit) = multi.step_frame().expect("multi exit start");
    assert_eq!(m_cnt_exit, 1, "PortalReveal exit must stay merged");
    assert_eq!(m_exit, s_exit, "PortalReveal exit must match single cells");
    assert_eq!(single.pixels(), multi.pixels(), "modal anim exit parity");
}

// --- Host-composited opacity fade + sub-cell slide ---

struct FadeSlideScenario;

#[derive(Default)]
struct FadeSlideState {
    open: bool,
}

enum FadeSlideMsg {
    Toggle,
    Close,
}

impl Component for FadeSlideScenario {
    type Message = FadeSlideMsg;
    type Properties = ();
    type State = FadeSlideState;

    fn create_state(&self, (): &()) -> FadeSlideState {
        FadeSlideState::default()
    }

    fn update(&mut self, msg: FadeSlideMsg, ctx: &mut Context<Self>) -> Update {
        match msg {
            FadeSlideMsg::Toggle => ctx.state.open = !ctx.state.open,
            FadeSlideMsg::Close => ctx.state.open = false,
        }
        Update::render()
    }

    fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
        if key.code == KeyCode::Char('m') && key.mods == KeyMods::NONE {
            ctx.link().send(FadeSlideMsg::Toggle);
            return KeyUpdate::handled(Update::render());
        }
        KeyUpdate::unhandled(Update::none())
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        let mut root = ZStack::new().child(
            VStack::new()
                .style(
                    Style::new()
                        .bg(Color::Rgb(18, 24, 34))
                        .fg(Color::Rgb(210, 220, 232)),
                )
                .padding(1)
                .gap(1)
                .child(Text::new("Workspace beneath fading + sliding modal"))
                .child(
                    Frame::new()
                        .title("Live content")
                        .border(true)
                        .padding(1)
                        .child(Text::new(
                            "Background code and status rows remain untouched.\n".repeat(16),
                        )),
                ),
        );
        if ctx.state.open {
            let anim = VisibilityAnimation::new()
                .enter(TransitionConfig {
                    duration: Duration::from_millis(200),
                    easing: Easing::Linear,
                })
                .exit(TransitionConfig {
                    duration: Duration::from_millis(200),
                    easing: Easing::Linear,
                })
                .slide(0.0, 0.5);
            let modal: Element = Modal::new()
                .title("Smooth Motion")
                .width(Length::Px(46))
                .padding(1)
                .frame_style(Style::new().bg(Color::Rgb(32, 46, 68)).fg(Color::White))
                .animation(anim)
                .on_close(ctx.link().callback(|()| FadeSlideMsg::Close))
                .child(Text::new(
                    "Slides by physical pixels and fades on the GPU\nwith zero cell conversions per frame.",
                ))
                .into();
            root = root.child(modal.key("smooth-motion-modal"));
        }
        root.into()
    }
}

struct MotionSummary {
    frames: usize,
    single_cells: usize,
    multi_cells: usize,
    saw_subcell: bool,
    saw_partial_opacity: bool,
    mid_pixels: Option<Vec<u8>>,
}

fn step_overlay_motion<C: Component<Properties = ()>>(
    single: &mut DrivenHost<C>,
    multi: &mut DrivenHost<C>,
    skip_first: bool,
    capture_frame: Option<usize>,
) -> MotionSummary {
    let cell_h = i32::try_from(multi.fonts.metrics().cell.height).expect("cell height");
    let mut summary = MotionSummary {
        frames: 0,
        single_cells: 0,
        multi_cells: 0,
        saw_subcell: false,
        saw_partial_opacity: false,
        mid_pixels: None,
    };
    let mut skipped = !skip_first;
    for _ in 0..8 {
        single.hosted.advance_clock(Duration::from_millis(24));
        multi.hosted.advance_clock(Duration::from_millis(24));
        let s = single.step_frame();
        let m = multi.step_frame();
        if let (Some((_, sc)), Some((ms, mc))) = (s, m)
            && ms == 2
        {
            let (_, oy, opacity) = multi.surface_motion(1).expect("overlay surface");
            summary.saw_subcell |= oy % cell_h != 0;
            summary.saw_partial_opacity |= opacity > 0.0 && opacity < 1.0;
            if skipped {
                summary.frames += 1;
                summary.single_cells += sc;
                summary.multi_cells += mc;
                if capture_frame == Some(summary.frames) {
                    summary.mid_pixels = Some(multi.pixels());
                }
            } else {
                skipped = true;
            }
        }
    }
    summary
}

#[test]
fn fading_and_sliding_modal_composites_on_gpu_with_zero_cells_converted() {
    let mut single = DrivenHost::new(FadeSlideScenario, 100, 32, 1, true);
    let mut multi = DrivenHost::new(FadeSlideScenario, 100, 32, 16, true);
    single.step_frame();
    multi.step_frame();
    let base_pixels = multi.pixels();

    single.hosted.dispatch(key(KeyCode::Char('m')));
    multi.hosted.dispatch(key(KeyCode::Char('m')));
    single.step_frame();
    multi.step_frame();

    let enter = step_overlay_motion(&mut single, &mut multi, true, Some(3));
    assert!(
        enter.saw_subcell,
        "expected sub-cell origin during slide-in"
    );
    assert!(
        enter.saw_partial_opacity,
        "expected partial opacity during fade-in"
    );
    assert!(enter.frames >= 3);
    assert!(enter.single_cells > 0);
    assert_eq!(
        enter.multi_cells, 0,
        "sub-cell slide + opacity fade should convert 0 cells/frame (single converted {})",
        enter.single_cells
    );

    // Settled open: 100% pixel parity with single-surface frame.
    single.hosted.advance_clock(Duration::from_millis(250));
    multi.hosted.advance_clock(Duration::from_millis(250));
    single.step_frame();
    let (ms, mc) = multi.step_frame().expect("settled open");
    assert_eq!(ms, 2);
    assert_eq!(mc, 0);
    let open_pixels = multi.pixels();
    assert_eq!(
        single.pixels(),
        open_pixels,
        "settled open modal pixel parity"
    );
    let mid = enter.mid_pixels.expect("captured mid-fade pixels");
    assert_ne!(
        mid, base_pixels,
        "mid-fade frame must show translucent modal"
    );
    assert_ne!(
        mid, open_pixels,
        "mid-fade frame must differ from opaque modal"
    );

    // Close modal: fades + slides out with 0 cells converted on every frame.
    single.hosted.dispatch(key(KeyCode::Esc));
    multi.hosted.dispatch(key(KeyCode::Esc));
    single.step_frame();
    multi.step_frame();

    let exit = step_overlay_motion(&mut single, &mut multi, false, None);
    assert!(exit.frames >= 3);
    assert!(exit.single_cells > 0);
    assert_eq!(
        exit.multi_cells, 0,
        "exit fade + slide should convert 0 cells/frame (single converted {})",
        exit.single_cells
    );

    // Settled closed: exact base pixels restored.
    single.hosted.advance_clock(Duration::from_millis(250));
    multi.hosted.advance_clock(Duration::from_millis(250));
    single.step_frame();
    multi.step_frame();
    assert_eq!(
        single.pixels(),
        multi.pixels(),
        "settled closed pixel parity"
    );
    assert_eq!(multi.pixels(), base_pixels);
}

// --- Compositable backdrop ColorTransform (dim & tint) ---

struct ModalBackdropScenario {
    backdrop: Style,
    animated: bool,
}

#[derive(Default)]
struct ModalBackdropState {
    open: bool,
}

enum ModalBackdropMsg {
    Toggle,
}

impl Component for ModalBackdropScenario {
    type Message = ModalBackdropMsg;
    type Properties = ();
    type State = ModalBackdropState;

    fn create_state(&self, (): &()) -> ModalBackdropState {
        ModalBackdropState::default()
    }

    fn update(&mut self, _: ModalBackdropMsg, ctx: &mut Context<Self>) -> Update {
        ctx.state.open = !ctx.state.open;
        Update::render()
    }

    fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
        if key.code == KeyCode::Char('m') && key.mods == KeyMods::NONE {
            ctx.link().send(ModalBackdropMsg::Toggle);
            return KeyUpdate::handled(Update::render());
        }
        KeyUpdate::unhandled(Update::none())
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        let mut root = ZStack::new().child(
            VStack::new()
                .style(
                    Style::new()
                        .bg(Color::Rgb(18, 24, 34))
                        .fg(Color::Rgb(220, 224, 230)),
                )
                .padding(2)
                .gap(1)
                .child(Text::new("Custom modal animation"))
                .child(Text::new(
                    "The portal reveals the live content beneath the dialog.",
                ))
                .child(
                    Button::new("Open picker")
                        .on_click(ctx.link().callback(|_| ModalBackdropMsg::Toggle))
                        .automation_id("open"),
                )
                .child(
                    Text::new("Live application content beneath the picker.\n".repeat(12))
                        .style(Style::new().fg(Color::Rgb(100, 125, 150))),
                ),
        );
        if ctx.state.open {
            let mut modal = Modal::new()
                .title("Picker")
                .width(Length::Px(44))
                .backdrop_style(self.backdrop)
                .on_close(ctx.link().callback(|()| ModalBackdropMsg::Toggle))
                .child(
                    VStack::new()
                        .height(Length::Auto)
                        .gap(1)
                        .child(Text::new("Any VisualEffect can use lifecycle progress."))
                        .child(
                            Button::new("Close")
                                .on_click(ctx.link().callback(|_| ModalBackdropMsg::Toggle))
                                .automation_id("close"),
                        ),
                );
            if self.animated {
                modal = modal.animation(
                    VisibilityAnimation::new()
                        .enter(TransitionConfig {
                            duration: Duration::from_millis(400),
                            easing: Easing::EaseOutQuad,
                        })
                        .exit(TransitionConfig {
                            duration: Duration::from_millis(300),
                            easing: Easing::EaseInQuad,
                        }),
                );
            }
            let element: Element = modal.into();
            root = root.child(element.key("picker"));
        }
        root.into()
    }
}

fn assert_pixels_match_outside(
    single: &[u8],
    multi: &[u8],
    size: PixelSize,
    exclude: tui_lipan_desktop_text::PixelRect,
    label: &str,
) {
    assert_eq!(single.len(), multi.len(), "{label}: buffer length");
    let width = usize::try_from(size.width).expect("width");
    let height = usize::try_from(size.height).expect("height");
    let ex_l = exclude.origin.x;
    let ex_t = exclude.origin.y;
    let ex_r = ex_l.saturating_add_unsigned(exclude.size.width);
    let ex_b = ex_t.saturating_add_unsigned(exclude.size.height);
    for y in 0..height {
        let py = i32::try_from(y).expect("py");
        for x in 0..width {
            let px = i32::try_from(x).expect("px");
            if px >= ex_l && px < ex_r && py >= ex_t && py < ex_b {
                continue;
            }
            let off = (y * width + x) * 4;
            assert_eq!(
                &single[off..off + 4],
                &multi[off..off + 4],
                "{label}: backdrop pixel mismatch at ({x}, {y})"
            );
        }
    }
}

fn step_backdrop_phase(
    single: &mut DrivenHost<ModalBackdropScenario>,
    multi: &mut DrivenHost<ModalBackdropScenario>,
    step_ms: u64,
    skip_first: bool,
    label: &str,
) -> (usize, usize, usize) {
    let mut frames = 0usize;
    let mut single_cells = 0usize;
    let mut multi_cells = 0usize;
    let mut skipped = !skip_first;
    for step in 1..=10 {
        single.hosted.advance_clock(Duration::from_millis(step_ms));
        multi.hosted.advance_clock(Duration::from_millis(step_ms));
        let s = single.step_frame();
        let m = multi.step_frame();
        if let (Some((_, sc)), Some((ms, mc))) = (s, m)
            && ms == 2
        {
            let clip = multi.surface_clip(1).expect("modal clip");
            assert_pixels_match_outside(
                &single.pixels(),
                &multi.pixels(),
                multi.size,
                clip,
                &format!("{label} frame {step}"),
            );
            if skipped {
                frames += 1;
                single_cells += sc;
                multi_cells += mc;
            } else {
                skipped = true;
            }
        }
    }
    (frames, single_cells, multi_cells)
}

#[test]
fn dim_by_backdrop_splits_and_dims_text_beneath_like_one_surface() {
    let scenario = || ModalBackdropScenario {
        backdrop: Style::new().dim_by(0.35),
        animated: false,
    };
    let mut single = DrivenHost::new(scenario(), 100, 32, 1, true);
    let mut multi = DrivenHost::new(scenario(), 100, 32, 16, true);
    single.step_frame();
    multi.step_frame();
    let closed = multi.pixels();

    single.hosted.dispatch(key(KeyCode::Char('m')));
    multi.hosted.dispatch(key(KeyCode::Char('m')));
    single.step_frame();
    let (surfaces, _) = multi.step_frame().expect("open");
    assert_eq!(surfaces, 2, "a dim_by backdrop composites on the host");
    assert_eq!(
        single.pixels(),
        multi.pixels(),
        "text beneath is dimmed as the one-surface merge dims it"
    );
    assert_ne!(multi.pixels(), closed);
}

#[test]
fn backdrop_dim_animates_with_pixel_parity_and_zero_motion_cells() {
    let mut single = DrivenHost::new(
        ModalBackdropScenario {
            backdrop: Style::new().transform_bg(ColorTransform::dim(0.35)),
            animated: true,
        },
        100,
        32,
        1,
        true,
    );
    let mut multi = DrivenHost::new(
        ModalBackdropScenario {
            backdrop: Style::new().transform_bg(ColorTransform::dim(0.35)),
            animated: true,
        },
        100,
        32,
        16,
        true,
    );
    single.step_frame();
    multi.step_frame();
    assert_eq!(single.pixels(), multi.pixels(), "initial base parity");

    single.hosted.dispatch(key(KeyCode::Char('m')));
    multi.hosted.dispatch(key(KeyCode::Char('m')));
    single.step_frame();
    multi.step_frame();

    let (enter_frames, enter_single, enter_multi) =
        step_backdrop_phase(&mut single, &mut multi, 36, true, "enter");
    assert!(enter_frames >= 5);
    assert!(enter_single > 0);
    assert_eq!(
        enter_multi, 0,
        "dim backdrop enter should convert 0 cells/frame after spawn (single={enter_single})"
    );

    single.hosted.advance_clock(Duration::from_millis(400));
    multi.hosted.advance_clock(Duration::from_millis(400));
    single.step_frame();
    let (ms, mc) = multi.step_frame().expect("settled open");
    assert_eq!(ms, 2);
    assert_eq!(mc, 0);
    assert_eq!(single.pixels(), multi.pixels(), "settled dim open parity");

    single.hosted.dispatch(key(KeyCode::Esc));
    multi.hosted.dispatch(key(KeyCode::Esc));
    single.step_frame();
    multi.step_frame();

    let (exit_frames, exit_single, exit_multi) =
        step_backdrop_phase(&mut single, &mut multi, 28, false, "exit");
    assert!(exit_frames >= 5);
    assert!(exit_single > 0);
    assert_eq!(
        exit_multi, 0,
        "dim backdrop exit should convert 0 cells/frame (single={exit_single})"
    );

    single.hosted.advance_clock(Duration::from_millis(300));
    multi.hosted.advance_clock(Duration::from_millis(300));
    single.step_frame();
    multi.step_frame();
    assert_eq!(single.pixels(), multi.pixels(), "settled dim closed parity");
}

#[test]
fn backdrop_tint_composites_with_full_frame_pixel_parity() {
    let mut single = DrivenHost::new(
        ModalBackdropScenario {
            backdrop: Style::new().transform_bg(ColorTransform::tint(Color::Rgb(14, 28, 72), 0.45)),
            animated: false,
        },
        100,
        32,
        1,
        true,
    );
    let mut multi = DrivenHost::new(
        ModalBackdropScenario {
            backdrop: Style::new().transform_bg(ColorTransform::tint(Color::Rgb(14, 28, 72), 0.45)),
            animated: false,
        },
        100,
        32,
        16,
        true,
    );
    single.step_frame();
    multi.step_frame();

    single.hosted.dispatch(key(KeyCode::Char('m')));
    multi.hosted.dispatch(key(KeyCode::Char('m')));
    let (_, s_open) = single.step_frame().expect("single tint open");
    let (m_surfaces, m_open) = multi.step_frame().expect("multi tint open");
    assert_eq!(m_surfaces, 2);
    assert!(m_open < s_open, "tint open: multi={m_open} single={s_open}");
    assert_eq!(
        single.pixels(),
        multi.pixels(),
        "tint backdrop full-frame pixel parity"
    );

    single.hosted.dispatch(key(KeyCode::Esc));
    multi.hosted.dispatch(key(KeyCode::Esc));
    let (_, s_close) = single.step_frame().expect("single tint close");
    let (m_closed, m_close) = multi.step_frame().expect("multi tint close");
    assert_eq!(m_closed, 1);
    assert!(
        m_close < s_close,
        "tint close should convert only focus-changed row: multi={m_close} single={s_close}"
    );
    assert_eq!(
        single.pixels(),
        multi.pixels(),
        "tint backdrop close full-frame pixel parity"
    );
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[usize::from(b0 >> 2)] as char);
        out.push(TABLE[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))] as char);
        out.push(if chunk.len() > 1 {
            TABLE[usize::from(((b1 & 0x0f) << 2) | (b2 >> 6))] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[usize::from(b2 & 0x3f)] as char
        } else {
            '='
        });
    }
    out
}

struct KittyBackdropScenario {
    backdrop: ColorTransform,
    with_scope_effect: bool,
}

struct KittyBackdropState {
    open: bool,
    snapshot: TerminalRenderSnapshot,
}

enum KittyBackdropMsg {
    Toggle,
    Close,
}

impl Component for KittyBackdropScenario {
    type Message = KittyBackdropMsg;
    type Properties = ();
    type State = KittyBackdropState;

    fn create_state(&self, (): &()) -> KittyBackdropState {
        let mut screen = TerminalScreen::new(20, 60, 100);
        screen.set_cell_size(tui_lipan::TerminalCellSize::new(9, 18));
        // Emit a 32x16 RGBA Kitty graphic with varied RGB colors across cells (0,0)..(24,8).
        let (w, h) = (32u8, 16u8);
        let mut rgba = Vec::with_capacity(usize::from(w) * usize::from(h) * 4);
        for y in 0..h {
            for x in 0..w {
                rgba.push(x * 7 + 20);
                rgba.push(y * 14 + 24);
                rgba.push(220 - x * 5);
                rgba.push(255);
            }
        }
        let payload = encode_base64(&rgba);
        let esc =
            format!("\x1b[H\x1b_Ga=T,f=32,s={w},v={h},t=d,i=1,p=1,c=24,r=8,q=2;{payload}\x1b\\");
        screen.process_bytes(esc.as_bytes());
        let snapshot = screen.render_snapshot();
        KittyBackdropState {
            open: false,
            snapshot,
        }
    }

    fn update(&mut self, msg: KittyBackdropMsg, ctx: &mut Context<Self>) -> Update {
        match msg {
            KittyBackdropMsg::Toggle => ctx.state.open = !ctx.state.open,
            KittyBackdropMsg::Close => ctx.state.open = false,
        }
        Update::render()
    }

    fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
        if key.code == KeyCode::Char('m') && key.mods == KeyMods::NONE {
            ctx.link().send(KittyBackdropMsg::Toggle);
            return KeyUpdate::handled(Update::render());
        }
        KeyUpdate::unhandled(Update::none())
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        let term: Element = Terminal::new()
            .snapshot(ctx.state.snapshot.clone())
            .focusable(false)
            .cursor_blinking(false)
            .width(Length::Flex(1))
            .height(Length::Flex(1))
            .into();
        let body: Element = if self.with_scope_effect {
            EffectScope::new()
                .child(term)
                .effect(VisualEffect::Monochrome { strength: 1.0 })
                .into()
        } else {
            term
        };
        let mut root = ZStack::new().child(
            Frame::new()
                .title("Kitty Pane")
                .border(true)
                .style(
                    Style::new()
                        .bg(Color::Rgb(16, 22, 32))
                        .fg(Color::Rgb(215, 222, 232)),
                )
                .child(body),
        );
        if ctx.state.open {
            let modal: Element = Modal::new()
                .title("Split Backdrop")
                .width(Length::Px(28))
                .padding(1)
                .frame_style(Style::new().bg(Color::Rgb(34, 48, 70)).fg(Color::White))
                .backdrop_style(Style::new().transform_bg(self.backdrop))
                .on_close(ctx.link().callback(|()| KittyBackdropMsg::Close))
                .child(Text::new("Dims Kitty image below."))
                .into();
            root = root.child(modal.key("kitty-backdrop-modal"));
        }
        root.into()
    }
}

#[test]
fn split_backdrop_dims_and_tints_kitty_image_with_recolor_composition_parity() {
    let cases = [
        ("dim_plain", ColorTransform::dim(0.35), false),
        (
            "tint_plain",
            ColorTransform::tint(Color::Rgb(20, 40, 96), 0.45),
            false,
        ),
        ("dim_over_monochrome", ColorTransform::dim(0.35), true),
        (
            "tint_over_monochrome",
            ColorTransform::tint(Color::Rgb(20, 40, 96), 0.45),
            true,
        ),
    ];
    for (label, backdrop, with_scope_effect) in cases {
        let mut single = DrivenHost::new(
            KittyBackdropScenario {
                backdrop,
                with_scope_effect,
            },
            64,
            22,
            1,
            true,
        );
        let mut multi = DrivenHost::new(
            KittyBackdropScenario {
                backdrop,
                with_scope_effect,
            },
            64,
            22,
            16,
            true,
        );
        single.step_frame();
        multi.step_frame();
        let before_pixels = multi.pixels();

        single.hosted.dispatch(key(KeyCode::Char('m')));
        multi.hosted.dispatch(key(KeyCode::Char('m')));
        single.step_frame().expect("single open");
        let (m_surfaces, _) = multi.step_frame().expect("multi open");
        assert_eq!(m_surfaces, 2, "{label}: modal must split onto surface 1");
        let after_pixels = multi.pixels();
        assert_ne!(
            before_pixels, after_pixels,
            "{label}: split backdrop must visibly transform pixels"
        );
        assert_eq!(
            single.pixels(),
            after_pixels,
            "{label}: split backdrop over Kitty image must match single-surface pixels exactly"
        );
    }
}

// --- Pixel scrolling scenario ---

#[derive(Clone, Copy, Debug)]
enum PixelScrollKind {
    ScrollView,
    List,
    DocumentView,
    TextArea,
}

struct PixelScrollScenario {
    kind: PixelScrollKind,
}

impl Component for PixelScrollScenario {
    type Message = ();
    type Properties = ();
    type State = ();

    fn create_state(&self, (): &()) {}

    fn update(&mut self, (): (), _ctx: &mut Context<Self>) -> Update {
        Update::none()
    }

    fn view(&self, _ctx: &Context<Self>) -> Element {
        let content: Element = match self.kind {
            PixelScrollKind::ScrollView => ScrollView::new()
                .border(true)
                .children((0..40).map(|i| {
                    Text::new(format!(
                        "ScrollView row {i:02} — smooth trackpad pixel motion"
                    ))
                    .into()
                }))
                .into(),
            PixelScrollKind::List => List::new()
                .border(true)
                .items((0..40).map(|i| ListItem::new(format!("List entry {i:02} — smooth scroll"))))
                .into(),
            PixelScrollKind::DocumentView => {
                let text = (0..40)
                    .map(|i| {
                        format!(
                            "Document line {i:02}: alpha beta gamma delta epsilon zeta eta theta"
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                DocumentView::new(text)
                    .border(true)
                    .line_numbers(true)
                    .wrap(false)
                    .h_scrollbar(true)
                    .into()
            }
            PixelScrollKind::TextArea => {
                let text = (0..40)
                    .map(|i| {
                        format!(
                            "Editor line {i:02}: fn tick() {{ smooth_scroll({i}); }} // pixel scroll"
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                TextArea::new(text)
                    .border(true)
                    .line_numbers(true)
                    .wrap(false)
                    .h_scrollbar(true)
                    .into()
            }
        };
        VStack::new()
            .style(
                Style::new()
                    .bg(Color::Rgb(18, 24, 34))
                    .fg(Color::Rgb(220, 224, 230)),
            )
            .child(Text::new(format!("Header — {:?}", self.kind)))
            .child(content)
            .into()
    }
}

fn pixel_scroll(col: u16, row: u16, x: f64, y: f64) -> HostEvent {
    HostEvent::Scroll(HostScroll::new(ScrollDelta::Pixels { x, y }, col, row))
}

#[test]
fn pixel_scroll_moves_clipped_surface_by_pixels_with_zero_motion_cells_and_settles() {
    for kind in [
        PixelScrollKind::ScrollView,
        PixelScrollKind::List,
        PixelScrollKind::DocumentView,
        PixelScrollKind::TextArea,
    ] {
        let mut single = DrivenHost::new(PixelScrollScenario { kind }, 64, 16, 1, true);
        let mut multi = DrivenHost::new(PixelScrollScenario { kind }, 64, 16, 16, true);
        let cell_h_u32 = multi.fonts.metrics().cell.height;
        let cell_h = f64::from(cell_h_u32);
        let quarter = (cell_h_u32 / 4).max(1);
        let step_px = f64::from(quarter);
        let step_delta = i32::try_from(quarter).expect("step fits in i32");

        single.step_frame();
        multi.step_frame();
        let initial_px = multi.pixels();
        assert_eq!(single.pixels(), initial_px, "{kind:?}: initial parity");

        // Sub-cell step 1: promotes scroll surface and shifts origin by -step_px inside clip.
        multi.hosted.dispatch(pixel_scroll(12, 6, 0.0, -step_px));
        let (surfaces_1, _) = multi.step_frame().expect("step 1");
        assert_eq!(surfaces_1, 2, "{kind:?}: scroll view promotes to surface");
        let clip = multi.surface_clip(1).expect("scroll clip");
        let (_, oy_1, _) = multi.surface_motion(1).expect("motion 1");
        assert_eq!(oy_1, clip.origin.y - step_delta, "{kind:?}: step 1 origin");
        let mid_px_1 = multi.pixels();
        assert_ne!(
            mid_px_1, initial_px,
            "{kind:?}: sub-cell pixel scroll must visibly shift pixels"
        );
        assert_pixels_match_outside(
            &initial_px,
            &mid_px_1,
            multi.size,
            clip,
            &format!("{kind:?} chrome outside clip"),
        );

        // Sub-cell steps 2 & 3 (crossing half a cell): 0 cells converted on the host.
        for step in 2..=3 {
            multi.hosted.dispatch(pixel_scroll(12, 6, 0.0, -step_px));
            let (surfaces, converted) = multi.step_frame().expect("sub-cell step");
            assert_eq!(surfaces, 2, "{kind:?}: stays promoted at step {step}");
            assert_eq!(
                converted, 0,
                "{kind:?}: sub-cell step {step} must convert 0 cells"
            );
            let (_, oy, _) = multi.surface_motion(1).expect("motion");
            assert_eq!(oy, clip.origin.y - step_delta * step);
        }

        // Pause for settle: every animation frame converts 0 cells while easing toward -cell_h.
        multi.hosted.advance_clock(Duration::from_millis(95));
        let _ = multi.step_frame();
        let mut settle_frames = 0usize;
        let mut settle_converted = 0usize;
        for _ in 0..12 {
            multi.hosted.advance_clock(Duration::from_millis(20));
            if let Some((surfaces, converted)) = multi.step_frame() {
                if surfaces == 2 {
                    settle_frames += 1;
                    settle_converted += converted;
                } else {
                    break;
                }
            }
        }
        assert!(
            settle_frames >= 2,
            "{kind:?}: expected ease-out settle frames"
        );
        assert_eq!(
            settle_converted, 0,
            "{kind:?}: settle motion must convert 0 cells/frame"
        );

        // After settling, multi-surface returns to 1 surface and matches a 1-row cell scroll.
        multi.hosted.advance_clock(Duration::from_millis(200));
        let _ = multi.step_frame();
        assert_eq!(
            multi.hosted.advance().expect("idle"),
            Wait::Idle,
            "{kind:?}: must return to Wait::Idle after settle"
        );
        assert_eq!(
            multi.scene.scene().expect("scene").surfaces.len(),
            1,
            "{kind:?}: scroll surface drops at rest"
        );

        single.hosted.dispatch(pixel_scroll(12, 6, 0.0, -cell_h));
        single.step_frame();
        assert_eq!(
            single.pixels(),
            multi.pixels(),
            "{kind:?}: settled pixel scroll must match single-surface 1-row scroll pixel for pixel"
        );
    }
}

// --- Animated terminal panes scenario ---

struct AnimatedPanesScenario {
    left_screen: std::rc::Rc<std::cell::RefCell<tui_lipan::TerminalScreen>>,
    right_screen: std::rc::Rc<std::cell::RefCell<tui_lipan::TerminalScreen>>,
    left_resizes: std::rc::Rc<std::cell::RefCell<Vec<tui_lipan::TerminalViewport>>>,
    right_resizes: std::rc::Rc<std::cell::RefCell<Vec<tui_lipan::TerminalViewport>>>,
}

#[derive(Default)]
struct AnimatedPanesState {
    swapped: bool,
    wide_right: bool,
}

enum AnimatedPanesMsg {
    Swap,
    ToggleRatio,
}

impl Component for AnimatedPanesScenario {
    type Message = AnimatedPanesMsg;
    type Properties = ();
    type State = AnimatedPanesState;

    fn create_state(&self, (): &()) -> AnimatedPanesState {
        AnimatedPanesState::default()
    }

    fn update(&mut self, msg: AnimatedPanesMsg, ctx: &mut Context<Self>) -> Update {
        match msg {
            AnimatedPanesMsg::Swap => ctx.state.swapped = !ctx.state.swapped,
            AnimatedPanesMsg::ToggleRatio => ctx.state.wide_right = !ctx.state.wide_right,
        }
        Update::render()
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        let (w_first, w_second) = if ctx.state.wide_right {
            (28, 52)
        } else {
            (40, 40)
        };
        let (first, second) = if ctx.state.swapped {
            (
                build_animated_pane(
                    ctx,
                    "pane-b",
                    "Pane B — build",
                    Color::Rgb(20, 26, 40),
                    &self.right_screen,
                    &self.right_resizes,
                    w_first,
                ),
                build_animated_pane(
                    ctx,
                    "pane-a",
                    "Pane A — shell",
                    Color::Rgb(16, 22, 32),
                    &self.left_screen,
                    &self.left_resizes,
                    w_second,
                ),
            )
        } else {
            (
                build_animated_pane(
                    ctx,
                    "pane-a",
                    "Pane A — shell",
                    Color::Rgb(16, 22, 32),
                    &self.left_screen,
                    &self.left_resizes,
                    w_first,
                ),
                build_animated_pane(
                    ctx,
                    "pane-b",
                    "Pane B — build",
                    Color::Rgb(20, 26, 40),
                    &self.right_screen,
                    &self.right_resizes,
                    w_second,
                ),
            )
        };

        VStack::new()
            .style(
                Style::new()
                    .bg(Color::Rgb(10, 14, 20))
                    .fg(Color::Rgb(220, 224, 230)),
            )
            .child(Text::new("Animated Panes | [s] swap | [r] resize split"))
            .child(HStack::new().child(first).child(second))
            .into()
    }
}

fn build_animated_pane(
    ctx: &Context<AnimatedPanesScenario>,
    key: &'static str,
    title: &'static str,
    bg: Color,
    screen: &std::rc::Rc<std::cell::RefCell<tui_lipan::TerminalScreen>>,
    log: &PaneResizeLog,
    width: u16,
) -> Element {
    let link = ctx.link().clone();
    let log = std::rc::Rc::clone(log);
    let screen_cb = std::rc::Rc::clone(screen);
    Animated::new(
        Frame::new()
            .title(title)
            .border(true)
            .width(Length::Px(width))
            .style(Style::new().bg(bg))
            .child(
                Terminal::new()
                    .screen(tui_lipan::TerminalScreenHandle::new(std::rc::Rc::clone(
                        screen,
                    )))
                    .cursor_blinking(false)
                    .on_key(KeyHandler::new(move |ev: KeyEvent| match ev.code {
                        KeyCode::Char('s') => {
                            link.send(AnimatedPanesMsg::Swap);
                            true
                        }
                        KeyCode::Char('r') => {
                            link.send(AnimatedPanesMsg::ToggleRatio);
                            true
                        }
                        _ => false,
                    }))
                    .on_resize(Callback::new(move |vp: tui_lipan::TerminalViewport| {
                        screen_cb.borrow_mut().resize(vp.rows, vp.cols);
                        log.borrow_mut().push(vp);
                    })),
            ),
    )
    .position_transition(true)
    .size_transition(true)
    .transition(TransitionConfig {
        duration: Duration::from_millis(240),
        easing: Easing::EaseOutQuad,
    })
    .key(key)
}

type PaneResizeLog = std::rc::Rc<std::cell::RefCell<Vec<tui_lipan::TerminalViewport>>>;

fn make_panes_scenario() -> (AnimatedPanesScenario, PaneResizeLog, PaneResizeLog) {
    let left_screen = std::rc::Rc::new(std::cell::RefCell::new(tui_lipan::TerminalScreen::new(
        19, 38, 100,
    )));
    left_screen
        .borrow_mut()
        .process_bytes(b"\x1b[1;36mPane A\x1b[0m $ git status\r\n M surfaces.rs\r\n$ ");
    let right_screen = std::rc::Rc::new(std::cell::RefCell::new(tui_lipan::TerminalScreen::new(
        19, 38, 100,
    )));
    right_screen
        .borrow_mut()
        .process_bytes(b"\x1b[1;32mPane B\x1b[0m $ cargo test\r\n ok: 59 passed\r\n$ ");
    let left_resizes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let right_resizes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let scenario = AnimatedPanesScenario {
        left_screen,
        right_screen,
        left_resizes: std::rc::Rc::clone(&left_resizes),
        right_resizes: std::rc::Rc::clone(&right_resizes),
    };
    (scenario, left_resizes, right_resizes)
}

fn settle_panes(
    single: &mut DrivenHost<AnimatedPanesScenario>,
    multi: &mut DrivenHost<AnimatedPanesScenario>,
    label: &str,
) {
    for _ in 0..5 {
        single.hosted.advance_clock(Duration::from_millis(40));
        multi.hosted.advance_clock(Duration::from_millis(40));
        single.step_frame();
        multi.step_frame();
    }
    assert_eq!(multi.hosted.advance().expect("idle"), Wait::Idle, "{label}");
    assert_eq!(multi.scene.scene().expect("scene").surfaces.len(), 1);
    assert_eq!(single.pixels(), multi.pixels(), "{label}");
}

#[test]
fn animated_panes_move_and_resize_on_surfaces_with_zero_motion_cells_and_deferred_pty_resize() {
    let (single_app, _, _) = make_panes_scenario();
    let (multi_app, left_resizes, right_resizes) = make_panes_scenario();
    let mut single = DrivenHost::new(single_app, 80, 22, 1, true);
    let mut multi = DrivenHost::new(multi_app, 80, 22, 16, true);
    single.hosted.set_waker(Arc::new(|| {}));
    multi.hosted.set_waker(Arc::new(|| {}));

    single.step_frame();
    multi.step_frame();
    assert_eq!(single.pixels(), multi.pixels(), "initial panes parity");
    left_resizes.borrow_mut().clear();
    right_resizes.borrow_mut().clear();

    // 1. Swap panes (pure move): 3 surfaces, 0 cells/frame, sub-cell origin, 0 PTY resizes.
    single.hosted.dispatch(key(KeyCode::Char('s')));
    multi.hosted.dispatch(key(KeyCode::Char('s')));
    single.step_frame();
    assert_eq!(multi.step_frame().expect("swap start").0, 3);

    let cell_w = i32::try_from(multi.fonts.metrics().cell.width).expect("cell width");
    let (mut swap_frames, mut swap_cells, mut saw_subcell) = (0usize, 0usize, false);
    for _ in 0..8 {
        single.hosted.advance_clock(Duration::from_millis(24));
        multi.hosted.advance_clock(Duration::from_millis(24));
        single.step_frame();
        if let Some((surfaces, converted)) = multi.step_frame()
            && surfaces == 3
        {
            swap_frames += 1;
            swap_cells += converted;
            saw_subcell |= multi.surface_motion(1).expect("pane 1").0 % cell_w != 0;
            assert!(left_resizes.borrow().is_empty() && right_resizes.borrow().is_empty());
        }
    }
    assert!(swap_frames >= 5 && swap_cells == 0 && saw_subcell);
    settle_panes(&mut single, &mut multi, "settled swap parity");

    // 2. Resize split (40/40 -> 28/52): 0 cells/frame, flush clips, PTY resized once at settle.
    single.hosted.dispatch(key(KeyCode::Char('r')));
    multi.hosted.dispatch(key(KeyCode::Char('r')));
    single.step_frame();
    // Surface 0 is the base, followed by each pane's body and right border.
    assert_eq!(multi.step_frame().expect("resize start").0, 5);

    let (mut resize_frames, mut resize_cells) = (0usize, 0usize);
    for _ in 0..8 {
        single.hosted.advance_clock(Duration::from_millis(24));
        multi.hosted.advance_clock(Duration::from_millis(24));
        single.step_frame();
        if let Some((surfaces, converted)) = multi.step_frame()
            && surfaces == 5
        {
            resize_frames += 1;
            resize_cells += converted;
            for index in 1..4 {
                let clip = multi.surface_clip(index).expect("pane surface clip");
                let next = multi
                    .surface_clip(index + 1)
                    .expect("next pane surface clip");
                assert_eq!(
                    clip.origin.x.saturating_add_unsigned(clip.size.width),
                    next.origin.x
                );
            }
            assert!(left_resizes.borrow().is_empty() && right_resizes.borrow().is_empty());
        }
    }
    assert!(resize_frames >= 5 && resize_cells == 0);
    settle_panes(&mut single, &mut multi, "settled resize parity");
    assert_eq!(
        left_resizes.borrow().as_slice(),
        &[tui_lipan::TerminalViewport { cols: 50, rows: 19 }]
    );
    assert_eq!(
        right_resizes.borrow().as_slice(),
        &[tui_lipan::TerminalViewport { cols: 26, rows: 19 }]
    );
}

struct TerminalPixelScrollApp {
    screen: std::rc::Rc<std::cell::RefCell<TerminalScreen>>,
}

#[derive(Clone, Debug)]
enum TerminalPixelScrollMsg {
    ScrollTo(usize),
}

impl Component for TerminalPixelScrollApp {
    type Message = TerminalPixelScrollMsg;
    type State = ();
    type Properties = ();

    fn create_state(&self, _props: &()) {}

    fn update(&mut self, msg: Self::Message, _ctx: &mut Context<Self>) -> Update {
        match msg {
            TerminalPixelScrollMsg::ScrollTo(offset) => {
                self.screen.borrow_mut().set_scrollback(offset);
                Update::paint()
            }
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        let handle = tui_lipan::TerminalScreenHandle::new(std::rc::Rc::clone(&self.screen));
        VStack::new()
            .child(Text::new("Terminal pixel-scroll header"))
            .child(
                Terminal::new()
                    .screen(handle)
                    .border(true)
                    .scrollbar(true)
                    .cursor_blinking(false)
                    .on_scroll_to(ctx.link().callback(TerminalPixelScrollMsg::ScrollTo))
                    .width(Length::Flex(1))
                    .height(Length::Flex(1)),
            )
            .into()
    }
}

#[test]
fn terminal_pane_pixel_scrolls_with_zero_motion_cells_live_output_and_pixel_parity() {
    let make_screen = || {
        let mut screen = TerminalScreen::new(10, 46, 200);
        for i in 0..40 {
            let line = format!("term-scroll-{i:03}: quick brown fox jumps over lazy dog\r\n");
            screen.process_bytes(line.as_bytes());
        }
        std::rc::Rc::new(std::cell::RefCell::new(screen))
    };

    let screen_single = make_screen();
    let screen_multi = make_screen();
    let mut single = DrivenHost::new(
        TerminalPixelScrollApp {
            screen: std::rc::Rc::clone(&screen_single),
        },
        50,
        14,
        1,
        true,
    );
    let mut multi = DrivenHost::new(
        TerminalPixelScrollApp {
            screen: std::rc::Rc::clone(&screen_multi),
        },
        50,
        14,
        16,
        true,
    );
    single.step_frame();
    multi.step_frame();
    let cell_h_u32 = multi.fonts.metrics().cell.height;
    let cell_h = i32::try_from(cell_h_u32).expect("cell height");

    // Step 1: +5 px scrolls up into terminal scrollback and splits a clipped scroll surface.
    multi.hosted.dispatch(pixel_scroll(10, 5, 0.0, 5.0));
    let (surfaces, _) = multi.step_frame().expect("first terminal pixel scroll");
    assert_eq!(surfaces, 2);
    let clip = multi.surface_clip(1).expect("scroll surface clip");
    assert_eq!(
        multi.surface_motion(1).expect("origin").1,
        clip.origin.y - cell_h + 5
    );

    // Step 2: +6 px more -> 0 cells converted while shifting by pixels.
    multi.hosted.dispatch(pixel_scroll(10, 5, 0.0, 6.0));
    let (surfaces, converted) = multi.step_frame().expect("sub-row terminal pixel scroll");
    assert_eq!(surfaces, 2);
    assert_eq!(
        converted, 0,
        "sub-row terminal pixel scroll must convert 0 cells"
    );
    assert_eq!(
        multi.surface_motion(1).expect("origin").1,
        clip.origin.y - cell_h + 11
    );

    // Live output arrives on both terminals while multi is mid-pixel-scroll.
    screen_single
        .borrow_mut()
        .process_bytes(b"live-line-while-scrolled\r\n");
    screen_multi
        .borrow_mut()
        .process_bytes(b"live-line-while-scrolled\r\n");
    single.step_frame();
    if let Some((surfaces, _)) = multi.step_frame() {
        assert_eq!(surfaces, 2, "live output keeps active scroll surface alive");
    }

    // Settle multi onto the 1-row boundary (11 px > half of cell_h -> advances 1 row).
    multi.hosted.advance_clock(Duration::from_millis(95));
    multi.step_frame();
    let (mut settle_frames, mut settle_cells) = (0usize, 0usize);
    for _ in 0..12 {
        multi.hosted.advance_clock(Duration::from_millis(20));
        if let Some((surfaces, converted)) = multi.step_frame()
            && surfaces == 2
        {
            settle_frames += 1;
            settle_cells += converted;
        }
    }
    assert!(settle_frames >= 3 && settle_cells == 0);
    assert_eq!(screen_multi.borrow().scrollback_offset(), 1);

    // Scroll single by 1 whole row and assert exact GPU pixel parity with settled multi.
    single
        .hosted
        .dispatch(pixel_scroll(10, 5, 0.0, f64::from(cell_h_u32)));
    single.step_frame();
    multi.step_frame();
    assert_eq!(screen_single.borrow().scrollback_offset(), 1);
    assert_eq!(
        multi.pixels(),
        single.pixels(),
        "settled terminal pixel scroll must match single-surface GPU pixels identically"
    );
}

struct OverlayChromeScenario {
    opt_in: bool,
}

impl Component for OverlayChromeScenario {
    type Message = bool;
    type Properties = ();
    type State = bool;

    fn create_state(&self, (): &()) -> bool {
        false
    }

    fn update(&mut self, open: bool, ctx: &mut Context<Self>) -> Update {
        use tui_lipan::Toast;
        use tui_lipan::animation::{Easing, TransitionConfig, VisibilityAnimation};
        use tui_lipan::style::OverlayChrome;

        ctx.state = open;
        if open {
            let mut toast = Toast::new("Saved with chrome")
                .border(false)
                .frame_style(Style::new().fg(Color::White).bg(Color::Rgb(34, 42, 60)))
                .animation(VisibilityAnimation::new().enter(TransitionConfig {
                    duration: Duration::from_millis(240),
                    easing: Easing::EaseOutQuad,
                }));
            if self.opt_in {
                toast = toast.chrome(OverlayChrome::subtle());
            }
            ctx.toast().push(toast);
        }
        Update::full()
    }

    fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
        if key.code == KeyCode::Char('o') {
            ctx.link().send(!ctx.state);
            return KeyUpdate::handled(Update::render());
        }
        KeyUpdate::unhandled(Update::none())
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        use tui_lipan::animation::{Easing, TransitionConfig, VisibilityAnimation};
        use tui_lipan::style::{OverlayChrome, OverlayShadow};
        use tui_lipan::{Modal, Popover};

        let pop = Popover::new()
            .open(ctx.state)
            .chrome(self.opt_in.then_some(OverlayChrome::subtle()))
            .trigger(Text::new("Trigger"))
            .content(
                Frame::new()
                    .border(false)
                    .style(Style::new().bg(Color::Rgb(32, 40, 56)).fg(Color::White))
                    .child(Text::new("Popover body")),
            );
        let mut root = VStack::new()
            .style(Style::new().bg(Color::Rgb(210, 214, 224)).fg(Color::Black))
            .padding(1)
            .child(pop);
        if ctx.state {
            let mut modal = Modal::new()
                .border(false)
                .width(Length::Px(32))
                .height(Length::Px(7))
                .frame_style(Style::new().bg(Color::Rgb(26, 34, 50)).fg(Color::White))
                .child(Text::new("Opt-in rounded dialog"))
                .animation(VisibilityAnimation::new().enter(TransitionConfig {
                    duration: Duration::from_millis(240),
                    easing: Easing::EaseOutQuad,
                }));
            if self.opt_in {
                modal = modal.chrome(OverlayChrome::rounded(0.9).shadow(OverlayShadow::soft()));
            }
            root = root.child(Element::from(modal).key("chrome-modal"));
        }
        root.into()
    }
}

#[test]
fn overlay_chrome_opt_in_rounds_and_shadows_overlays_with_zero_motion_cells() {
    let mut plain = DrivenHost::new(OverlayChromeScenario { opt_in: false }, 80, 24, 8, true);
    let mut styled = DrivenHost::new(OverlayChromeScenario { opt_in: true }, 80, 24, 8, true);

    plain.hosted.dispatch(HostEvent::Key(KeyEvent::new(
        KeyCode::Char('o'),
        KeyMods::NONE,
    )));
    styled.hosted.dispatch(HostEvent::Key(KeyEvent::new(
        KeyCode::Char('o'),
        KeyMods::NONE,
    )));
    plain.step_frame();
    styled.step_frame();

    let mut motion_frames = 0usize;
    let mut motion_cells = 0usize;
    let mut appeared = false;
    for _ in 0..8 {
        plain.hosted.advance_clock(Duration::from_millis(40));
        styled.hosted.advance_clock(Duration::from_millis(40));
        plain.step_frame();
        if let Some((surfaces, converted)) = styled.step_frame()
            && surfaces >= 4
        {
            if appeared {
                motion_frames += 1;
                motion_cells += converted;
            } else {
                appeared = true;
            }
        }
    }
    assert!(
        motion_frames >= 3 && motion_cells == 0,
        "fading opt-in overlays must convert 0 cells: frames={motion_frames} cells={motion_cells}"
    );
    // At rest, opt-in overlays differ visually (rounded corners + shadows) from default overlays.
    assert_ne!(
        plain.pixels(),
        styled.pixels(),
        "opt-in rounded clips and shadows must visibly change overlay pixels compared to default"
    );
}

// --- Translucent toast scenario ---

struct GlassToastScenario;

impl Component for GlassToastScenario {
    type Message = ();
    type Properties = ();
    type State = ();

    fn create_state(&self, (): &()) {}

    fn init(&mut self, ctx: &mut Context<Self>) -> Update {
        let instant = TransitionConfig {
            duration: Duration::ZERO,
            easing: Easing::Linear,
        };
        ctx.toast().push(
            Toast::new("Glass toast")
                .frame_style(
                    Style::new()
                        .fg(Color::Rgb(120, 180, 250))
                        .bg_alpha(Color::Rgb(30, 40, 60), 0.8),
                )
                .message_style(Style::new().fg(Color::Rgb(230, 230, 230)))
                .duration(30.0)
                .animation(VisibilityAnimation::new().enter(instant).exit(instant)),
        );
        Update::none()
    }

    fn update(&mut self, (): (), _ctx: &mut Context<Self>) -> Update {
        Update::none()
    }

    fn view(&self, _ctx: &Context<Self>) -> Element {
        let row = |bg| Text::new("M".repeat(40)).style(Style::new().bg(bg).fg(Color::White));
        VStack::new()
            .children((0..6).map(|index| {
                Element::from(row(if index % 2 == 0 {
                    Color::Rgb(250, 250, 250)
                } else {
                    Color::Rgb(160, 30, 30)
                }))
            }))
            .into()
    }
}

/// A translucent toast on its own surface comes out as it does flattened into one: tinted by the
/// row backgrounds behind it, with none of their text showing.
#[test]
fn translucent_toast_splits_with_pixel_parity() {
    let mut single = DrivenHost::new(GlassToastScenario, 40, 6, 1, true);
    let mut multi = DrivenHost::new(GlassToastScenario, 40, 6, 16, true);
    single.step_frame().expect("single frame");
    let (surfaces, _) = multi.step_frame().expect("multi frame");
    assert_eq!(surfaces, 2, "the toast has a surface of its own");
    let (single, multi) = (single.pixels(), multi.pixels());
    let worst = (single.iter().zip(&multi))
        .map(|(a, b)| a.abs_diff(*b))
        .max();
    assert!(worst <= Some(1), "channels differ by up to {worst:?}");
}
