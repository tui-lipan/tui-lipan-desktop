//! Small launcher that runs `tui-lipan` examples unchanged in a native `tui-lipan-desktop` window.

use std::collections::BTreeMap;
use std::env;
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const USAGE: &str = "\
usage: gallery [options] <example>
       gallery [options] --list

Runs any runnable tui-lipan example unchanged in a native window.

options:
  --list                     list runnable and non-runnable tui-lipan examples
  --build-all                build all runnable examples in one batch and print <name>\t<binary>
  --tui-lipan <dir>          path to tui-lipan checkout (default: .cargo/config.toml patch or ../tui-lipan)
  --terminal                 run the same example in the current terminal for comparison
  --font-family <name>       primary font family (repeatable)
  --font-size <px>           font size in logical pixels
  --grid <cols>x<rows>       initial grid size in cells (default: 100x32)
  --theme <dark|light>       force dark or light window theme and palette
  --background-opacity <0..1> window background opacity (default: 1.0)
  --translucent-cells <window-background|surfaces|all>
                             cell backgrounds --background-opacity reaches
  --window-padding <H>x<V>   logical-pixel padding around the grid (default: 0x0)
  --capture <path.png>       save a presented frame to a PNG file
  --capture-delay <ms>       settle delay in ms before saving --capture (default: 0)
  --capture-exit             exit cleanly after writing --capture
  --metrics <path>           append startup, frame and key timings to a file
  --release                  build and run the example in release mode
  -- <args...>               extra arguments passed to the example
  -h, --help                 show this help";

/// Examples in `tui-lipan/examples/` that do not run an interactive `App` window.
const NON_RUNNABLE: &[(&str, &str)] = &[
    (
        "hosted",
        "headless host demonstration driving HostedApp directly and printing cells to stdout",
    ),
    (
        "theme_audit",
        "batch CLI utility using TestBackend to audit built-in themes and print to stdout",
    ),
    (
        "theme_tokens",
        "batch CLI utility using TestBackend to print theme tokens to stdout",
    ),
    (
        "ui_snapshot",
        "headless snapshot exporter using TestBackend to write JSON/PNG files and exit",
    ),
];

/// Examples that run, with caveats worth noting in `--list`.
const RUNNABLE_NOTES: &[(&str, &str)] = &[
    (
        "inline",
        "runs fullscreen in the window (inline scrollback / exit_view only applies in a TTY)",
    ),
    (
        "inline_auto_height",
        "runs fullscreen in the window (inline scrollback only applies in a TTY)",
    ),
    (
        "inline_autowrap",
        "runs fullscreen in the window (inline scrollback only applies in a TTY)",
    ),
    (
        "inline_choices",
        "runs fullscreen in the window (inline scrollback only applies in a TTY)",
    ),
    (
        "inline_list_picker",
        "runs fullscreen in the window (inline scrollback only applies in a TTY)",
    ),
];

#[derive(Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Desktop,
    Terminal,
    List,
    BuildAll,
    Help,
}

#[derive(Default)]
struct Cli {
    mode: Mode,
    release: bool,
    tui_lipan_dir: Option<PathBuf>,
    example: Option<String>,
    font_families: Vec<String>,
    font_size: Option<String>,
    grid: Option<String>,
    theme: Option<String>,
    background_opacity: Option<String>,
    translucent_cells: Option<String>,
    window_padding: Option<String>,
    capture: Option<PathBuf>,
    capture_delay_ms: Option<String>,
    capture_exit: bool,
    metrics: Option<PathBuf>,
    passthrough: Vec<String>,
}

