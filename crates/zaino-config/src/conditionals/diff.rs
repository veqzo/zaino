#[derive(Debug, Clone, Copy)]
pub(super) struct DiffHunk {
    pub(super) base_start: usize,
    pub(super) base_end: usize,
    pub(super) edit_start: usize,
    pub(super) edit_end: usize,
}

pub(super) fn diff_hunks(base: &[&str], edited: &[&str]) -> Vec<DiffHunk> {
    let mut prefix = 0usize;
    while prefix < base.len() && prefix < edited.len() && base[prefix] == edited[prefix] {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while prefix + suffix < base.len()
        && prefix + suffix < edited.len()
        && base[base.len() - 1 - suffix] == edited[edited.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mid_base = &base[prefix..base.len() - suffix];
    let mid_edit = &edited[prefix..edited.len() - suffix];

    if mid_base.is_empty() && mid_edit.is_empty() {
        return Vec::new();
    }

    if mid_base.len().saturating_mul(mid_edit.len()) > 4_000_000 {
        return vec![DiffHunk {
            base_start: prefix,
            base_end: base.len() - suffix,
            edit_start: prefix,
            edit_end: edited.len() - suffix,
        }];
    }

    let m = mid_base.len();
    let n = mid_edit.len();
    let cols = n + 1;
    let mut dp = vec![0usize; (m + 1) * cols];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * cols + j] = if mid_base[i] == mid_edit[j] {
                dp[(i + 1) * cols + (j + 1)] + 1
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };
        }
    }

    let mut hunks = Vec::new();
    let mut i = 0usize;
    let mut j = 0usize;
    while i < m || j < n {
        if i < m && j < n && mid_base[i] == mid_edit[j] {
            i += 1;
            j += 1;
            continue;
        }
        let b_start = prefix + i;
        let e_start = prefix + j;
        while (i < m || j < n) && !(i < m && j < n && mid_base[i] == mid_edit[j]) {
            if i < m && (j == n || dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)]) {
                i += 1;
            } else {
                j += 1;
            }
        }
        hunks.push(DiffHunk {
            base_start: b_start,
            base_end: prefix + i,
            edit_start: e_start,
            edit_end: prefix + j,
        });
    }
    hunks
}
