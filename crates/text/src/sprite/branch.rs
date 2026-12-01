//! Git graph characters in the private-use range used by Ghostty and git-branchless.

use super::{
    box_drawing,
    mask::{Mask, centered},
};

// Four arc quadrants in clockwise order from top-left, then straight vertical and horizontal.
const TRACKS: [u8; 30] = [
    32, 16, 0, 0, 0, 0, 4, 8, 2, 1, 18, 20, 6, 17, 24, 9, 40, 36, 12, 33, 34, 3, 19, 28, 41, 38,
    21, 26, 37, 42,
];

pub(super) fn draw(mask: &mut Mask, cp: u32) {
    match cp {
        0xF5D2..=0xF5D5 => fading_line(mask, cp),
        0xF5D0..=0xF5ED => tracks(mask, cp),
        _ => node(mask, cp),
    }
}

fn tracks(mask: &mut Mask, cp: u32) {
    let bits = TRACKS[(cp - 0xF5D0) as usize];
    let vertical = u8::from(bits & 16 != 0);
    let horizontal = u8::from(bits & 32 != 0);
    box_drawing::arms(mask, [vertical, horizontal, vertical, horizontal]);
    for (bit, [right, down]) in [[false, false], [true, false], [true, true], [false, true]]
        .into_iter()
        .enumerate()
    {
        if bits & (1 << bit) != 0 {
            box_drawing::arc(mask, right, down);
        }
    }
}

fn fading_line(mask: &mut Mask, cp: u32) {
    let horizontal = cp <= 0xF5D3;
    let reverse = cp & 1 != 0;
    let [width, height] = [mask.size.width, mask.size.height];
    let [along, cross] = if horizontal {
        [width, height]
    } else {
        [height, width]
    };
    let band = centered(cross, mask.thickness);
    for step in 0..along {
        let distance = if reverse { step } else { along - 1 - step };
        let coverage =
            u8::try_from(u64::from(distance) * 255 / u64::from((along - 1).max(1))).unwrap_or(255);
        let stripe = [step, step + 1];
        let [x, y] = if horizontal {
            [stripe, band]
        } else {
            [band, stripe]
        };
        mask.rect(x, y, if along == 1 { 255 } else { coverage });
    }
}

fn node(mask: &mut Mask, cp: u32) {
    // Each pattern has a filled and hollow variant. Bits are up, right, down, left.
    const ARMS: [u8; 16] = [0, 2, 8, 10, 4, 1, 5, 6, 12, 3, 9, 7, 13, 14, 11, 15];
    let bits = ARMS[((cp - 0xF5EE) / 2) as usize];
    let [width, height] = mask.dimensions();
    let [cx, cy] = mask.center();
    let radius = cx.min(width - cx).min(cy).min(height - cy);
    // Leave room for a full pixel of the connecting arm at the edge.
    let radius = if bits != 0 && radius >= 2.0 {
        radius - 1.0
    } else {
        radius
    };
    let thickness = f64::from(mask.thickness);
    let inner = if cp & 1 == 0 {
        0.0
    } else {
        (radius - thickness).max(0.0)
    };
    let [x0, x1] = centered(mask.size.width, mask.thickness).map(f64::from);
    let [y0, y1] = centered(mask.size.height, mask.thickness).map(f64::from);
    let reaches = [
        cy - radius + thickness / 2.0,
        cx + radius - thickness / 2.0,
        cy + radius - thickness / 2.0,
        cx - radius + thickness / 2.0,
    ];
    mask.sample(|x, y| {
        let distance = (x - cx).hypot(y - cy);
        let along_arms = [
            (x0..x1).contains(&x) && y <= reaches[0],
            (y0..y1).contains(&y) && x >= reaches[1],
            (x0..x1).contains(&x) && y >= reaches[2],
            (y0..y1).contains(&y) && x <= reaches[3],
        ];
        (inner..=radius).contains(&distance)
            || along_arms
                .into_iter()
                .enumerate()
                .any(|(i, hit)| hit && bits & (1 << i) != 0)
    });
}
