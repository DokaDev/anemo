use super::{Dots, Part, art, bit};
use crate::spin::BLADES;

fn dots(grid: &[Vec<Dots>]) -> Vec<u8> {
    grid.iter().flatten().map(|d| d.all()).collect()
}

/// The dots on in `a` or `b` but not both, as a part of all the dots on in either.
fn difference(a: &[Vec<Dots>], b: &[Vec<Dots>]) -> f64 {
    let (a, b) = (dots(a), dots(b));
    let differ: u32 = a.iter().zip(&b).map(|(x, y)| (x ^ y).count_ones()).sum();
    let either: u32 = a.iter().zip(&b).map(|(x, y)| (x | y).count_ones()).sum();
    f64::from(differ) / f64::from(either.max(1))
}

fn picture(grid: &[Vec<Dots>]) -> String {
    grid.iter().map(|row| row.iter().map(|d| d.symbol()).collect::<String>()).collect::<Vec<_>>().join("\n")
}

#[test]
fn the_bits_are_braille_bits() {
    // Left column top to bottom, then the right: dots 1, 2, 3, 7 and 4, 5, 6, 8.
    let left: Vec<u8> = (0..4).map(|y| bit(0, y)).collect();
    let right: Vec<u8> = (0..4).map(|y| bit(1, y)).collect();
    assert_eq!(left, [0x01, 0x02, 0x04, 0x40]);
    assert_eq!(right, [0x08, 0x10, 0x20, 0x80]);
}

#[test]
fn a_blank_cell_is_a_space_and_a_full_one_is_braille() {
    assert_eq!(Dots::default().symbol(), ' ');
    assert_eq!(Dots { blade: 0xff, hub: 0, ring: 0 }.symbol(), '⣿');
    assert_eq!(Dots { blade: 0x01, hub: 0x08, ring: 0 }.symbol(), '⠉');
}

#[test]
fn the_drawing_is_the_size_asked_for() {
    for (cols, rows) in [(8, 4), (18, 9), (20, 9), (40, 6), (1, 1), (0, 0)] {
        let grid = art(cols, rows, 0.3);
        assert_eq!(grid.len(), rows);
        assert!(grid.iter().all(|row| row.len() == cols), "{cols}×{rows}");
    }
}

#[test]
fn it_has_a_hub_blades_and_a_ring() {
    let grid = art(18, 9, 0.0);
    let parts = |f: fn(&Dots) -> u8| grid.iter().flatten().map(|d| f(d).count_ones()).sum::<u32>();
    let (blade, hub, ring) = (parts(|d| d.blade), parts(|d| d.hub), parts(|d| d.ring));
    assert!(hub > 0 && blade > hub && ring > 0, "blade {blade}, hub {hub}, ring {ring}\n{}", picture(&grid));
    // The hub is in the middle.
    assert_ne!(grid[4][8].hub | grid[4][9].hub, 0, "{}", picture(&grid));
    // The corners are outside the ring.
    for (r, c) in [(0, 0), (0, 17), (8, 0), (8, 17)] {
        assert_eq!(grid[r][c].all(), 0, "corner {r},{c}\n{}", picture(&grid));
    }
}

/// The dots of one part of a drawing, as dot columns and rows.
fn part_dots(grid: &[Vec<Dots>], part: fn(&Dots) -> u8) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (r, row) in grid.iter().enumerate() {
        for (c, d) in row.iter().enumerate() {
            for y in 0..4 {
                for x in 0..2 {
                    if part(d) & bit(x, y) != 0 {
                        out.push((c * 2 + x, r * 4 + y));
                    }
                }
            }
        }
    }
    out
}

#[test]
fn the_ring_is_whole() {
    for (cols, rows) in [(18, 9), (12, 6), (9, 5), (8, 4)] {
        let grid = art(cols, rows, 0.0);
        let ring = part_dots(&grid, |d| d.ring);
        // One piece: every ring dot reaches every other through touching ring dots.
        let set: std::collections::HashSet<_> = ring.iter().copied().collect();
        let mut seen = std::collections::HashSet::from([ring[0]]);
        let mut todo = vec![ring[0]];
        while let Some((x, y)) = todo.pop() {
            for (dx, dy) in [(-1, -1), (-1, 0), (-1, 1), (0, -1), (0, 1), (1, -1), (1, 0), (1, 1)] {
                let next = (x.wrapping_add_signed(dx), y.wrapping_add_signed(dy));
                if set.contains(&next) && seen.insert(next) {
                    todo.push(next);
                }
            }
        }
        assert_eq!(seen.len(), ring.len(), "{cols}×{rows}: the ring is in pieces\n{}", picture(&grid));
        // It goes all the way round: every row and every column of the circle meets it on
        // both sides of the centre.
        let (width, height) = (cols * 2, rows * 4);
        let size = width.min(height);
        let (x0, y0) = ((width - size) / 2, (height - size) / 2);
        let (cx, cy) = (width / 2, height / 2);
        for y in y0 + 1..y0 + size - 1 {
            assert!(ring.iter().any(|&(x, ry)| ry == y && x < cx), "{cols}×{rows}: row {y} left\n{}", picture(&grid));
            assert!(ring.iter().any(|&(x, ry)| ry == y && x >= cx), "{cols}×{rows}: row {y} right\n{}", picture(&grid));
        }
        for x in x0 + 1..x0 + size - 1 {
            assert!(ring.iter().any(|&(rx, y)| rx == x && y < cy), "{cols}×{rows}: column {x} top\n{}", picture(&grid));
            assert!(
                ring.iter().any(|&(rx, y)| rx == x && y >= cy),
                "{cols}×{rows}: column {x} bottom\n{}",
                picture(&grid)
            );
        }
    }
}

