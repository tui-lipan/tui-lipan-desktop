//! Shared Gate B benchmark workload for native desktop vs. Ghostty terminal runs.
//!
//! Runs the exact same `tui-lipan` component tree in either `--desktop` (`tui_lipan_desktop::run_with_props`)
//! or `--terminal` (`App::mount_with_props(...).run()`), plus a tiny `--pane-flood` sub-mode used by
//! `ManagedTerminal` panes to stream bounded ANSI output without interpreter overhead.

use std::cell::Cell;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tui_lipan::prelude::*;
use tui_lipan_desktop::{ColorScheme, DesktopOptions, FontConfig, LogicalPx, Palette, WindowSize};

const ANIM_FPS: u16 = 60;
const ANIM_BEAT: Duration = Duration::from_nanos(16_666_667);
const FLOOD_LINES_PER_CHUNK: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Frontend {
    Desktop,
    Terminal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BenchMode {
    Idle,
    Input,
    Anim,
    Panes,
}

#[derive(Clone, PartialEq, Eq)]
struct BenchProps {
    mode: BenchMode,
    panes: u16,
    flood: bool,
    focus_echo: bool,
    flood_lines: u64,
    flood_duration_ms: u64,
    flood_delay_ms: u64,
    flood_trigger: Option<PathBuf>,
    flood_report_dir: Option<PathBuf>,
    first_view_file: Option<PathBuf>,
    self_exe: Arc<str>,
}

struct BenchState {
    key_count: u64,
    last_key: String,
    recent: String,
    anim_anchor: Duration,
    anim_turn: u32,
    panes_exited: u16,
    ui_done_written: bool,
    first_view_written: Cell<bool>,
}

#[derive(Clone)]
enum BenchMsg {
    KeyChar(char),
    KeySpecial(String),
    AnimTick,
    PaneStatus(ManagedTerminalStatus),
    Quit,
}

struct BenchApp;

impl Component for BenchApp {
    type Message = BenchMsg;
    type Properties = BenchProps;
    type State = BenchState;

    fn create_state(&self, _props: &Self::Properties) -> Self::State {
        BenchState {
            key_count: 0,
            last_key: String::from("-"),
            recent: String::new(),
            anim_anchor: Duration::ZERO,
            anim_turn: 0,
            panes_exited: 0,
            ui_done_written: false,
            first_view_written: Cell::new(false),
        }
    }

    fn init(&mut self, ctx: &mut Context<Self>) -> Update {
        if ctx.props.mode == BenchMode::Anim {
            ctx.state.anim_anchor = ctx.elapsed();
            ctx.state.anim_turn = 0;
            return Update::command_only(
                ctx.link()
                    .command_after(ANIM_BEAT, |link| link.send(BenchMsg::AnimTick)),
            );
        }
        Update::none()
    }

    fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
        if key.mods.ctrl && matches!(key.code, KeyCode::Char('q' | 'Q' | 'c' | 'C')) {
            ctx.link().send(BenchMsg::Quit);
            return KeyUpdate::handled(Update::none());
        }
        if ctx.props.mode == BenchMode::Idle && matches!(key.code, KeyCode::Char('q')) {
            ctx.link().send(BenchMsg::Quit);
            return KeyUpdate::handled(Update::none());
        }
        if ctx.props.focus_echo {
            return KeyUpdate::unhandled(Update::none());
        }
        match key.code {
            KeyCode::Char(ch) => {
                ctx.link().send(BenchMsg::KeyChar(ch));
                KeyUpdate::handled(Update::render())
            }
            KeyCode::Enter => {
                ctx.link().send(BenchMsg::KeySpecial(String::from("Enter")));
                KeyUpdate::handled(Update::render())
            }
            KeyCode::Backspace => {
                ctx.link().send(BenchMsg::KeySpecial(String::from("BS")));
                KeyUpdate::handled(Update::render())
            }
            KeyCode::Tab => {
                ctx.link().send(BenchMsg::KeySpecial(String::from("Tab")));
                KeyUpdate::handled(Update::render())
            }
            _ => KeyUpdate::unhandled(Update::none()),
        }
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut Context<Self>) -> Update {
        match msg {
            BenchMsg::KeyChar(ch) => {
                ctx.state.key_count = ctx.state.key_count.saturating_add(1);
                ctx.state.last_key = ch.to_string();
                ctx.state.recent.push(ch);
                if ctx.state.recent.len() > 64 {
                    let drop_bytes = ctx.state.recent.len() - 64;
                    let mut idx = drop_bytes;
                    while idx < ctx.state.recent.len() && !ctx.state.recent.is_char_boundary(idx) {
                        idx += 1;
                    }
                    ctx.state.recent.drain(..idx);
                }
                Update::render()
            }
            BenchMsg::KeySpecial(label) => {
                ctx.state.key_count = ctx.state.key_count.saturating_add(1);
                ctx.state.last_key = label;
                Update::render()
            }
            BenchMsg::AnimTick => {
                ctx.state.anim_turn = ctx.state.anim_turn.saturating_add(1);
                let next_deadline = ctx.state.anim_anchor + ANIM_BEAT * (ctx.state.anim_turn + 1);
                let delay = next_deadline.saturating_sub(ctx.elapsed());
                Update::render_with_command(
                    ctx.link()
                        .command_after(delay, |link| link.send(BenchMsg::AnimTick)),
                )
            }
            BenchMsg::PaneStatus(ManagedTerminalStatus::Exited(_)) => {
                ctx.state.panes_exited = ctx.state.panes_exited.saturating_add(1);
                let total = ctx.props.panes.max(1);
                let expected = if ctx.props.focus_echo {
                    total.saturating_sub(1).max(1)
                } else {
                    total
                };
                if ctx.props.flood
                    && !ctx.state.ui_done_written
                    && ctx.state.panes_exited >= expected
                    && let Some(dir) = &ctx.props.flood_report_dir
                {
                    ctx.state.ui_done_written = true;
                    let now_us = unix_now_us();
                    let _ = fs::create_dir_all(dir);
                    let tmp_path = dir.join("ui-done.tmp");
                    let final_path = dir.join("ui-done.txt");
                    let content = format!(
                        "panes={expected} keys={} ui_done_unix_us={now_us}\n",
                        ctx.state.key_count
                    );
                    if fs::write(&tmp_path, content).is_ok() {
                        let _ = fs::rename(&tmp_path, &final_path);
                    }
                }
                Update::render()
            }
            BenchMsg::PaneStatus(_) => Update::none(),
            BenchMsg::Quit => {
                ctx.quit();
                Update::none()
            }
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        if !ctx.state.first_view_written.get() {
            ctx.state.first_view_written.set(true);
            if let Some(path) = &ctx.props.first_view_file {
                let _ = fs::write(path, format!("first_view_unix_us={}\n", unix_now_us()));
            }
        }
        match ctx.props.mode {
            BenchMode::Idle => view_idle(ctx),
            BenchMode::Input => view_input(ctx),
            BenchMode::Anim => view_anim(ctx),
            BenchMode::Panes => view_panes(ctx),
        }
    }
}

fn view_idle(ctx: &Context<BenchApp>) -> Element {
    let vp = ctx.viewport();
    let header = Text::new(format!(
        "gate-b idle | viewport={}x{} | deterministic static frame",
        vp.w, vp.h
    ))
    .style(Style::new().bold().fg(Color::Cyan));

    let left = Frame::new()
        .title("Metrics Panel")
        .border(true)
        .width(Length::Flex(1))
        .height(Length::Flex(1))
        .child(
            VStack::new()
                .gap(1)
                .child(Text::new(
                    "Zero timers, zero animations, zero cursor blink.",
                ))
                .child(
                    Text::new(format!("Columns: {:>4}   Rows: {:>4}", vp.w, vp.h))
                        .style(Style::new().fg(Color::Yellow)),
                )
                .child(
                    ProgressBar::new(0.68)
                        .label("Static Load")
                        .show_percentage(true),
                )
                .child(Text::new(
                    "ABCDEFGHIJKLMNOPQRSTUVWXYZ 0123456789 !@#$%^&*() []{}",
                ))
                .child(Text::new("abcdefghijklmnopqrstuvwxyz +-=_:;,.<>/?\\|~`")),
        );

    let right = Frame::new()
        .title("Layout Verification")
        .border(true)
        .width(Length::Flex(1))
        .height(Length::Flex(1))
        .child(
            VStack::new()
                .gap(1)
                .child(
                    Text::new("Resize target must match a fresh window pixel-for-pixel.")
                        .style(Style::new().fg(Color::Green)),
                )
                .child(Text::new(
                    "Line 01: The quick brown fox jumps over the lazy dog.",
                ))
                .child(Text::new(
                    "Line 02: Pack my box with five dozen liquor jugs.",
                ))
                .child(Text::new("Line 03: Sphinx of black quartz, judge my vow."))
                .child(Text::new(format!("Corner check: {}x{}", vp.w, vp.h))),
        );

    Frame::new()
        .title("tui-lipan Gate B")
        .footer_left(format!("grid={}x{}", vp.w, vp.h))
        .footer_right("Ctrl+Q quit")
        .border(true)
        .child(
            VStack::new().gap(1).child(header).child(
                HStack::new()
                    .gap(1)
                    .height(Length::Flex(1))
                    .child(left)
                    .child(right),
            ),
        )
        .into()
}

fn view_input(ctx: &Context<BenchApp>) -> Element {
    let vp = ctx.viewport();
    Frame::new()
        .title("tui-lipan Gate B - Input Latency")
        .footer_left(format!("grid={}x{}", vp.w, vp.h))
        .footer_right(format!("keys={}", ctx.state.key_count))
        .border(true)
        .child(
            VStack::new()
                .gap(1)
                .child(
                    Text::new(format!(
                        "keys={:06}  last={}  viewport={}x{}",
                        ctx.state.key_count, ctx.state.last_key, vp.w, vp.h
                    ))
                    .style(Style::new().bold().fg(Color::LightCyan)),
                )
                .child(
                    Text::new(format!("recent: [{}]", ctx.state.recent))
                        .style(Style::new().fg(Color::White)),
                )
                .child(
                    Text::new("Every printable key immediately updates row 1 and commits a frame.")
                        .style(Style::new().dim()),
                ),
        )
        .into()
}

fn view_anim(ctx: &Context<BenchApp>) -> Element {
    let vp = ctx.viewport();
    let turn = ctx.state.anim_turn;
    let phase = f64::from(turn % 120) / 119.0;
    let bar_width = usize::from(vp.w.saturating_sub(6)).max(16);
    let pos = (turn as usize) % bar_width;
    let mut sweep = String::with_capacity(bar_width);
    for idx in 0..bar_width {
        if idx == pos || idx + 1 == pos {
            sweep.push('#');
        } else if idx % 8 == 0 {
            sweep.push('|');
        } else {
            sweep.push('-');
        }
    }

    Frame::new()
        .title("tui-lipan Gate B - Animation 60Hz")
        .footer_left(format!("grid={}x{}", vp.w, vp.h))
        .footer_right(format!("turn={turn:06}"))
        .border(true)
        .child(
            VStack::new()
                .gap(1)
                .child(
                    Text::new(format!(
                        "frame={turn:06}  phase={phase:.3}  target={ANIM_FPS}Hz"
                    ))
                    .style(Style::new().bold().fg(Color::Yellow)),
                )
                .child(ProgressBar::new(phase).label("Sweep").show_percentage(true))
                .child(Text::new(sweep).style(Style::new().fg(Color::LightGreen)))
                .child(
                    Text::new(format!(
                        "keys={} last={}",
                        ctx.state.key_count, ctx.state.last_key
                    ))
                    .style(Style::new().dim()),
                ),
        )
        .into()
}

fn grid_dims(panes: u16) -> (u16, u16) {
    match panes {
        0 | 1 => (1, 1),
        2 => (2, 1),
        3 | 4 => (2, 2),
        5..=9 => (3, 3),
        _ => (4, 4),
    }
}

fn unix_now_us() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros())
}

