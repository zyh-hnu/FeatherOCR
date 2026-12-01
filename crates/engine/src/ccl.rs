//! 二值图连通域标记（8 邻域）。
//!
//! 用于 OCR 文本检测的后处理：把阈值化后的概率图切成一个个"文字块"，
//! 再对每个块的像素求凸包和最小外接矩形。
//!
//! 实现为两遍法：第一遍按扫描顺序赋予临时标号并用并查集合并，第二遍解析根标号并收集像素下标。
//! 所有连通域的像素下标存放在同一个连续缓冲区里（CSR 布局），避免"每个连通域一个 Vec"的开销。

/// 连通域集合，由 [`Components::label`] 创建。连通域按面积降序、面积相同时按首个像素下标升序排列。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Components {
    /// 每个连通域的像素数。
    areas: Vec<u32>,
    /// CSR 偏移，长度 = 连通域数 + 1。
    offsets: Vec<u32>,
    /// 所有连通域的像素线性下标，按连通域顺序分段，每段内升序。
    indices: Vec<u32>,
}

#[inline]
fn find(parent: &mut [u32], mut x: u32) -> u32 {
    // 路径减半
    while parent[x as usize] != x {
        let gp = parent[parent[x as usize] as usize];
        parent[x as usize] = gp;
        x = gp;
    }
    x
}

#[inline]
fn union(parent: &mut [u32], a: u32, b: u32) {
    if a == 0 || b == 0 {
        return;
    }
    let ra = find(parent, a);
    let rb = find(parent, b);
    if ra == rb {
        return;
    }
    if ra < rb {
        parent[rb as usize] = ra;
    } else {
        parent[ra as usize] = rb;
    }
}

impl Components {
    /// 8 邻域连通域标记。`mask` 长度必须等于 `width * height`，非 0 视为前景。
    ///
    /// - 面积（像素数）小于 `min_area` 的连通域被丢弃。
    /// - 最多保留 `max_count` 个连通域：优先面积大者；面积相同时保留最先出现者。
    pub fn label(
        mask: &[u8],
        width: usize,
        height: usize,
        min_area: usize,
        max_count: usize,
    ) -> Self {
        let n = width * height;
        assert_eq!(mask.len(), n, "mask 长度 {} 必须等于 width * height = {n}", mask.len());
        if n == 0 || max_count == 0 {
            return Self::empty();
        }

        // parent[0] 是背景占位，标号从 1 开始
        let mut parent: Vec<u32> = vec![0];
        let mut labels = vec![0u32; n];

        for y in 0..height {
            let row_start = y * width;
            let above = y > 0;
            for x in 0..width {
                let idx = row_start + x;
                if mask[idx] == 0 {
                    continue;
                }
                let mut west = 0;
                let mut north_west = 0;
                let mut north = 0;
                let mut north_east = 0;
                if x > 0 {
                    west = labels[idx - 1];
                }
                if above {
                    let row = idx - width;
                    if x > 0 {
                        north_west = labels[row - 1];
                    }
                    north = labels[row];
                    if x + 1 < width {
                        north_east = labels[row + 1];
                    }
                }
                let mut min_label = u32::MAX;
                for l in [west, north_west, north, north_east] {
                    if l != 0 && l < min_label {
                        min_label = l;
                    }
                }
                if min_label == u32::MAX {
                    parent.push(parent.len() as u32);
                    labels[idx] = parent[parent.len() - 1];
                } else {
                    labels[idx] = min_label;
                    union(&mut parent, min_label, west);
                    union(&mut parent, min_label, north_west);
                    union(&mut parent, min_label, north);
                    union(&mut parent, min_label, north_east);
                }
            }
        }

        // 第二遍：解析根标号，统计面积与首个下标
        let num_labels = parent.len();
        let mut area_of = vec![0u32; num_labels];
        let mut first_of = vec![u32::MAX; num_labels];
        for (idx, lbl) in labels.iter_mut().enumerate() {
            if *lbl == 0 {
                continue;
            }
            let root = find(&mut parent, *lbl);
            *lbl = root;
            let r = root as usize;
            area_of[r] += 1;
            first_of[r] = first_of[r].min(idx as u32);
        }

        // 筛选并排序：面积达标者，按 (面积降序, 首下标升序)
        let mut order: Vec<u32> =
            (1..num_labels as u32).filter(|&r| area_of[r as usize] >= min_area as u32).collect();
        order.sort_by(|&a, &b| {
            area_of[b as usize]
                .cmp(&area_of[a as usize])
                .then(first_of[a as usize].cmp(&first_of[b as usize]))
        });
        order.truncate(max_count);

        let mut compact = vec![u32::MAX; num_labels];
        for (new_id, &root) in order.iter().enumerate() {
            compact[root as usize] = new_id as u32;
        }

        let areas: Vec<u32> = order.iter().map(|&r| area_of[r as usize]).collect();
        let mut offsets = Vec::with_capacity(areas.len() + 1);
        let mut acc = 0u32;
        offsets.push(0);
        for &a in &areas {
            acc += a;
            offsets.push(acc);
        }
        // 按像素扫描顺序把每个像素写入其所属连通域的段内；段内自然保持升序
        let mut indices = vec![0u32; acc as usize];
        let mut cursor = offsets.clone();
        for (idx, &root) in labels.iter().enumerate() {
            if root != 0 && compact[root as usize] != u32::MAX {
                let c = compact[root as usize] as usize;
                indices[cursor[c] as usize] = idx as u32;
                cursor[c] += 1;
            }
        }
        debug_assert!(
            cursor[..cursor.len() - 1] == offsets[1..],
            "每个连通域的段应恰好被填满：cursor={cursor:?} offsets={offsets:?} order={order:?}"
        );

        Self { areas, offsets, indices }
    }

