//! What a translated frame changed, for the way from Studio back to the app. The app still has the
//! frame it gave out, and handing nine megabytes from a page to the program takes WebView2 a tenth
//! of a second and more.
//!
//! The number of changed tiles, their indices from the top left row by row, both as little-endian
//! u32, and then the RGBA pixels of each. Tiles at the right and bottom edge are as large as fits.

/// Side of a tile in pixels.
const TILE: usize = 32;

fn sized(rgba: &[u8], width: usize, height: usize) -> bool {
    width > 0
        && height > 0
        && width.checked_mul(height).and_then(|n| n.checked_mul(4)) == Some(rgba.len())
}

/// The bytes of each row of a tile, as ranges of the picture's.
fn rows(tile: usize, width: usize, height: usize) -> impl Iterator<Item = std::ops::Range<usize>> {
    let across = width.div_ceil(TILE);
    let (left, top) = (tile % across * TILE, tile / across * TILE);
    let right = (left + TILE).min(width);
    (top..(top + TILE).min(height)).map(move |y| (y * width + left) * 4..(y * width + right) * 4)
}

/// None when the pictures do not have this size.
pub fn pack(before: &[u8], after: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    if !sized(before, width, height) || before.len() != after.len() {
        return None;
    }
    let tiles = width.div_ceil(TILE) * height.div_ceil(TILE);
    let changed: Vec<usize> = (0..tiles)
        .filter(|&tile| rows(tile, width, height).any(|row| before[row.clone()] != after[row]))
        .collect();
    let mut out = Vec::with_capacity(4 + changed.len() * (4 + TILE * TILE * 4));
    out.extend_from_slice(&(changed.len() as u32).to_le_bytes());
    for &tile in &changed {
        out.extend_from_slice(&(tile as u32).to_le_bytes());
    }
    for row in changed.iter().flat_map(|&tile| rows(tile, width, height)) {
        out.extend_from_slice(&after[row]);
    }
    Some(out)
}

/// Makes the picture before into the one after. False, with the picture in an unknown state, when
/// the changes do not fit it.
pub fn apply(picture: &mut [u8], width: usize, height: usize, changes: &[u8]) -> bool {
    let number = |bytes: &[u8]| Some(u32::from_le_bytes(bytes.try_into().ok()?) as usize);
    let Some((count, rest)) = changes.split_at_checked(4) else {
        return false;
    };
    let tiles = width.div_ceil(TILE) * height.div_ceil(TILE);
    let count = number(count).filter(|&count| count <= tiles);
    let lists = count.and_then(|count| rest.split_at_checked(count * 4));
    let Some((list, mut pixels)) = lists.filter(|_| sized(picture, width, height)) else {
        return false;
    };
    for tile in list.chunks(4).map(number) {
        let Some(tile) = tile.filter(|&tile| tile < tiles) else {
            return false;
        };
        for row in rows(tile, width, height) {
            let Some((new, rest)) = pixels.split_at_checked(row.len()) else {
                return false;
            };
            picture[row].copy_from_slice(new);
            pixels = rest;
        }
    }
    pixels.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (usize, usize) = (70, 45);

    fn picture() -> Vec<u8> {
        (0..SIZE.0 * SIZE.1 * 4).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn only_changed_tiles_travel_and_give_the_same_picture() {
        let (width, height) = SIZE;
        let before = picture();
        let mut after = before.clone();
        // In the first tile, and in the last one, which is 6 wide and 13 high.
        after[0] ^= 1;
        *after.last_mut().unwrap() ^= 1;
        let changes = pack(&before, &after, width, height).unwrap();
        assert_eq!(changes.len(), 4 + 2 * 4 + (32 * 32 + 6 * 13) * 4);
        let mut shown = before.clone();
        assert!(apply(&mut shown, width, height, &changes));
        assert!(shown == after);
        assert_eq!(pack(&before, &before, width, height).unwrap(), [0; 4]);
        assert!(apply(&mut shown, width, height, &[0; 4]));
        assert!(shown == after);
    }

    #[test]
    fn changes_that_do_not_fit_are_refused() {
        let (width, height) = SIZE;
        let before = picture();
        let after = vec![7; before.len()];
        let changes = pack(&before, &after, width, height).unwrap();
        for bad in [
            &changes[..changes.len() - 1],
            &[changes.as_slice(), &[0]].concat(),
            &[],
            &[1, 0, 0, 0, 6, 0, 0, 0],
            &[255; 8],
        ] {
            assert!(!apply(&mut before.clone(), width, height, bad));
        }
        assert!(!apply(&mut before.clone(), width + 1, height, &changes));
        assert_eq!(pack(&before, &after[4..], width, height), None);
    }
}