fn pane_pty_config(props: &BenchProps, pane_id: u16) -> TerminalPtyConfig {
    if props.focus_echo && pane_id == 0 {
        let mut cfg = TerminalPtyConfig::new("/bin/sh")
            .arg("-c")
            .arg("stty raw -echo && exec \"$0\" --pane-echo --flood-report-dir \"$1\"")
            .arg(props.self_exe.as_ref());
        let dir = props
            .flood_report_dir
            .as_ref()
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_default();
        cfg = cfg.arg(dir);
        return cfg;
    }
    if props.flood {
        let mut cfg = TerminalPtyConfig::new(Arc::clone(&props.self_exe))
            .arg("--pane-flood")
            .arg(pane_id.to_string())
            .arg("--flood-lines")
            .arg(props.flood_lines.to_string())
            .arg("--flood-duration-ms")
            .arg(props.flood_duration_ms.to_string())
            .arg("--flood-delay-ms")
            .arg(props.flood_delay_ms.to_string());
        if let Some(trigger) = &props.flood_trigger {
            cfg = cfg
                .arg("--flood-trigger")
                .arg(trigger.to_string_lossy().into_owned());
        }
        if let Some(dir) = &props.flood_report_dir {
            cfg = cfg
                .arg("--flood-report-dir")
                .arg(dir.to_string_lossy().into_owned());
        }
        cfg
    } else {
        TerminalPtyConfig::new("/bin/sh")
            .arg("-c")
            .arg(format!("printf 'pane {pane_id} ready\\n'; exec sleep 300"))
    }
}