    fn empty() -> Self {
        Self { areas: Vec::new(), offsets: vec![0], indices: Vec::new() }
    }

    /// 连通域个数。
    pub fn len(&self) -> usize {
        self.areas.len()
    }

    pub fn is_empty(&self) -> bool {
        self.areas.is_empty()
    }

    /// 第 `i` 个连通域的像素数。
    pub fn area(&self, i: usize) -> f32 {
        self.areas[i] as f32
    }

    /// 第 `i` 个连通域的像素线性下标（升序）。
    pub fn indices(&self, i: usize) -> &[u32] {
        &self.indices[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }

    /// 第 `i` 个连通域的像素中心坐标 `(x + 0.5, y + 0.5)`，用于求凸包 / 最小外接矩形。
    pub fn points(&self, i: usize, width: usize) -> Vec<(f32, f32)> {
        let w = width.max(1);
        self.indices(i)
            .iter()
            .map(|&idx| ((idx as usize % w) as f32 + 0.5, (idx as usize / w) as f32 + 0.5))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 朴素参考实现：对每个前景像素做 BFS（8 邻域），结果按 (面积降序, 首下标升序) 排列。
    fn naive(mask: &[u8], width: usize, height: usize) -> Vec<Vec<u32>> {
        let mut visited = vec![false; mask.len()];
        let mut comps: Vec<Vec<u32>> = Vec::new();
        for start in 0..mask.len() {
            if mask[start] == 0 || visited[start] {
                continue;
            }
            let mut stack = vec![start];
            visited[start] = true;
            let mut comp = Vec::new();
            while let Some(idx) = stack.pop() {
                comp.push(idx as u32);
                let (x, y) = (idx % width, idx / width);
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                        if (dx == 0 && dy == 0)
                            || nx < 0
                            || ny < 0
                            || nx >= width as i64
                            || ny >= height as i64
                        {
                            continue;
                        }
                        let n = ny as usize * width + nx as usize;
                        if mask[n] != 0 && !visited[n] {
                            visited[n] = true;
                            stack.push(n);
                        }
                    }
                }
            }
            comp.sort_unstable();
            comps.push(comp);
        }
        comps.sort_by(|a, b| b.len().cmp(&a.len()).then(a[0].cmp(&b[0])));
        comps
    }

    fn to_vecs(c: &Components) -> Vec<Vec<u32>> {
        (0..c.len()).map(|i| c.indices(i).to_vec()).collect()
    }

    struct Lcg(u64);
    impl Lcg {
        fn next_u32(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }
    }

    #[test]
    fn label_empty_images() {
        assert!(Components::label(&[], 0, 0, 1, 100).is_empty());
        assert!(Components::label(&[], 0, 5, 1, 100).is_empty());
        assert!(Components::label(&[], 5, 0, 1, 100).is_empty());
    }

    #[test]
    fn label_all_zeros_and_all_ones() {
        assert!(Components::label(&[0u8; 12], 4, 3, 1, 100).is_empty(), "全 0 应无连通域");
        let c = Components::label(&[1u8; 12], 4, 3, 1, 100);
        assert_eq!(c.len(), 1, "全 1 应只有一个连通域");
        assert_eq!(c.area(0), 12.0, "面积应为 12");
        assert_eq!(c.indices(0), (0..12u32).collect::<Vec<_>>(), "下标应递增");
    }

