//! Conservative reuse for a live reading preview, never for an exported page.

fn valid(data: &[u8], w: usize, h: usize) -> bool {
    w != 0 && h != 0 && w.checked_mul(h).and_then(|n| n.checked_mul(4)) == Some(data.len())
}

/// Previous row `d` is now at the top. Reject uncertain shifts: an overlay
/// aligned to the wrong speech bubble is worse than another OCR pass.
pub fn displacement(old: &[u8], new: &[u8], w: usize, h: usize) -> Option<i32> {
    if !valid(old, w, h) || old.len() != new.len() || w < 48 || !(96..=16384).contains(&h) {
        return None;
    }
    if old == new {
        return Some(0);
    }
    // Use sampled rows to rule out most offsets before verifying the full
    // overlap. Restrict reuse to at least one third of the window.
    let sample = |data: &[u8]| {
        data.chunks_exact(w * 4)
            .map(|row| {
                let mut hash = 0u32;
                let mut range = (255, 0);
                for x in (w / 32..w - w / 32).step_by(w / 32) {
                    let green = row[4 * x + 1];
                    range = (range.0.min(green), range.1.max(green));
                    hash = hash.wrapping_mul(16777619) ^ u32::from(green);
                }
                (hash, range.1 - range.0 > 32)
            })
            .collect::<Vec<_>>()
    };
    let (a, b) = (sample(old), sample(new));
    let limit = (h * 2 / 3) as i32;
    let mut matched = None;
    for d in -limit..=limit {
        let (start, dest) = (d.max(0) as usize, (-d).max(0) as usize);
        let len = h - start - dest;
        let mut detail = 0;
        let agree = (0..len).step_by((len / 80).max(1)).all(|i| {
            detail += usize::from(a[start + i].1);
            a[start + i].0 == b[dest + i].0
        });
        if !agree || detail < 5 {
            continue;
        }
        let rows = |y| y * (4 * w)..(y + len) * (4 * w);
        if old[rows(start)] == new[rows(dest)] {
            if matched.is_some() {
                return None;
            }
            matched = Some(d);
        }
    }
    matched
}

/// A line that is still there this far outside the box is no part of its
/// lettering, which may touch the edge of the box or stick out a little.
const REACH: usize = 5;
/// How far a channel may be from the paper before the pixel counts as drawn.
const DRAWN: u8 = 48;

/// Which pixels of the box lie inside its balloon. The corners of a box often
/// reach over the outline: a drawn line that comes in from outside is kept, and
/// so is all that lies behind it. None when such a line runs through the
/// middle, as it does with lettering on a drawing.
fn inside(
    source: &[u8],
    w: usize,
    h: usize,
    [l, t, r, b]: [usize; 4],
    paper: [u8; 3],
) -> Option<Vec<bool>> {
    let (left, top) = (l.saturating_sub(REACH), t.saturating_sub(REACH));
    let (right, bottom) = ((r + REACH).min(w), (b + REACH).min(h));
    let (width, height) = (right - left, bottom - top);
    let drawn = |x: usize, y: usize| {
        let i = ((top + y) * w + left + x) * 4;
        (0..3).any(|c| source[i + c].abs_diff(paper[c]) > DRAWN)
    };
    // The sides of the picture itself are no outside: a glyph may be cut there.
    let outside = |x: usize, y: usize| {
        (left + x + REACH == l)
            || (top + y + REACH == t)
            || (left + x + 1 == r + REACH)
            || (top + y + 1 == b + REACH)
    };
    let around = |at: usize| {
        let (x, y) = (at % width, at / width);
        (y.saturating_sub(1)..(y + 2).min(height))
            .flat_map(move |v| (x.saturating_sub(1)..(x + 2).min(width)).map(move |u| (u, v)))
    };
    let mut line = vec![false; width * height];
    let mut next: Vec<usize> = (0..width * height)
        .filter(|at| outside(at % width, at / width) && drawn(at % width, at / width))
        .collect();
    next.iter().for_each(|&at| line[at] = true);
    while let Some(at) = next.pop() {
        for (x, y) in around(at) {
            let to = y * width + x;
            if !line[to] && drawn(x, y) {
                line[to] = true;
                next.push(to);
            }
        }
    }
    // From the middle half of the box to wherever no line is in the way.
    let (cols, rows) = (r - l, b - t);
    let middle_x = l - left + cols / 4..l - left + cols - cols / 4;
    let middle_y = t - top + rows / 4..t - top + rows - rows / 4;
    let mut found = vec![false; width * height];
    for y in middle_y {
        for x in middle_x.clone() {
            if line[y * width + x] {
                return None;
            }
            found[y * width + x] = true;
            next.push(y * width + x);
        }
    }
    while let Some(at) = next.pop() {
        let (x, y) = (at % width, at / width);
        for (dx, dy) in [(0, 1), (1, 0), (1, 2), (2, 1)] {
            let (Some(u), Some(v)) = ((x + dx).checked_sub(1), (y + dy).checked_sub(1)) else {
                continue;
            };
            if u < width && v < height && !line[v * width + u] && !found[v * width + u] {
                found[v * width + u] = true;
                next.push(v * width + u);
            }
        }
    }
    Some(
        (t..b)
            .flat_map(|y| (l..r).map(move |x| (y - top) * width + x - left))
            // The soft edge of the line stays as well.
            .map(|at| found[at] && !around(at).any(|(x, y)| line[y * width + x]))
            .collect(),
    )
}