fn view_panes(ctx: &Context<BenchApp>) -> Element {
    let props = &ctx.props;
    let vp = ctx.viewport();
    let total = props.panes.max(1);
    let (cols, rows) = grid_dims(total);

    let status_bar = Text::new(format!(
        "panes={total} flood={} echo={} keys={:05} last={} done={}/{total} grid={}x{}",
        if props.flood { "on" } else { "off" },
        if props.focus_echo { "on" } else { "off" },
        ctx.state.key_count,
        ctx.state.last_key,
        ctx.state.panes_exited,
        vp.w,
        vp.h,
    ))
    .style(Style::new().bold().fg(Color::LightCyan));

    let mut grid = VStack::new().height(Length::Flex(1));
    let mut pane_id: u16 = 0;
    for row_idx in 0..rows {
        let mut row = HStack::new().height(Length::Flex(1));
        for col_idx in 0..cols {
            if pane_id < total {
                let config = pane_pty_config(props, pane_id);
                let is_echo_pane = props.focus_echo && pane_id == 0;
                let terminal = ManagedTerminal::new()
                    .config(config)
                    .scrollback(2000)
                    .focusable(is_echo_pane)
                    .tab_stop(is_echo_pane)
                    .forward_mouse(false)
                    .on_status(ctx.link().callback(BenchMsg::PaneStatus));
                let title = if is_echo_pane {
                    String::from("p0-echo")
                } else {
                    format!("p{pane_id}")
                };
                let pane_elem = Frame::new()
                    .title(title)
                    .border(true)
                    .width(Length::Flex(1))
                    .height(Length::Flex(1))
                    .child(Element::from(terminal).key(format!("pane-{pane_id}")));
                row = row.child(Element::from(pane_elem).key(format!("cell-{row_idx}-{col_idx}")));
                pane_id = pane_id.saturating_add(1);
            }
        }
        grid = grid.child(Element::from(row).key(format!("row-{row_idx}")));
    }

    VStack::new().child(status_bar).child(grid).into()
}