    #[test]
    fn label_connectivity() {
        let c = Components::label(&[1, 0, 0, 1], 2, 2, 1, 10);
        assert_eq!(c.len(), 1, "对角像素在 8 邻域下是同一连通域");
        let c = Components::label(&[1, 0, 1], 3, 1, 1, 10);
        assert_eq!(c.len(), 2, "隔一个背景像素是两个连通域");
        let c = Components::label(&[1, 0, 1, 0], 2, 2, 1, 10);
        assert_eq!(c.len(), 1, "棋盘格在 8 邻域下全连通");
        let ring = [0, 0, 0, 0, 0, 0, 1, 1, 1, 0, 0, 1, 0, 1, 0, 0, 1, 1, 1, 0, 0, 0, 0, 0, 0];
        let c = Components::label(&ring, 5, 5, 1, 10);
        assert_eq!(c.len(), 1, "环形只有一个连通域");
        assert_eq!(c.area(0), 8.0, "环面积应为 8");
    }

    #[test]
    fn label_min_area_and_max_count() {
        // 7x3：四个互不相邻的双像素块 + 一个单像素块 (3,1)
        let mask = [
            1, 1, 0, 0, 0, 1, 1, //
            0, 0, 0, 1, 0, 0, 0, //
            1, 1, 0, 0, 0, 1, 1,
        ];
        let c = Components::label(&mask, 7, 3, 2, 10);
        assert_eq!(c.len(), 4, "min_area=2 应丢弃单像素块，剩 4 个双像素块");
        let c = Components::label(&mask, 7, 3, 1, 10);
        assert_eq!(c.len(), 5, "min_area=1 应全部保留");
        let c = Components::label(&mask, 7, 3, 1, 2);
        assert_eq!(c.len(), 2, "max_count=2 只保留两个");
        assert_eq!(c.area(0), 2.0);
        assert_eq!(c.indices(0), &[0, 1], "面积相同时保留先出现者");
        assert_eq!(c.indices(1), &[5, 6]);
        assert!(Components::label(&mask, 7, 3, 1, 0).is_empty(), "max_count=0 结果为空");
    }

    #[test]
    fn label_points_maps_index_to_center() {
        let c = Components::label(&[0, 1, 0, 0, 0, 0, 0, 0, 1], 3, 3, 1, 10);
        let pts = c.points(1, 3); // 较小者：下标 8 → 像素 (2, 2)
        assert_eq!(pts.len(), 1);
        assert!(
            (pts[0].0 - 2.5).abs() < 1e-6 && (pts[0].1 - 2.5).abs() < 1e-6,
            "应为像素中心 (2.5, 2.5)，实际 {pts:?}"
        );
    }

    #[test]
    #[should_panic(expected = "mask 长度")]
    fn label_wrong_length_panics() {
        Components::label(&[1, 0, 1], 2, 2, 1, 10);
    }

    #[test]
    fn label_random_vs_naive() {
        let mut rng = Lcg(12345);
        for &(w, h) in &[(37usize, 23usize), (64, 64), (1, 100), (100, 1), (17, 19)] {
            for dens in [0.1f32, 0.5, 0.9] {
                let mask: Vec<u8> = (0..w * h)
                    .map(|_| if (rng.next_u32() as f32 / u32::MAX as f32) < dens { 1 } else { 0 })
                    .collect();
                let got = Components::label(&mask, w, h, 1, usize::MAX);
                assert_eq!(
                    to_vecs(&got),
                    naive(&mask, w, h),
                    "尺寸 {w}x{h} 密度 {dens} 与参考实现不一致"
                );
            }
        }
    }

    #[test]
    fn label_large_noise_vs_naive() {
        let mut rng = Lcg(777);
        let (w, h) = (300usize, 300usize);
        let mask: Vec<u8> =
            (0..w * h).map(|_| if rng.next_u32() % 10 < 3 { 1 } else { 0 }).collect();
        let got = Components::label(&mask, w, h, 1, usize::MAX);
        assert_eq!(to_vecs(&got).len(), naive(&mask, w, h).len(), "大图连通域个数应一致");
    }

    #[test]
    #[ignore = "性能测试，仅在 release 下手动运行"]
    fn label_perf_960_with_rectangles() {
        let (w, h) = (960usize, 960usize);
        let mut mask = vec![0u8; w * h];
        let mut rng = Lcg(2024);
        for _ in 0..300 {
            let (x0, y0) =
                ((rng.next_u32() as usize) % (w - 80), (rng.next_u32() as usize) % (h - 40));
            let (rw, rh) = (8 + rng.next_u32() as usize % 60, 6 + rng.next_u32() as usize % 12);
            for y in y0..y0 + rh {
                for x in x0..x0 + rw {
                    mask[y * w + x] = 1;
                }
            }
        }
        let t = std::time::Instant::now();
        let c = Components::label(&mask, w, h, 1, 1000);
        eprintln!("label 960x960: {:?}, components = {}", t.elapsed(), c.len());
        assert!(!c.is_empty());
        assert!(t.elapsed() < std::time::Duration::from_millis(150), "release 下应在 150ms 内完成");
    }
}
