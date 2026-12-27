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