fn run_pane_flood(
    pane_id: u16,
    max_lines: u64,
    duration_ms: u64,
    delay_ms: u64,
    trigger: Option<PathBuf>,
    report_dir: Option<PathBuf>,
) -> std::result::Result<(), String> {
    let mut out = io::stdout().lock();
    let _ = writeln!(
        out,
        "pane {pane_id} ready (delay={delay_ms}ms lines={max_lines} duration={duration_ms}ms)"
    );
    let _ = out.flush();

    if let Some(trig_path) = trigger {
        let wait_start = Instant::now();
        while !trig_path.exists() && wait_start.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(5));
        }
    } else if delay_ms > 0 {
        std::thread::sleep(Duration::from_millis(delay_ms));
    }

    // Build a reusable chunk of colored lines and stamp an advancing sequence counter so
    // terminal output is varied and non-trivial.
    let mut buf = Vec::with_capacity(FLOOD_LINES_PER_CHUNK * 96);
    let mut line_num: u64 = 0;
    let mut total_bytes: u64 = 0;
    let target = Duration::from_millis(duration_ms);
    let start_unix_us = unix_now_us();
    if pane_id == 0
        && let Some(dir) = &report_dir
    {
        let _ = fs::create_dir_all(dir);
        let tmp_path = dir.join("flood-started.tmp");
        let final_path = dir.join("flood-started.txt");
        if fs::write(&tmp_path, format!("start_unix_us={start_unix_us}\n")).is_ok() {
            let _ = fs::rename(&tmp_path, &final_path);
        }
    }
    let start = Instant::now();

    loop {
        if max_lines > 0 && line_num >= max_lines {
            break;
        }
        if max_lines == 0 && start.elapsed() >= target {
            break;
        }
        let batch = if max_lines > 0 {
            let rem = max_lines - line_num;
            usize::try_from(rem).map_or(FLOOD_LINES_PER_CHUNK, |r| r.min(FLOOD_LINES_PER_CHUNK))
        } else {
            FLOOD_LINES_PER_CHUNK
        };
        buf.clear();
        for i in 0..batch {
            let color = 31 + ((line_num % 7) + u64::from(pane_id) + (i as u64)) % 7;
            let _ = write!(
                buf,
                "\x1b[{color}m[p{pane_id:02} {line_num:08}] 0123456789abcdef ABCDEFGHIJKLMNOPQRSTUVWXYZ gate-b\x1b[0m\r\n",
            );
            line_num = line_num.saturating_add(1);
        }
        if out.write_all(&buf).is_err() {
            break;
        }
        total_bytes = total_bytes.saturating_add(buf.len() as u64);
    }
    let _ = out.flush();
    let elapsed_us = start.elapsed().as_micros();
    let end_unix_us = unix_now_us();

    if let Some(dir) = report_dir {
        fs::create_dir_all(&dir).map_err(|err| format!("create report dir: {err}"))?;
        let tmp_path = dir.join(format!("pane-{pane_id}.tmp"));
        let final_path = dir.join(format!("pane-{pane_id}.txt"));
        let content = format!(
            "pane={pane_id} lines={line_num} bytes={total_bytes} elapsed_us={elapsed_us} start_unix_us={start_unix_us} end_unix_us={end_unix_us}\n"
        );
        fs::write(&tmp_path, content).map_err(|err| format!("write flood report: {err}"))?;
        fs::rename(&tmp_path, &final_path).map_err(|err| format!("rename flood report: {err}"))?;
    }
    Ok(())
}