/// Paint only the selected text box, and of that what lies in the balloon. Sample the surrounding ring, not the
/// lettering itself. Medians resist isolated ink and panel lines.
pub fn paper(source: &[u8], overlay: &mut [u8], w: usize, h: usize, bounds: [usize; 4]) -> bool {
    let [l, t, r, b] = bounds;
    if !valid(source, w, h) || source.len() != overlay.len() || l >= r || t >= b || r > w || b > h {
        return false;
    }
    let mut counts = [[0usize; 256]; 3];
    let mut n = 0;
    for y in t.saturating_sub(2)..(b + 2).min(h) {
        let outer = y < t || y >= b;
        for x in l.saturating_sub(2)..(r + 2).min(w) {
            if !outer && (l..r).contains(&x) {
                continue;
            }
            let i = (y * w + x) * 4;
            for c in 0..3 {
                counts[c][source[i + c] as usize] += 1;
            }
            n += 1;
        }
    }
    if n == 0 {
        return false;
    }
    let [red, green, blue] = counts.map(|hist| {
        let mut total = 0;
        hist.iter()
            .position(|v| {
                total += v;
                total > n / 2
            })
            .unwrap_or(0) as u8
    });
    let inside = inside(source, w, h, bounds, [red, green, blue]);
    for y in t..b {
        let row = overlay[(y * w + l) * 4..(y * w + r) * 4]
            .as_chunks_mut::<4>()
            .0;
        for (x, px) in row.iter_mut().enumerate() {
            if inside.as_ref().is_none_or(|it| it[(y - t) * (r - l) + x]) {
                px.copy_from_slice(&[red, green, blue, 255]);
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reuse_requires_an_unambiguous_pixel_match_in_both_directions() {
        let row = 80 * 4;
        let mut data = vec![0u8; 200 * row];
        for (i, pixel) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            pixel[1] = ((i % 80) * 7 + i / 80) as u8;
        }
        let a = &data[..160 * row];
        let b = &data[40 * row..];
        assert_eq!(displacement(a, b, 80, 160), Some(40));
        assert_eq!(displacement(b, a, 80, 160), Some(-40));
        assert_eq!(displacement(a, a, 80, 160), Some(0));
        let mut edited = b.to_vec();
        edited[50 * row + 4] ^= 1;
        assert_eq!(displacement(a, &edited, 80, 160), None);
        let repeated = data[..row * 7].repeat(24);
        assert_eq!(
            displacement(&repeated[..160 * row], &repeated[row * 8..], 80, 160),
            None
        );
        assert_eq!(displacement(a, b, 0, 160), None);
    }
    #[test]
    fn fast_paper_preserves_unselected_pixels_and_samples_colour() {
        let mut src = [244, 180, 120, 255].repeat(100);
        src[4 * 44..4 * 46].fill(0);
        let mut layer = vec![0; 400];
        assert!(paper(&src, &mut layer, 10, 10, [3, 3, 7, 7]));
        assert_eq!(&layer[4 * 44..4 * 45], &[244, 180, 120, 255]);
        assert_eq!(
            layer
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] != 0)
                .count(),
            16
        );
        assert!(!paper(&src, &mut layer, 10, 10, [0, 0, 11, 10]));
    }

    /// A round balloon on a black page with a word in it, and what is painted
    /// of the box around the word.
    fn balloon(also: impl Fn(usize, usize) -> bool) -> (Vec<u8>, Vec<bool>) {
        let (side, box_) = (120, [24, 24, 96, 96]);
        let mut page = Vec::new();
        for (y, x) in (0..side).flat_map(|y| (0..side).map(move |x| (y, x))) {
            let far = (x as f64 - 60.0).hypot(y as f64 - 60.0);
            let word = (24..96).contains(&x) && (56..64).contains(&y) && x % 8 < 4;
            let dark = far > 46.0 || word || also(x, y);
            page.extend(if dark {
                [0, 0, 0, 255]
            } else {
                [250, 250, 250, 255]
            });
        }
        let mut layer = vec![0; page.len()];
        assert!(paper(&page, &mut layer, side, side, box_));
        let painted = layer.as_chunks::<4>().0.iter().map(|p| p[3] != 0);
        (page, painted.collect())
    }

    #[test]
    fn fast_paper_stays_inside_the_balloon() {
        let (_, painted) = balloon(|_, _| false);
        let at = |x: usize, y: usize| painted[y * 120 + x];
        // The corners of the box are outside.
        assert!(
            ![(24, 24), (95, 24), (24, 95), (95, 95)]
                .map(|(x, y)| at(x, y))
                .contains(&true)
        );
        // The word is covered, up to the edge of the box that it touches.
        assert!((24..96).all(|x| (56..64).all(|y| at(x, y))));
        assert!(at(60, 24) && at(60, 95));
    }

    #[test]
    fn fast_paper_covers_the_whole_box_on_a_drawing() {
        // A line through the middle: the lettering may hang on it.
        let (_, painted) = balloon(|x, y| x.abs_diff(y) < 2);
        assert_eq!(painted.iter().filter(|p| **p).count(), 72 * 72);
    }
}
