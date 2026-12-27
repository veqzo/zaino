pub(crate) fn positions(count: usize, edges: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut adjacency = vec![Vec::new(); count];
    for &(from, to) in edges {
        adjacency[from].push(to);
    }
    let mut queue = std::collections::VecDeque::new();
    let mut result = vec![None; count];
    let mut slot = 0;
    for root in 0..count {
        queue.push_back(root);
        while let Some(node) = queue.pop_front() {
            if result[node].is_some() {
                continue;
            }
            let column = if slot + 1 == count && slot % 3 == 0 {
                1
            } else {
                slot % 3
            };
            result[node] = Some((column, slot / 3));
            slot += 1;
            queue.extend(&adjacency[node]);
        }
    }
    result.into_iter().flatten().collect()
}
#[test]
fn graph_layout() {
    for count in [1, 4, 100] {
        let edges = if count == 1 {
            vec![]
        } else {
            vec![(0, 2), (2, 0), (2, 1)]
        };
        let points = positions(count, &edges);
        assert_eq!(points, positions(count, &edges));
        assert_eq!(
            points
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            count
        );
        if count == 4 {
            assert_eq!(points, [(0, 0), (2, 0), (1, 0), (1, 1)]);
        }
    }
}

pub(crate) type Point = (f32, f32);
pub(crate) type Segment = (Point, Point);

// Three 132-unit boxes span the 586-unit design frame.
const PITCH: f32 = (586. - 132.) / 2.;
const HALF: f32 = 66.;

#[expect(
    clippy::cast_precision_loss,
    reason = "The largest row index for 100 nodes is 33"
)]
fn center((col, row): (usize, usize)) -> Point {
    (HALF + col as f32 * PITCH, 25. + row as f32 * 72.)
}

// Scale box interiors and gutters separately so a narrower frame preserves clearance.
pub(crate) fn project_x(x: f32, width: f32) -> f32 {
    let half = HALF.min(width * 0.15);
    let pitch = width / 2. - half;
    let col = ((x - HALF) / PITCH).round();
    let offset = x - HALF - col * PITCH;
    let distance = if offset.abs() <= HALF {
        offset.abs() * half / HALF
    } else {
        half + (offset.abs() - HALF) * ((pitch / 2. - half) / (PITCH / 2. - HALF))
    };
    half + col * pitch + offset.signum() * distance
}

fn route((x, y): Point, (end_x, end_y): Point) -> Vec<Segment> {
    let dx = end_x - x;
    let dy = end_y - y;
    let mut points = Vec::with_capacity(6);
    if dy == 0. && dx != 0. && dx.abs() <= PITCH {
        let direction = dx.signum();
        points.extend([(x + direction * HALF, y), (end_x - direction * HALF, y)]);
    } else if dy == 0. {
        let offset = if dx == 0. { 24. } else { 0. };
        points.extend([
            (x - offset, y + 25.),
            (x - offset, y + 36.),
            (end_x + offset, y + 36.),
            (end_x + offset, y + 25.),
        ]);
    } else {
        let direction = dy.signum();
        let exit = y + direction * 36.;
        let entry = end_y - direction * 36.;
        points.push((x, y + direction * 25.));
        if dy.abs() > 72. {
            let gutter = if (dx == 0. && x > HALF + PITCH) || dx < 0. {
                x - PITCH / 2.
            } else {
                x + PITCH / 2.
            };
            points.extend([(x, exit), (gutter, exit), (gutter, entry), (end_x, entry)]);
        } else if dx != 0. {
            points.extend([(x, exit), (end_x, entry)]);
        }
        points.push((end_x, end_y - direction * 25.));
    }
    let mut segments: Vec<_> = points.windows(2).map(|pair| (pair[0], pair[1])).collect();
    let (tip_x, tip_y) = points[points.len() - 1];
    let (prev_x, prev_y) = points[points.len() - 2];
    let dir_x = tip_x - prev_x;
    let dir_y = tip_y - prev_y;
    let norm = dir_x.hypot(dir_y);
    for side in [-3., 3.] {
        segments.push((
            (tip_x, tip_y),
            (
                tip_x + (-5. * dir_x + side * dir_y) / norm,
                tip_y + (-5. * dir_y - side * dir_x) / norm,
            ),
        ));
    }
    segments
}

pub(crate) fn routes(cells: &[(usize, usize)], edges: &[(usize, usize)]) -> Vec<Segment> {
    edges
        .iter()
        .flat_map(|&(from, to)| route(center(cells[from]), center(cells[to])))
        .collect()
}
#[test]
fn routes_clear_unrelated_boxes() {
    let dense = (0..400)
        .map(|i| (i % 100, (i * 37 + i / 100) % 100))
        .collect();
    for (count, edges) in [
        (3, vec![(0, 1), (0, 2)]),
        (3, vec![(0, 2), (1, 2)]),
        (
            9,
            vec![
                (0, 1),
                (0, 2),
                (1, 3),
                (3, 0),
                (2, 0),
                (4, 4),
                (5, 6),
                (6, 5),
                (7, 8),
            ],
        ),
        (100, dense),
    ] {
        let cells = positions(count, &edges);
        for width in [245., 586., 740.] {
            let half = 66_f32.min(width * 0.15);
            for &(from, to) in &edges {
                let segments = routes(&cells, &[(from, to)]);
                assert!(segments.len() >= 3);
                for ((x, y), (end_x, end_y)) in segments {
                    let x = project_x(x, width);
                    let end_x = project_x(end_x, width);
                    for (i, &(col, row)) in cells.iter().enumerate() {
                        if i == from || i == to {
                            continue;
                        }
                        let cx = [half, width / 2., width - half][col];
                        let cy = center((col, row)).1;
                        assert!(
                            x.max(end_x) < cx - half
                                || x.min(end_x) > cx + half
                                || y.max(end_y) < cy - 25.
                                || y.min(end_y) > cy + 25.,
                            "edge {from}->{to} crosses {i}"
                        );
                    }
                }
            }
        }
    }
}