fn parse_args() -> Result<Cli, String> {
    let mut cli = Cli::default();
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                cli.mode = Mode::Help;
                return Ok(cli);
            }
            "--list" => cli.mode = Mode::List,
            "--build-all" => cli.mode = Mode::BuildAll,
            "--terminal" => cli.mode = Mode::Terminal,
            "--release" => cli.release = true,
            "--translucent-cells" => {
                cli.translucent_cells = Some(next_value(&mut args, "--translucent-cells")?);
            }
            "--capture-exit" => cli.capture_exit = true,
            "--tui-lipan" => {
                cli.tui_lipan_dir = Some(PathBuf::from(next_value(&mut args, "--tui-lipan")?));
            }
            "--font-family" => cli
                .font_families
                .push(next_value(&mut args, "--font-family")?),
            "--font-size" => cli.font_size = Some(next_value(&mut args, "--font-size")?),
            "--grid" => cli.grid = Some(next_value(&mut args, "--grid")?),
            "--theme" => {
                let value = next_value(&mut args, "--theme")?;
                if !matches!(value.as_str(), "dark" | "light") {
                    return Err(format!(
                        "invalid --theme `{value}` (expected dark or light)"
                    ));
                }
                cli.theme = Some(value);
            }
            "--background-opacity" => {
                let value = next_value(&mut args, "--background-opacity")?;
                let parsed: f32 = value
                    .parse()
                    .map_err(|_| format!("invalid --background-opacity `{value}`"))?;
                if !parsed.is_finite() || !(0.0..=1.0).contains(&parsed) {
                    return Err(format!(
                        "invalid --background-opacity `{value}` (expected 0.0..=1.0)"
                    ));
                }
                cli.background_opacity = Some(value);
            }
            "--window-padding" => {
                let value = next_value(&mut args, "--window-padding")?;
                parse_padding(&value)?;
                cli.window_padding = Some(value);
            }
            "--capture" => {
                cli.capture = Some(PathBuf::from(next_value(&mut args, "--capture")?));
            }
            "--capture-delay" => {
                cli.capture_delay_ms = Some(next_value(&mut args, "--capture-delay")?);
            }
            "--metrics" => {
                cli.metrics = Some(PathBuf::from(next_value(&mut args, "--metrics")?));
            }
            "--" => {
                cli.passthrough.extend(args);
                break;
            }
            other if other.starts_with('-') => return Err(format!("unknown option `{other}`")),
            name => {
                if cli.example.is_some() {
                    return Err(format!("unexpected extra argument `{name}`"));
                }
                cli.example = Some(name.to_owned());
            }
        }
    }
    Ok(cli)
}

fn next_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_padding(value: &str) -> Result<(u16, u16), String> {
    let (h, v) = value
        .split_once('x')
        .ok_or_else(|| format!("invalid --window-padding `{value}` (expected <H>x<V>)"))?;
    let horizontal = h
        .parse::<u16>()
        .map_err(|_| format!("invalid --window-padding `{value}` (expected <H>x<V>)"))?;
    let vertical = v
        .parse::<u16>()
        .map_err(|_| format!("invalid --window-padding `{value}` (expected <H>x<V>)"))?;
    Ok((horizontal, vertical))
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn resolve_tui_lipan_dir(explicit: Option<&Path>, root: &Path) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        return validate_tui_lipan_dir(path);
    }
    if let Some(env_path) = env::var_os("TUI_LIPAN_DIR").filter(|v| !v.is_empty()) {
        return validate_tui_lipan_dir(Path::new(&env_path));
    }
    if let Some(patched) = read_patch_path(&root.join(".cargo/config.toml"))
        && let Ok(valid) = validate_tui_lipan_dir(&patched)
    {
        return Ok(valid);
    }
    let sibling = root.join("../tui-lipan");
    if let Ok(valid) = validate_tui_lipan_dir(&sibling) {
        return Ok(valid);
    }
    Err(String::from(
        "could not locate tui-lipan checkout; pass --tui-lipan <dir> or set TUI_LIPAN_DIR",
    ))
}

fn validate_tui_lipan_dir(path: &Path) -> Result<PathBuf, String> {
    let canonical = fs::canonicalize(path)
        .map_err(|err| format!("invalid tui-lipan path `{}`: {err}", path.display()))?;
    if !canonical.join("Cargo.toml").is_file() || !canonical.join("examples").is_dir() {
        return Err(format!(
            "`{}` does not look like a tui-lipan checkout (missing Cargo.toml or examples/)",
            canonical.display()
        ));
    }
    Ok(canonical)
}

fn read_patch_path(config_path: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(config_path).ok()?;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("tui-lipan")
            && let Some((_, rest)) = trimmed.split_once("path")
            && let Some((_, after_eq)) = rest.split_once('=')
        {
            let value = after_eq.trim().trim_start_matches('"').split('"').next()?;
            if !value.is_empty() {
                return Some(PathBuf::from(value));
            }
        }
    }
    None
}