#[test]
fn it_turns() {
    let a = art(18, 9, 0.0);
    let b = art(18, 9, 0.05);
    assert!(difference(&a, &b) > 0.2, "{}\n\n{}", picture(&a), picture(&b));
}

#[test]
fn a_blade_further_on_it_looks_the_same() {
    // Turned by one blade's pitch, the drawing is the same but for a dot rounded the other way.
    for turn in [0.0, 0.13, 0.5] {
        let a = art(18, 9, turn);
        let b = art(18, 9, turn + 1.0 / f64::from(BLADES));
        assert!(difference(&a, &b) < 0.03, "{turn}\n{}\n\n{}", picture(&a), picture(&b));
    }
}

#[test]
fn a_whole_turn_is_the_same_drawing() {
    let a = art(18, 9, 0.21);
    let b = art(18, 9, 1.21);
    assert!(difference(&a, &b) < 0.01);
}

/// The blade dots of a drawing, as dot columns and rows.
fn blade_dots(grid: &[Vec<Dots>]) -> Vec<(usize, usize)> {
    part_dots(grid, |d| d.blade)
}

#[test]
fn it_turns_clockwise() {
    // Turning the later drawing back by the same angle lands its blades on the earlier one's
    // when it turned clockwise, and mostly off them the other way.
    let (cols, rows, step) = (18usize, 9usize, 0.04);
    let (a, b) = (art(cols, rows, 0.1), art(cols, rows, 0.1 + step));
    let on_a: std::collections::HashSet<_> = blade_dots(&a).into_iter().collect();
    let (cx, cy) = ((cols * 2) as f64 / 2.0 - 0.5, (rows * 4) as f64 / 2.0 - 0.5);
    let landing = |angle: f64| {
        blade_dots(&b)
            .into_iter()
            .filter(|&(x, y)| {
                // Upward y, so a positive angle turns counterclockwise on screen.
                let (dx, dy) = (x as f64 - cx, cy - y as f64);
                let (rx, ry) = (dx * angle.cos() - dy * angle.sin(), dx * angle.sin() + dy * angle.cos());
                let (x, y) = ((cx + rx).round(), (cy - ry).round());
                x >= 0.0 && y >= 0.0 && on_a.contains(&(x as usize, y as usize))
            })
            .count()
    };
    let back = step * std::f64::consts::TAU;
    let (undo_clockwise, undo_counter) = (landing(back), landing(-back));
    assert!(undo_clockwise > undo_counter * 2, "{undo_clockwise} vs {undo_counter}");
}

#[test]
fn a_wide_space_draws_a_round_fan_in_its_middle() {
    let grid = art(40, 6, 0.0);
    let used: Vec<usize> = (0..40).filter(|c| grid.iter().any(|row| row[*c].all() != 0)).collect();
    let (first, last) = (used[0], used[used.len() - 1]);
    // 6 rows are 24 dots high: a circle 12 columns wide, in the middle of 40.
    assert!((14..=15).contains(&first) && (24..=25).contains(&last), "{first}..{last}\n{}", picture(&grid));
}

#[test]
fn the_still_parts_win_a_cell_they_share_with_a_blade() {
    assert_eq!(Dots { blade: 0x01, hub: 0, ring: 0x02 }.part(), Some(Part::Ring));
    assert_eq!(Dots { blade: 0x01, hub: 0x02, ring: 0 }.part(), Some(Part::Hub));
    assert_eq!(Dots { blade: 0x01, hub: 0, ring: 0 }.part(), Some(Part::Blade));
    assert_eq!(Dots::default().part(), None);
}

#[test]
fn the_ring_and_hub_cells_stay_put_as_it_turns() {
    // Whatever the blades do, the cells coloured as ring or hub are the same at every turn.
    for (cols, rows) in [(18, 9), (12, 6), (9, 5)] {
        let still = |turn: f64| -> Vec<Option<Part>> {
            art(cols, rows, turn).iter().flatten().map(|d| d.part().filter(|p| *p != Part::Blade)).collect()
        };
        let first = still(0.0);
        for step in 1..20 {
            assert_eq!(still(f64::from(step) * 0.063), first, "{cols}×{rows} at step {step}");
        }
    }
}
