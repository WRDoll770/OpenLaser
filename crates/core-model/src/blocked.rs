use crate::Point;

/// Rows and columns of the field of a scanner.
const CELLS: usize = 256;
const CELL: f32 = 2.0 / CELLS as f32;

/// Part of a scanner's field that stays dark, as a fine grid. Any number of zones
/// can be added; checking a point then takes no longer than with a single one.
#[derive(Clone, PartialEq, Eq)]
pub struct BlockedArea {
    /// One bit per cell, the lowest row and the leftmost column first.
    rows: Box<[[u64; CELLS / 64]; CELLS]>,
}

impl Default for BlockedArea {
    /// Nothing is blocked.
    fn default() -> Self {
        Self {
            rows: Box::new([[0; CELLS / 64]; CELLS]),
        }
    }
}

impl std::fmt::Debug for BlockedArea {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BlockedArea({:.3})", self.share())
    }
}

impl BlockedArea {
    pub const CELLS: usize = CELLS;

    pub fn everything() -> Self {
        Self {
            rows: Box::new([[u64::MAX; CELLS / 64]; CELLS]),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rows.iter().flatten().all(|bits| *bits == 0)
    }

    /// How much of the field is blocked, from 0 to 1.
    pub fn share(&self) -> f32 {
        let blocked: u32 = self.rows.iter().flatten().map(|b| b.count_ones()).sum();
        blocked as f32 / (CELLS * CELLS) as f32
    }

    /// Blocks everything between two columns of one row, both included, and all
    /// cells next to them: [`Self::crosses`] relies on that border.
    pub fn block(&mut self, row: usize, columns: (usize, usize)) {
        let (first, last) = (columns.0.saturating_sub(1), (columns.1 + 1).min(CELLS - 1));
        for row in row.saturating_sub(1)..=(row + 1).min(CELLS - 1) {
            for (word, bits) in self.rows[row].iter_mut().enumerate() {
                let (from, to) = (first.max(word * 64), last.min(word * 64 + 63));
                if from <= to {
                    *bits |= (u64::MAX >> (63 - (to - from))) << (from % 64);
                }
            }
        }
    }

    pub fn is_blocked(&self, row: usize, column: usize) -> bool {
        self.rows[row][column / 64] & (1 << (column % 64)) != 0
    }

    /// The cell a point lies in, as row and column. Points outside of the field
    /// count to its edge.
    pub fn cell(p: Point) -> (usize, usize) {
        let index = |v: f32| (((v + 1.0) / CELL) as usize).min(CELLS - 1);
        (index(p.y), index(p.x))
    }

    /// Whether the straight way between two points touches anything that was
    /// blocked. Allocation-free.
    pub fn crosses(&self, a: Point, b: Point) -> bool {
        // No place on the way is more than half a cell away from one of the
        // points looked at, so it is at most in the cell next to it. The border
        // around everything blocked makes up for that.
        let longest = (b.x - a.x).abs().max((b.y - a.y).abs());
        let steps = (longest / CELL).ceil().clamp(1.0, 2.0 * CELLS as f32);
        (0..=steps as usize).any(|i| {
            let t = i as f32 / steps;
            let (row, column) =
                Self::cell(Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t));
            self.is_blocked(row, column)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_way_leads_through_a_blocked_cell_unnoticed() {
        let mut area = BlockedArea::default();
        assert!(area.is_empty());
        let (row, column) = BlockedArea::cell(Point::new(0.2, -0.3));
        area.block(row, (column, column));
        let place = |i: usize, part: f32| (i as f32 + part) * CELL - 1.0;
        for turn in 0..360 {
            let (sin, cos) = (turn as f32).to_radians().sin_cos();
            for part in [0.01, 0.5, 0.99] {
                let (x, y) = (place(column, part), place(row, 1.0 - part));
                for (back, ahead) in [(0.5, 0.5), (0.02, 0.003), (0.0, 0.05)] {
                    let a = Point::new(x - cos * back, y - sin * back);
                    let b = Point::new(x + cos * ahead, y + sin * ahead);
                    assert!(area.crosses(a, b), "{turn} {part}: {a:?} {b:?}");
                }
            }
        }
        // But not far beside it.
        let beside = place(row, 3.0);
        assert!(!area.crosses(Point::new(-1.0, beside), Point::new(1.0, beside)));
    }

    #[test]
    fn exactly_the_columns_and_their_neighbours_are_blocked() {
        for columns in [(1, 1), (3, 200), (62, 65), (64, 127), (128, 128), (1, 254)] {
            let mut area = BlockedArea::default();
            area.block(9, columns);
            for row in 0..CELLS {
                for column in 0..CELLS {
                    let inside = (8..=10).contains(&row)
                        && (columns.0 - 1..=columns.1 + 1).contains(&column);
                    assert_eq!(area.is_blocked(row, column), inside, "{row} {column}");
                }
            }
        }
    }

    #[test]
    fn edges_of_the_field_can_be_blocked() {
        let mut area = BlockedArea::default();
        area.block(0, (0, 0));
        area.block(CELLS - 1, (CELLS - 1, CELLS - 1));
        for corner in [Point::new(-1.0, -1.0), Point::new(1.0, 1.0)] {
            assert!(area.crosses(corner, corner));
        }
        assert!(!area.crosses(Point::new(-1.0, 1.0), Point::new(-1.0, 1.0)));
        assert_eq!(BlockedArea::everything().share(), 1.0);
    }
}