fn discover_examples(tui_lipan_dir: &Path) -> Result<BTreeMap<String, PathBuf>, io::Error> {
    let mut examples = BTreeMap::new();
    for entry in fs::read_dir(tui_lipan_dir.join("examples"))? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("rs")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            examples.insert(stem.to_owned(), path);
        }
    }
    Ok(examples)
}

fn parse_required_features(cargo_toml: &Path) -> BTreeMap<String, Vec<String>> {
    let Ok(text) = fs::read_to_string(cargo_toml) else {
        return BTreeMap::new();
    };
    let mut map = BTreeMap::new();
    for block in text.split("[[example]]").skip(1) {
        let mut name = None;
        let mut features = Vec::new();
        for line in block.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix("name")
                && let Some((_, rhs)) = rest.split_once('=')
            {
                name = rhs.trim().trim_matches('"').to_owned().into();
            } else if let Some(rest) = trimmed.strip_prefix("required-features")
                && let Some((_, rhs)) = rest.split_once('=')
            {
                for item in rhs.trim().trim_matches(&['[', ']'][..]).split(',') {
                    let feat = item.trim().trim_matches('"');
                    if !feat.is_empty() {
                        features.push(feat.to_owned());
                    }
                }
            }
        }
        if let Some(name) = name {
            map.insert(name, features);
        }
    }
    map
}

fn non_runnable_reason(name: &str) -> Option<&'static str> {
    NON_RUNNABLE
        .iter()
        .find_map(|&(entry, reason)| (entry == name).then_some(reason))
}

fn runnable_note(name: &str) -> Option<&'static str> {
    RUNNABLE_NOTES
        .iter()
        .find_map(|&(entry, note)| (entry == name).then_some(note))
}

fn list_examples(
    examples: &BTreeMap<String, PathBuf>,
    features: &BTreeMap<String, Vec<String>>,
) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let mut runnable = Vec::new();
    let mut skipped = Vec::new();
    for name in examples.keys() {
        if let Some(reason) = non_runnable_reason(name) {
            skipped.push((name.as_str(), reason));
        } else {
            runnable.push(name.as_str());
        }
    }
    writeln!(out, "Runnable in desktop window ({}):", runnable.len())?;
    for name in runnable {
        let req = features
            .get(name)
            .filter(|list| !list.is_empty())
            .map(|list| format!(" [features: {}]", list.join(", ")))
            .unwrap_or_default();
        let note = runnable_note(name)
            .map(|n| format!(" — {n}"))
            .unwrap_or_default();
        writeln!(out, "  {name}{req}{note}")?;
    }
    writeln!(
        out,
        "\nNot runnable in a desktop window ({}):",
        skipped.len()
    )?;
    for (name, reason) in skipped {
        writeln!(out, "  {name} — {reason}")?;
    }
    Ok(())
}

fn run_in_terminal(
    tui_lipan_dir: &Path,
    example: &str,
    required_features: &[String],
    cli: &Cli,
) -> Result<(), Box<dyn Error>> {
    let mut cmd = Command::new("cargo");
    cmd.arg("run")
        .arg("--manifest-path")
        .arg(tui_lipan_dir.join("Cargo.toml"))
        .arg("--example")
        .arg(example);
    if cli.release {
        cmd.arg("--release");
    }
    if !required_features.is_empty() {
        cmd.arg("--features").arg(required_features.join(","));
    }
    if !cli.passthrough.is_empty() {
        cmd.arg("--").args(&cli.passthrough);
    }
    let status = cmd.status()?;
    if !status.success() {
        return Err(format!("terminal example `{example}` exited with {status}").into());
    }
    Ok(())
}

// The single-example and batch runners build as separate Cargo projects.
const DESKTOP_FEATURES: &[&str] = if cfg!(feature = "native-pane") {
    &["native-pane"]
} else if cfg!(feature = "native-render") {
    &["native-render"]
} else {
    &[]
};