fn run_pane_echo(report_dir: Option<PathBuf>) -> std::result::Result<(), String> {
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(b"echo-ready\r\n");
    let _ = stdout.flush();

    let mut log_file = if let Some(dir) = report_dir.filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(&dir).map_err(|err| format!("create echo report dir: {err}"))?;
        let tmp_ready = dir.join("pane-0-ready.tmp");
        let ready = dir.join("pane-0-ready.txt");
        fs::write(&tmp_ready, format!("ready_unix_us={}\n", unix_now_us()))
            .map_err(|err| format!("write echo ready: {err}"))?;
        fs::rename(&tmp_ready, &ready).map_err(|err| format!("rename echo ready: {err}"))?;
        Some(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("pane-0-echo.txt"))
                .map_err(|err| format!("open echo log: {err}"))?,
        )
    } else {
        None
    };

    let mut stdin = io::stdin().lock();
    let mut buf = [0u8; 64];
    let mut seq: u64 = 0;
    loop {
        match stdin.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    if stdout.write_all(&[b]).is_err() || stdout.flush().is_err() {
                        return Ok(());
                    }
                    let ts_us = unix_now_us();
                    if let Some(file) = log_file.as_mut() {
                        let _ = writeln!(file, "{seq} {b} {ts_us}");
                        let _ = file.flush();
                    }
                    seq = seq.saturating_add(1);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    Ok(())
}

