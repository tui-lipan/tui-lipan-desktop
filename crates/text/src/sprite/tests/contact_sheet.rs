use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;

use super::{metrics, rasterize_sprite, sprite_supported};

const JOIN_ROWS: &[&str] = &[
    "┌────────┬──────╥──────┐   ╭──────╮   ┏━━━━━━━┓   ╔═══════╗",
    "│        │      ║      │   │╭────╮│   ┃ ╲   ╱ ┃   ║ ┃ ╿ │ ║",
    "├────────┼━━━━━━╋──────┤   ││    ││   ┣━ ╳ ╳ ━┫   ╠═╣ ╏ ║ ╣",
    "│        │      ║      │   │╰────╯│   ┃ ╱   ╲ ┃   ║ ╿ │ ╿ ║",
    "└────────┴──────╨──────┘   ╰──────╯   ┗━━━━━━━┛   ╚═══════╝",
    "┄┄┄┄┄┄┄┄┄┄  ┅┅┅┅┅┅┅┅┅┅  ┈┈┈┈┈┈┈┈┈┈  ┉┉┉┉┉┉┉┉┉┉  ╌╌╌╌╌╌╌╌╌╌",
    "███ ███ ███ ███       ◢◣◤◥ ◸◹◺◿   ",
    "▀▀▀▄▄▄  ▌▐▌▐▌▐  ▙▟▛▜   ░░▒▒▓▓   ⠁⠂⠄⡀⠈⠐⠠⢀   ⣷⣶⣦⣤⣄⣀",
    "🭬🭭🭮🭯 🮚🮛 🭨🭩🭪🭫 🮕🮕🮖🮖 🮘🮘🮙🮙 🮠🮡🮢🮣 🮨🮩🮮 🮽🮾🮿",
    "🯨🯩🯪🯫 🯬🯭🯮🯯 🯤🯥🯦🯧 𜰵𜰶 𜸋𜸌 𜰯𜺏 𜸀𜸁    ",
];

const FAMILIES: &[(u32, u32)] = &[
    (0x2500, 0x259F),
    (0x25E2, 0x25FF),
    (0x2800, 0x28FF),
    (0xE0B0, 0xE0D4),
    (0xF5D0, 0xF60D),
    (0x1FB00, 0x1FBFF),
    (0x1CC00, 0x1CEBF),
];

#[test]
#[ignore = "writes visual evidence on demand"]
fn sprite_contact_sheets() -> std::io::Result<()> {
    let output = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../captures");
    fs::create_dir_all(&output)?;
    fs::write(output.join("sprite-joins.txt"), JOIN_ROWS.join("\n") + "\n")?;
    let joins: Vec<Vec<char>> = JOIN_ROWS
        .iter()
        .map(|line| line.chars().collect())
        .collect();
    let mut families = Vec::new();
    for &(first, last) in FAMILIES {
        let glyphs: Vec<_> = (first..=last)
            .filter_map(char::from_u32)
            .filter(|&ch| sprite_supported(ch))
            .collect();
        families.extend(glyphs.chunks(32).map(<[char]>::to_vec));
        families.push(Vec::new());
    }
    for (width, height, thickness) in [
        (7, 13, 1),
        (9, 17, 1),
        (11, 25, 1),
        (14, 26, 2),
        (21, 39, 3),
    ] {
        write_sheet(
            &output.join(format!("sprite-joins-{width}x{height}.pgm")),
            &joins,
            width,
            height,
            thickness,
        )?;
        write_sheet(
            &output.join(format!("sprites-{width}x{height}.pgm")),
            &families,
            width,
            height,
            thickness,
        )?;
    }
    Ok(())
}

fn write_sheet(
    path: &Path,
    rows: &[Vec<char>],
    width: u32,
    height: u32,
    thickness: u32,
) -> std::io::Result<()> {
    let metrics = metrics(width, height, thickness);
    let stride = rows.iter().map(Vec::len).max().unwrap_or_default() * width as usize;
    let sheet_height = rows.len() * height as usize;
    let mut sheet = vec![0; sheet_height * stride];
    for (row, glyphs) in rows.iter().enumerate() {
        for (col, &ch) in glyphs.iter().enumerate() {
            if let Some(image) = rasterize_sprite(ch, 1, &metrics) {
                for (y, line) in image.pixels.chunks_exact(width as usize).enumerate() {
                    let start = (row * height as usize + y) * stride + col * width as usize;
                    sheet[start..start + width as usize].copy_from_slice(line);
                }
            }
        }
    }
    let mut file = BufWriter::new(fs::File::create(path)?);
    write!(file, "P5\n{stride} {sheet_height}\n255\n")?;
    file.write_all(&sheet)
}