fn generate_runner_crate(
    runner_dir: &Path,
    workspace_root: &Path,
    tui_lipan_dir: &Path,
    example_name: &str,
    example_path: &Path,
    required_features: &[String],
) -> Result<(), io::Error> {
    let mut feature_list = vec![String::from("clipboard")];
    for feat in required_features {
        if !feature_list.contains(feat) {
            feature_list.push(feat.clone());
        }
    }
    let features_toml = feature_list
        .iter()
        .map(|f| format!("\"{f}\""))
        .collect::<Vec<_>>()
        .join(", ");

    let example_source = fs::read_to_string(example_path).unwrap_or_default();
    let needs_image = example_source.contains("image::");
    let needs_base64 = example_source.contains("use base64::");

    let mut extra_deps = String::new();
    if needs_image {
        extra_deps.push_str(
            "image = { version = \"0.25.10\", default-features = false, features = [\"png\", \"jpeg\", \"gif\", \"webp\"] }\n",
        );
    }
    if needs_base64 {
        extra_deps.push_str("base64 = \"0.23.1\"\n");
    }

    let mut feature_defs = String::from("[features]\n");
    let enabled_feats = feature_list
        .iter()
        .map(|f| format!("\"{f}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let _ = writeln!(feature_defs, "default = [{enabled_feats}]");
    for feat in &feature_list {
        let _ = writeln!(feature_defs, "\"{feat}\" = []");
    }

    let desktop_crate = workspace_root.join("crates/desktop");
    let cargo_toml = format!(
        "[workspace]\n\
\n\
[package]\n\
name = \"tui-lipan\"\n\
version = \"0.0.0\"\n\
edition = \"2024\"\n\
publish = false\n\
\n\
[lib]\n\
name = \"tui_lipan\"\n\
path = \"src/lib.rs\"\n\
\n\
[[bin]]\n\
name = {bin_name:?}\n\
path = {example_path:?}\n\
\n\
{feature_defs}\n\
[dependencies]\n\
tui-lipan-real = {{ package = \"tui-lipan\", path = {tui_lipan:?}, default-features = false, features = [{features_toml}] }}\n\
tui-lipan-desktop = {{ path = {desktop_crate:?}, features = {DESKTOP_FEATURES:?} }}\n\
{extra_deps}\n\
[patch.crates-io]\n\
tui-lipan = {{ path = {tui_lipan:?} }}\n",
        bin_name = example_name,
        example_path = example_path.display().to_string(),
        tui_lipan = tui_lipan_dir.display().to_string(),
        desktop_crate = desktop_crate.display().to_string(),
    );

    write_runner_files(runner_dir, tui_lipan_dir, &cargo_toml)
}

fn write_runner_files(runner_dir: &Path, tui_lipan_dir: &Path, manifest: &str) -> io::Result<()> {
    let src_dir = runner_dir.join("src");
    fs::create_dir_all(&src_dir)?;
    write_if_changed(&runner_dir.join("Cargo.toml"), manifest)?;
    write_if_changed(&src_dir.join("lib.rs"), SHIM_LIB_RS)?;

    // Examples use this path to locate their original assets.
    let source_env = format!(
        "cargo::rustc-env=CARGO_MANIFEST_DIR={}",
        tui_lipan_dir.display()
    );
    let build_script = format!(
        r#"fn main() {{
    println!("cargo::rerun-if-changed=build.rs");
    println!("{{}}", {source_env:?});
}}
"#
    );
    write_if_changed(&runner_dir.join("build.rs"), &build_script)
}

fn write_if_changed(path: &Path, content: &str) -> io::Result<()> {
    if fs::read_to_string(path).ok().as_deref() == Some(content) {
        return Ok(());
    }
    fs::write(path, content)
}