struct CliArgs {
    frontend: Frontend,
    mode: BenchMode,
    panes: u16,
    flood: bool,
    focus_echo: bool,
    flood_lines: u64,
    flood_duration_ms: u64,
    flood_delay_ms: u64,
    flood_trigger: Option<PathBuf>,
    flood_report_dir: Option<PathBuf>,
    first_view_file: Option<PathBuf>,
    pane_flood_id: Option<u16>,
    pane_echo: bool,
    font_family: String,
    font_size: f32,
    cols: u16,
    rows: u16,
    metrics: Option<PathBuf>,
}

fn parse_grid(spec: &str) -> std::result::Result<(u16, u16), String> {
    let (cols, rows) = spec
        .split_once('x')
        .ok_or_else(|| format!("invalid --grid '{spec}', expected COLSxROWS"))?;
    let cols = cols
        .parse::<u16>()
        .map_err(|_| format!("invalid grid columns in '{spec}'"))?;
    let rows = rows
        .parse::<u16>()
        .map_err(|_| format!("invalid grid rows in '{spec}'"))?;
    Ok((cols.max(10), rows.max(4)))
}

fn next_arg(
    args: &mut impl Iterator<Item = String>,
    flag: &str,
) -> std::result::Result<String, String> {
    args.next()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_cli() -> std::result::Result<CliArgs, String> {
    let mut cli = CliArgs {
        frontend: Frontend::Desktop,
        mode: BenchMode::Idle,
        panes: 1,
        flood: false,
        focus_echo: false,
        flood_lines: 0,
        flood_duration_ms: 4000,
        flood_delay_ms: 600,
        flood_trigger: None,
        flood_report_dir: None,
        first_view_file: None,
        pane_flood_id: None,
        pane_echo: false,
        font_family: String::from("JetBrainsMono Nerd Font"),
        font_size: 12.0,
        cols: 120,
        rows: 36,
        metrics: None,
    };

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--desktop" => cli.frontend = Frontend::Desktop,
            "--terminal" => cli.frontend = Frontend::Terminal,
            "--mode" => {
                let val = next_arg(&mut args, "--mode")?;
                cli.mode = match val.as_str() {
                    "idle" => BenchMode::Idle,
                    "input" => BenchMode::Input,
                    "anim" => BenchMode::Anim,
                    "panes" => BenchMode::Panes,
                    _ => return Err(format!("unknown --mode '{val}'")),
                };
            }
            "--panes" => {
                let val = next_arg(&mut args, "--panes")?;
                cli.panes = val
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --panes '{val}'"))?;
            }
            "--flood" => cli.flood = true,
            "--focus-echo" => cli.focus_echo = true,
            "--pane-echo" => cli.pane_echo = true,
            "--flood-lines" => {
                let val = next_arg(&mut args, "--flood-lines")?;
                cli.flood_lines = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --flood-lines '{val}'"))?;
            }
            "--flood-duration-ms" => {
                let val = next_arg(&mut args, "--flood-duration-ms")?;
                cli.flood_duration_ms = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --flood-duration-ms '{val}'"))?;
            }
            "--flood-delay-ms" => {
                let val = next_arg(&mut args, "--flood-delay-ms")?;
                cli.flood_delay_ms = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --flood-delay-ms '{val}'"))?;
            }
            "--flood-trigger" => {
                cli.flood_trigger = Some(PathBuf::from(next_arg(&mut args, "--flood-trigger")?));
            }
            "--flood-report-dir" => {
                cli.flood_report_dir =
                    Some(PathBuf::from(next_arg(&mut args, "--flood-report-dir")?));
            }
            "--first-view-file" => {
                cli.first_view_file =
                    Some(PathBuf::from(next_arg(&mut args, "--first-view-file")?));
            }
            "--pane-flood" => {
                let val = next_arg(&mut args, "--pane-flood")?;
                cli.pane_flood_id = Some(
                    val.parse::<u16>()
                        .map_err(|_| format!("invalid --pane-flood '{val}'"))?,
                );
            }
            "--font-family" => cli.font_family = next_arg(&mut args, "--font-family")?,
            "--font-size" => {
                let val = next_arg(&mut args, "--font-size")?;
                cli.font_size = val
                    .parse::<f32>()
                    .map_err(|_| format!("invalid --font-size '{val}'"))?;
            }
            "--grid" => {
                let val = next_arg(&mut args, "--grid")?;
                let (c, r) = parse_grid(&val)?;
                cli.cols = c;
                cli.rows = r;
            }
            "--metrics" => {
                cli.metrics = Some(PathBuf::from(next_arg(&mut args, "--metrics")?));
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
    }
    Ok(cli)
}

fn run_main() -> std::result::Result<(), String> {
    let cli = parse_cli()?;
    if cli.pane_echo {
        return run_pane_echo(cli.flood_report_dir);
    }
    if let Some(pane_id) = cli.pane_flood_id {
        return run_pane_flood(
            pane_id,
            cli.flood_lines,
            cli.flood_duration_ms,
            cli.flood_delay_ms,
            cli.flood_trigger,
            cli.flood_report_dir,
        );
    }

    let self_exe: Arc<str> = env::current_exe()
        .map_err(|err| format!("current_exe: {err}"))?
        .to_string_lossy()
        .into_owned()
        .into();

    let props = BenchProps {
        mode: cli.mode,
        panes: cli.panes,
        flood: cli.flood,
        focus_echo: cli.focus_echo,
        flood_lines: cli.flood_lines,
        flood_duration_ms: cli.flood_duration_ms,
        flood_delay_ms: cli.flood_delay_ms,
        flood_trigger: cli.flood_trigger,
        flood_report_dir: cli.flood_report_dir,
        first_view_file: cli.first_view_file,
        self_exe,
    };

    let mut app = App::new().title("tui-lipan Gate B").frame_rate(ANIM_FPS);
    if cli.focus_echo {
        app = app.focus_policy(FocusPolicy::Auto);
    }

    match cli.frontend {
        Frontend::Desktop => {
            let mut options = DesktopOptions::default()
                .with_title("tui-lipan Gate B")
                .with_font(FontConfig {
                    families: vec![cli.font_family],
                    size: LogicalPx(cli.font_size),
                    ..FontConfig::default()
                })
                .with_palette(Palette::dark())
                .with_theme(ColorScheme::Dark);
            options.size = WindowSize::Cells {
                columns: cli.cols,
                rows: cli.rows,
            };
            if let Some(metrics_path) = cli.metrics {
                options = options.with_metrics(metrics_path);
            }
            tui_lipan_desktop::run_with_props(app, BenchApp, props, options)
                .map_err(|err| err.to_string())
        }
        Frontend::Terminal => app
            .mount_with_props(BenchApp, props)
            .run()
            .map_err(|err| err.to_string()),
    }
}

fn main() -> ExitCode {
    match run_main() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _ = writeln!(io::stderr(), "gate_b_bench error: {err}");
            ExitCode::FAILURE
        }
    }
}