fn run_in_desktop(
    workspace_root: &Path,
    tui_lipan_dir: &Path,
    example: &str,
    example_path: &Path,
    required_features: &[String],
    cli: &Cli,
) -> Result<(), Box<dyn Error>> {
    let runner_dir = workspace_root.join("target/desktop-gallery-runner");
    let target_dir = workspace_root.join("target/desktop-gallery-target");
    generate_runner_crate(
        &runner_dir,
        workspace_root,
        tui_lipan_dir,
        example,
        example_path,
        required_features,
    )?;

    let mut cmd = Command::new("cargo");
    cmd.arg("run")
        .arg("--manifest-path")
        .arg(runner_dir.join("Cargo.toml"))
        .arg("--bin")
        .arg(example)
        .env("CARGO_TARGET_DIR", &target_dir)
        .current_dir(tui_lipan_dir);
    if cli.release {
        cmd.arg("--release");
    }
    if !cli.font_families.is_empty() {
        cmd.env("TUI_LIPAN_GALLERY_FONTS", cli.font_families.join(","));
    }
    if let Some(size) = &cli.font_size {
        cmd.env("TUI_LIPAN_GALLERY_FONT_SIZE", size);
    }
    if let Some(grid) = &cli.grid {
        cmd.env("TUI_LIPAN_GALLERY_GRID", grid);
    }
    if let Some(theme) = &cli.theme {
        cmd.env("TUI_LIPAN_GALLERY_THEME", theme);
    }
    if let Some(opacity) = &cli.background_opacity {
        cmd.env("TUI_LIPAN_GALLERY_BG_OPACITY", opacity);
    }
    if let Some(cells) = &cli.translucent_cells {
        cmd.env("TUI_LIPAN_GALLERY_TRANSLUCENT_CELLS", cells);
    }
    if let Some(padding) = &cli.window_padding {
        cmd.env("TUI_LIPAN_GALLERY_WINDOW_PADDING", padding);
    }
    if let Some(capture) = &cli.capture {
        let abs = if capture.is_absolute() {
            capture.clone()
        } else {
            env::current_dir()?.join(capture)
        };
        cmd.env("TUI_LIPAN_DESKTOP_CAPTURE", abs);
    }
    if let Some(delay) = &cli.capture_delay_ms {
        cmd.env("TUI_LIPAN_DESKTOP_CAPTURE_DELAY_MS", delay);
    }
    if cli.capture_exit {
        cmd.env("TUI_LIPAN_DESKTOP_CAPTURE_EXIT", "1");
    }
    if let Some(metrics) = &cli.metrics {
        let abs = if metrics.is_absolute() {
            metrics.clone()
        } else {
            env::current_dir()?.join(metrics)
        };
        cmd.env("TUI_LIPAN_DESKTOP_METRICS", abs);
    }
    if !cli.passthrough.is_empty() {
        cmd.arg("--").args(&cli.passthrough);
    }

    let status = cmd.status()?;
    if !status.success() {
        return Err(format!("desktop example `{example}` exited with {status}").into());
    }
    Ok(())
}

fn generate_batch_runner_crate(
    runner_dir: &Path,
    workspace_root: &Path,
    tui_lipan_dir: &Path,
    examples: &BTreeMap<String, PathBuf>,
    features: &BTreeMap<String, Vec<String>>,
) -> Result<Vec<String>, io::Error> {
    let mut feature_list = vec![String::from("clipboard")];
    let mut runnable = Vec::new();
    let mut bins = String::new();
    let mut needs_image = false;
    let mut needs_base64 = false;

    for (name, path) in examples {
        if non_runnable_reason(name).is_some() {
            continue;
        }
        runnable.push(name.clone());
        if let Some(reqs) = features.get(name) {
            for feat in reqs {
                if !feature_list.contains(feat) {
                    feature_list.push(feat.clone());
                }
            }
        }
        let src = fs::read_to_string(path).unwrap_or_default();
        needs_image |= src.contains("image::");
        needs_base64 |= src.contains("use base64::");
        let _ = writeln!(
            bins,
            "[[bin]]\nname = {name:?}\npath = {:?}\n",
            path.display().to_string()
        );
    }

    let features_toml = feature_list
        .iter()
        .map(|f| format!("\"{f}\""))
        .collect::<Vec<_>>()
        .join(", ");

    let mut feature_defs = String::from("[features]\n");
    let _ = writeln!(feature_defs, "default = [{features_toml}]");
    for feat in &feature_list {
        let _ = writeln!(feature_defs, "\"{feat}\" = []");
    }

    let mut extra_deps = String::new();
    if needs_image {
        extra_deps.push_str(
            "image = { version = \"0.25.10\", default-features = false, features = [\"png\", \"jpeg\", \"gif\", \"webp\"] }\n",
        );
    }
    if needs_base64 {
        extra_deps.push_str("base64 = \"0.23.1\"\n");
    }

    let desktop_crate = workspace_root.join("crates/desktop");
    let cargo_toml = format!(
        "[workspace]\n\
\n\
[package]\n\
name = \"tui-lipan\"\n\
version = \"0.0.0\"\n\
edition = \"2024\"\n\
publish = false\n\
\n\
[lib]\n\
name = \"tui_lipan\"\n\
path = \"src/lib.rs\"\n\
\n\
{bins}\
{feature_defs}\n\
[dependencies]\n\
tui-lipan-real = {{ package = \"tui-lipan\", path = {tui_lipan:?}, default-features = false, features = [{features_toml}] }}\n\
tui-lipan-desktop = {{ path = {desktop_crate:?}, features = {DESKTOP_FEATURES:?} }}\n\
{extra_deps}\n\
[patch.crates-io]\n\
tui-lipan = {{ path = {tui_lipan:?} }}\n",
        tui_lipan = tui_lipan_dir.display().to_string(),
        desktop_crate = desktop_crate.display().to_string(),
    );

    write_runner_files(runner_dir, tui_lipan_dir, &cargo_toml)?;
    Ok(runnable)
}

fn build_all_examples(
    workspace_root: &Path,
    tui_lipan_dir: &Path,
    examples: &BTreeMap<String, PathBuf>,
    features: &BTreeMap<String, Vec<String>>,
    cli: &Cli,
) -> Result<(), Box<dyn Error>> {
    let runner_dir = workspace_root.join("target/desktop-gallery-batch-runner");
    let target_dir = workspace_root.join("target/desktop-gallery-target");
    let runnable = generate_batch_runner_crate(
        &runner_dir,
        workspace_root,
        tui_lipan_dir,
        examples,
        features,
    )?;

    let mut cmd = Command::new("cargo");
    cmd.arg("build")
        .arg("--manifest-path")
        .arg(runner_dir.join("Cargo.toml"))
        .arg("--bins")
        .env("CARGO_TARGET_DIR", &target_dir);
    if cli.release {
        cmd.arg("--release");
    }
    let status = cmd.status()?;
    if !status.success() {
        return Err(format!("batch build of gallery examples failed with {status}").into());
    }
    let profile = if cli.release { "release" } else { "debug" };
    let mut out = io::stdout().lock();
    for name in runnable {
        let bin = target_dir.join(profile).join(&name);
        writeln!(out, "{name}\t{}", bin.display())?;
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let cli = parse_args().map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;
    if cli.mode == Mode::Help {
        writeln!(io::stdout().lock(), "{USAGE}")?;
        return Ok(());
    }
    let root = workspace_root();
    let tui_lipan_dir = resolve_tui_lipan_dir(cli.tui_lipan_dir.as_deref(), &root)
        .map_err(|msg| io::Error::new(io::ErrorKind::NotFound, msg))?;
    let examples = discover_examples(&tui_lipan_dir)?;
    let features = parse_required_features(&tui_lipan_dir.join("Cargo.toml"));

    if cli.mode == Mode::List {
        list_examples(&examples, &features)?;
        return Ok(());
    }
    if cli.mode == Mode::BuildAll {
        return build_all_examples(&root, &tui_lipan_dir, &examples, &features, &cli);
    }

    let Some(example) = &cli.example else {
        writeln!(io::stderr().lock(), "{USAGE}")?;
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "missing example name").into());
    };
    let Some(example_path) = examples.get(example) else {
        return Err(format!(
            "unknown tui-lipan example `{example}`; run `gallery --list` to see available examples"
        )
        .into());
    };
    if cli.mode == Mode::Desktop
        && let Some(reason) = non_runnable_reason(example)
    {
        return Err(format!("`{example}` cannot run in a desktop window: {reason}").into());
    }

    let req = features.get(example).map_or(&[][..], Vec::as_slice);
    if cli.mode == Mode::Terminal {
        run_in_terminal(&tui_lipan_dir, example, req, &cli)
    } else {
        run_in_desktop(&root, &tui_lipan_dir, example, example_path, req, &cli)
    }
}

/// Shim `tui_lipan` library generated inside `target/desktop-gallery-runner` so unmodified
/// `tui-lipan/examples/*.rs` binaries launch in `tui_lipan_desktop::run_with_props`.
const SHIM_LIB_RS: &str = r#"#![allow(unused_imports, dead_code)]

pub use tui_lipan_real::*;

pub mod prelude {
    pub use tui_lipan_real::prelude::*;
    pub use crate::{App, mockup};
}

#[macro_export]
macro_rules! mockup {
    ($title:expr, $body:expr) => {
        $crate::App::new()
            .title($title)
            .mount($crate::Mockup::new(move || { $body }.into()))
            .run()
    };
}

pub struct App {
    inner: tui_lipan_real::App,
    title: Option<String>,
}

impl From<App> for tui_lipan_real::App {
    fn from(app: App) -> Self {
        app.inner
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        Self {
            inner: tui_lipan_real::App::new(),
            title: None,
        }
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        let title = title.into();
        self.title = Some(title.clone());
        self.inner = self.inner.title(title);
        self
    }

    pub fn surface(mut self, mode: tui_lipan_real::SurfaceMode) -> Self {
        self.inner = self.inner.surface(mode);
        self
    }

    pub fn fullscreen(mut self) -> Self {
        self.inner = self.inner.fullscreen();
        self
    }

    pub fn inline_ephemeral(mut self, height: impl Into<tui_lipan_real::InlineHeight>) -> Self {
        self.inner = self.inner.inline_ephemeral(height);
        self
    }

    pub fn inline_transcript(mut self, height: impl Into<tui_lipan_real::InlineHeight>) -> Self {
        self.inner = self.inner.inline_transcript(height);
        self
    }

    pub fn mouse(mut self, enabled: bool) -> Self {
        self.inner = self.inner.mouse(enabled);
        self
    }

    pub fn require_utf8(mut self, required: bool) -> Self {
        self.inner = self.inner.require_utf8(required);
        self
    }

    pub fn scroll_wheel_multiplier(mut self, multiplier: u16) -> Self {
        self.inner = self.inner.scroll_wheel_multiplier(multiplier);
        self
    }

    pub fn theme(mut self, theme: tui_lipan_real::Theme) -> Self {
        self.inner = self.inner.theme(theme);
        self
    }

    pub fn background(mut self, background: impl Into<tui_lipan_real::ScreenBackground>) -> Self {
        self.inner = self.inner.background(background);
        self
    }

    pub fn toast_placement(mut self, placement: tui_lipan_real::ToastPlacement) -> Self {
        self.inner = self.inner.toast_placement(placement);
        self
    }

    pub fn toast_gap(mut self, gap: u16) -> Self {
        self.inner = self.inner.toast_gap(gap);
        self
    }

    pub fn toast_margin(mut self, margin: impl Into<tui_lipan_real::Padding>) -> Self {
        self.inner = self.inner.toast_margin(margin);
        self
    }

    pub fn clipboard_config(mut self, config: tui_lipan_real::ClipboardConfig) -> Self {
        self.inner = self.inner.clipboard_config(config);
        self
    }

    pub fn focus_policy(mut self, policy: tui_lipan_real::FocusPolicy) -> Self {
        self.inner = self.inner.focus_policy(policy);
        self
    }

    pub fn contrast_policy(mut self, policy: tui_lipan_real::ContrastPolicy) -> Self {
        self.inner = self.inner.contrast_policy(policy);
        self
    }

    pub fn host_background_hint(mut self, color: Option<tui_lipan_real::Color>) -> Self {
        self.inner = self.inner.host_background_hint(color);
        self
    }

    pub fn live_host_terminal_colors(mut self, enabled: bool) -> Self {
        self.inner = self.inner.live_host_terminal_colors(enabled);
        self
    }

    pub fn frame_rate(mut self, fps: u16) -> Self {
        self.inner = self.inner.frame_rate(fps);
        self
    }

    pub fn color_animation_frame_rate(mut self, fps: u16) -> Self {
        self.inner = self.inner.color_animation_frame_rate(fps);
        self
    }

    pub fn system_theme(mut self) -> Self {
        self.inner = self.inner.system_theme();
        self
    }

    pub fn mount<C>(self, component: C) -> DesktopMounted<C>
    where
        C: tui_lipan_real::Component + 'static,
        C::Properties: Default + 'static,
    {
        self.mount_with_props(component, C::Properties::default())
    }

    pub fn mount_with_props<C>(self, component: C, props: C::Properties) -> DesktopMounted<C>
    where
        C: tui_lipan_real::Component + 'static,
        C::Properties: 'static,
    {
        DesktopMounted {
            app: self.inner,
            component,
            props,
            title: self.title,
        }
    }
}

pub struct DesktopMounted<C: tui_lipan_real::Component> {
    app: tui_lipan_real::App,
    component: C,
    props: C::Properties,
    title: Option<String>,
}

impl<C: tui_lipan_real::Component + 'static> DesktopMounted<C>
where
    C::Properties: 'static,
{
    pub fn exit_view<F>(self, _view: F) -> Self
    where
        F: FnMut(&C, &tui_lipan_real::Context<C>) -> tui_lipan_real::Element + 'static,
    {
        self
    }

    pub fn run(self) -> tui_lipan_real::Result<()> {
        let mut options = tui_lipan_desktop::DesktopOptions::default();
        if let Some(title) = self.title {
            options = options.with_title(title);
        }
        if let Ok(fonts) = std::env::var("TUI_LIPAN_GALLERY_FONTS") {
            let families: Vec<String> = fonts
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            if !families.is_empty() {
                options.font.families = families;
            }
        }
        if let Ok(size) = std::env::var("TUI_LIPAN_GALLERY_FONT_SIZE")
            && let Ok(px) = size.parse::<f32>()
            && px.is_finite()
            && px > 0.0
        {
            options.font.size = tui_lipan_desktop::LogicalPx(px);
        }
        if let Ok(grid) = std::env::var("TUI_LIPAN_GALLERY_GRID")
            && let Some((cols, rows)) = grid.split_once('x')
            && let (Ok(c), Ok(r)) = (cols.parse::<u16>(), rows.parse::<u16>())
        {
            options = options.with_cells(c, r);
        }
        if let Ok(theme) = std::env::var("TUI_LIPAN_GALLERY_THEME") {
            match theme.as_str() {
                "light" => options = options.with_theme(tui_lipan_desktop::ColorScheme::Light),
                "dark" => options = options.with_theme(tui_lipan_desktop::ColorScheme::Dark),
                _ => {}
            }
        }
        if let Ok(opacity) = std::env::var("TUI_LIPAN_GALLERY_BG_OPACITY")
            && let Ok(value) = opacity.parse::<f32>()
        {
            options = options.with_background_opacity(value);
        }
        if let Ok(cells) = std::env::var("TUI_LIPAN_GALLERY_TRANSLUCENT_CELLS") {
            let cells = match cells.trim() {
                "surfaces" => tui_lipan_desktop::TranslucentCells::Surfaces,
                "all" => tui_lipan_desktop::TranslucentCells::All,
                _ => tui_lipan_desktop::TranslucentCells::WindowBackground,
            };
            options = options.with_translucent_cells(cells);
        }
        if let Ok(padding) = std::env::var("TUI_LIPAN_GALLERY_WINDOW_PADDING")
            && let Some((horizontal, vertical)) = padding
                .split_once('x')
                .and_then(|(h, v)| Some((h.parse::<u16>().ok()?, v.parse::<u16>().ok()?)))
        {
            options = options.with_window_padding(horizontal, vertical);
        }
        if let Some(capture) = tui_lipan_desktop::CaptureOptions::from_env() {
            options = options.with_capture(capture);
        }
        if let Ok(metrics) = std::env::var("TUI_LIPAN_DESKTOP_METRICS")
            && !metrics.is_empty()
        {
            options = options.with_metrics(metrics);
        }
        tui_lipan_desktop::run_with_props(self.app, self.component, self.props, options)
            .map_err(|err| tui_lipan_real::Error::Io(std::io::Error::other(err.to_string())))
    }
}
"#;
