//! 阅读顺序排序：移植 Umi-OCR 的 GapTree 间隙树算法。
//!
//! 来源：<https://github.com/hiroi-sora/GapTree_Sort_Algorithm>
//! （UmiOCR-data/py_src/ocr/tbpu/parser_tools/gap_tree.py，MIT）。
//!
//! 算法概要：
//! 1. **行与竖切线**：把垂直位置接近的块归为同一“行”；同一行中块与块之间的空隙是
//!    “间隙”。跨行位置稳定的间隙连成“竖切线”——它就是多栏排版中栏与栏的空白带。
//! 2. **布局树**：竖切线把每行切成若干区间；相邻行中左右边界都被切线延续的区间合并为
//!    一个节点（一栏）。节点被切线打断或边界失续时结束，挂到“上方最近的、水平投影
//!    包含其右边界的”完成节点之下。
//! 3. **前序遍历**布局树即人类阅读顺序：先本栏，再嵌套子区块，然后右边的栏。
//!
//! 行为要点：单栏文本退化为从上到下；双栏排版先读完左栏再读右栏（修复旧简化算法
//! “双栏同行混排”的局限）；跨全宽的标题不会拆散正文。
//!
//! 输入的旋转矩形先投影成轴对齐包围盒（四角极值），因此对任意角度的框同样成立。

use crate::geom::{RotatedRect, rect_corners};

/// 一个文本块的轴对齐包围盒（`idx` 为在输入切片中的下标）。
#[derive(Clone, Copy)]
struct Unit {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    idx: usize,
}

/// 考察中的间隙（左边缘， 右边缘， 起始行号）。
type Gap = (f32, f32, usize);
/// 完成的竖切线（左边缘， 右边缘， 起始行号， 结束行号）。
type Cut = (f32, f32, usize, usize);

/// 布局树节点（arena 下标引用彼此）。
struct Node {
    x_left: f32,
    x_right: f32,
    r_top: i32,
    r_bottom: i32,
    units: Vec<Unit>,
    children: Vec<usize>,
}

/// 相邻两行是否存在任意块的 x 区间相交。
///
/// 若相邻行之间完全没有 x 重叠，说明各行横向独立（上下分层结构），不是多栏布局——
/// 此时 GapTree 会把上方右偏的单块误判为独立“右栏”，导致列主序输出颠倒。
fn rows_have_overlap(rows: &[Vec<Unit>]) -> bool {
    for w in rows.windows(2) {
        for a in &w[0] {
            for b in &w[1] {
                // x 区间相交（含边界）
                if a.x0 <= b.x1 && b.x0 <= a.x1 {
                    return true;
                }
            }
        }
    }
    false
}

/// 返回按阅读顺序排列的下标。
pub fn reading_order(boxes: &[RotatedRect]) -> Vec<usize> {
    if boxes.is_empty() {
        return Vec::new();
    }
    let units = make_units(boxes);
    let page_l = units.iter().map(|u| u.x0).fold(f32::INFINITY, f32::min) - 1.0;
    let page_r = units.iter().map(|u| u.x1).fold(f32::NEG_INFINITY, f32::max) + 1.0;
    let (cuts, rows) = cuts_and_rows(&units, page_l, page_r);
    // 纯上下结构：相邻行横向完全分离时直接行主序（上→下，行内左→右），
    // 避免 GapTree 把上方右偏单块误判为右栏。
    if !rows_have_overlap(&rows) {
        return rows.into_iter().flatten().map(|u| u.idx).collect();
    }
    layout_tree(&cuts, &rows)
}

/// 两个框在阅读顺序中相邻时，是否属于视觉上的同一行（应拼成一行而不是分行）。
///
/// 条件（按轴对齐包围盒判断）：`b` 在 `a` 右侧；纵向重叠不少于较矮者高度的 60%；
/// 两者高度相差不超过 2 倍；水平间距在 `[0, 0.25h]` 内（`h` 为较高者高度，约一个空格以内）。
/// 只合并「检测器把一整行从中间误切开」的情形：并排的独立控件（菜单项「应用 / 编辑」
/// 间距约 0.36h、状态栏分段约 1h）、上下堆叠的行（任务栏时间/日期）、多栏都不会被并。
pub fn same_line(a: RotatedRect, b: RotatedRect) -> bool {
    same_line_bounds(aabb(a), aabb(b))
}

/// 同 [`same_line`]，直接接受轴对齐包围盒 `(x0, x1, y0, y1)`（供段落合并复用同一套判定）。
pub fn same_line_bounds(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> bool {
    let (ax0, ax1, ay0, ay1) = a;
    let (bx0, _, by0, by1) = b;
    let (ha, hb) = (ay1 - ay0, by1 - by0);
    let (h_min, h_max) = (ha.min(hb), ha.max(hb));
    if h_min <= 0.0 || h_max > 2.0 * h_min {
        return false;
    }
    let overlap = ay1.min(by1) - ay0.max(by0);
    if overlap < 0.6 * h_min || bx0 < ax0 {
        return false;
    }
    let gap = bx0 - ax1;
    (0.0..=0.25 * h_max).contains(&gap)
}

/// 旋转矩形的轴对齐包围盒 `(x0, x1, y0, y1)`。
fn aabb(r: RotatedRect) -> (f32, f32, f32, f32) {
    let c = rect_corners(r);
    let (mut x0, mut x1, mut y0, mut y1) = (c[0].x, c[0].x, c[0].y, c[0].y);
    for p in &c[1..] {
        x0 = x0.min(p.x);
        x1 = x1.max(p.x);
        y0 = y0.min(p.y);
        y1 = y1.max(p.y);
    }
    (x0, x1, y0, y1)
}

/// 旋转矩形 → 轴对齐包围盒单元，按顶部 y 排序（与 Python 版一致：稳定排序）。
fn make_units(boxes: &[RotatedRect]) -> Vec<Unit> {
    let mut units: Vec<Unit> = boxes
        .iter()
        .enumerate()
        .map(|(idx, b)| {
            let c = rect_corners(*b);
            let (mut x0, mut x1, mut y0, mut y1) = (c[0].x, c[0].x, c[0].y, c[0].y);
            for p in &c[1..] {
                x0 = x0.min(p.x);
                x1 = x1.max(p.x);
                y0 = y0.min(p.y);
                y1 = y1.max(p.y);
            }
            Unit { x0, y0, x1, y1, idx }
        })
        .collect();
    units.sort_by(|a, b| a.y0.total_cmp(&b.y0));
    units
}

/// 用新一轮行的间隙更新考察中的间隙组。
/// 返回被移除（已完结）的间隙；`gaps` 原地变为新的考察组。
fn update_gaps(gaps: &mut Vec<Gap>, row_gaps: &[Gap]) -> Vec<Gap> {
    let mut new_gaps: Vec<Gap> = Vec::new();
    let mut removed: Vec<Gap> = Vec::new();
    let mut flags2 = vec![true; row_gaps.len()];
    for (l1, r1, s1) in gaps.iter() {
        let mut survived = false;
        for (i2, (l2, r2, _)) in row_gaps.iter().enumerate() {
            let inter_l = (*l1).max(*l2);
            let inter_r = (*r1).min(*r2);
            if inter_l <= inter_r {
                // 间隙延续：取交集，保留原起始行号。
                new_gaps.push((inter_l, inter_r, *s1));
                survived = true;
                flags2[i2] = false;
            }
        }
        if !survived {
            removed.push((*l1, *r1, *s1));
        }
    }
    for (i2, keep) in flags2.iter().enumerate() {
        if *keep {
            new_gaps.push(row_gaps[i2]);
        }
    }
    std::mem::swap(gaps, &mut new_gaps);
    removed
}

/// 求行和竖切线。`units` 必须已按顶部 y 排序。
fn cuts_and_rows(units: &[Unit], page_l: f32, page_r: f32) -> (Vec<Cut>, Vec<Vec<Unit>>) {
    let mut rows: Vec<Vec<Unit>> = Vec::new();
    let mut completed_cuts: Vec<Cut> = Vec::new();
    let mut gaps: Vec<Gap> = Vec::new();
    let mut i = 0usize;
    let mut row_index = 0usize;
    while i < units.len() {
        // ---- 当前行：首块顶部起，容差内（行高 × 0.35，封顶 64px）的块 ----
        // 修复：此前用"首块底部"一刀切，紧凑多行区（如任务栏时间↔日期，垂直错位
        // 约 12px）会被并成一行，随后行内 x 排序颠倒 y 顺序。
        let top = units[i].y0;
        let mut row_max_h = units[i].y1 - units[i].y0;
        let mut row = vec![units[i]];
        let mut j = i + 1;
        while j < units.len() {
            let tol = (row_max_h.min(64.0) * 0.35).max(3.0);
            if units[j].y0 - top <= tol {
                row_max_h = row_max_h.max(units[j].y1 - units[j].y0);
                row.push(units[j]);
                j += 1;
            } else {
                break;
            }
        }
        i = j - 1;
        row.sort_by(|a, b| a.x0.total_cmp(&b.x0).then(a.x1.total_cmp(&b.x1)));

        // ---- 当前行内的间隙（含页面左右边缘）----
        let mut row_gaps: Vec<Gap> = Vec::new();
        let mut search_start = page_l;
        for u in &row {
            if u.x0 > search_start {
                row_gaps.push((search_start, u.x0, row_index));
            }
            if u.x1 > search_start {
                search_start = u.x1;
            }
        }
        row_gaps.push((search_start, page_r, row_index));

        // ---- 更新考察中的间隙；完结的成为竖切线 ----
        let removed = update_gaps(&mut gaps, &row_gaps);
        let row_max = row_index.wrapping_sub(1); // Python: row_index - 1，首行时下溢为 usize::MAX 也不会被用到
        for (l, r, s) in removed {
            completed_cuts.push((l, r, s, row_max));
        }
        rows.push(row);
        i += 1;
        row_index += 1;
    }
    // 遍历结束，剩余考察中的间隙延伸到最后一行
    if !rows.is_empty() {
        let row_max = rows.len() - 1;
        for (l, r, s) in gaps {
            completed_cuts.push((l, r, s, row_max));
        }
    }
    completed_cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
    (completed_cuts, rows)
}

/// 求布局树并前序遍历，返回阅读顺序的下标序列。
fn layout_tree(cuts: &[Cut], rows: &[Vec<Unit>]) -> Vec<usize> {
    // 每行对应的间隙（左边缘, 右边缘）列表，按切线从左到右。
    let mut rows_gaps: Vec<Vec<(f32, f32)>> = vec![Vec::new(); rows.len()];
    for &(cl, cr, cs, ce) in cuts {
        // 切线覆盖 [cs, ce] 行（闭区间）
        let end = ce.min(rows.len() - 1);
        for row_gaps in rows_gaps.iter_mut().take(end + 1).skip(cs) {
            row_gaps.push((cl, cr));
        }
    }
    if rows_gaps.iter().any(|g| g.len() < 2) {
        // 理论上页面左右边缘的间隙总会延续到最后一行，此分支仅为防御性兜底
        let mut out: Vec<usize> = Vec::new();
        for row in rows {
            out.extend(row.iter().map(|u| u.idx));
        }
        return out;
    }

    let mut nodes: Vec<Node> = vec![Node {
        x_left: cuts[0].0 - 1.0,
        x_right: cuts[cuts.len() - 1].1 + 1.0,
        r_top: -1,
        r_bottom: -1,
        units: Vec::new(),
        children: Vec::new(),
    }];
    let mut completed: Vec<usize> = vec![0];
    let mut now: Vec<usize> = Vec::new();

    for (r_i, row) in rows.iter().enumerate() {
        let row_gaps = &rows_gaps[r_i];

        // ---- 检查考察中的节点能否延续 ----
        let mut still_now = Vec::new();
        for &ni in &now {
            let node = &nodes[ni];
            let (mut l_flag, mut r_flag, mut completed_flag) = (false, false, false);
            for &(gl, gr) in row_gaps {
                if gr == node.x_left {
                    l_flag = true;
                }
                if gl == node.x_right {
                    r_flag = true;
                }
                if node.x_left < gl && gl < node.x_right || node.x_left < gr && gr < node.x_right {
                    completed_flag = true; // 间隙切进节点内部，节点被打断
                    break;
                }
            }
            if !l_flag || !r_flag {
                completed_flag = true;
            }
            if completed_flag {
                complete_node(&mut nodes, &mut completed, ni);
            } else {
                nodes[ni].r_bottom = r_i as i32;
                still_now.push(ni);
            }
        }
        now = still_now;

        // ---- 从左到右把块归入区间对应的节点 ----
        let mut u_i = 0usize;
        let mut g_i = 0usize;
        while u_i < row.len() {
            let unit = &row[u_i];
            let x_l = row_gaps[g_i].1; // 左间隙右边界
            let x_r = row_gaps[g_i + 1].0; // 右间隙左边界
            if unit.x0 + 1e-4 > x_r {
                g_i += 1; // 块比当前区间更靠右，进入下一区间
                continue;
            }
            let mut joined = false;
            for &ni in &now {
                if nodes[ni].x_left == x_l && nodes[ni].x_right == x_r {
                    nodes[ni].units.push(*unit);
                    joined = true;
                    break;
                }
            }
            if !joined {
                let ni = nodes.len();
                nodes.push(Node {
                    x_left: x_l,
                    x_right: x_r,
                    r_top: r_i as i32,
                    r_bottom: r_i as i32,
                    units: vec![*unit],
                    children: Vec::new(),
                });
                now.push(ni);
            }
            u_i += 1;
        }
    }
    for ni in now {
        complete_node(&mut nodes, &mut completed, ni);
    }

    // ---- 整理：子节点按左边界排序，块按顶部排序 ----
    let lefts: Vec<f32> = nodes.iter().map(|n| n.x_left).collect();
    for node in &mut nodes {
        node.children.sort_by(|&a, &b| lefts[a].total_cmp(&lefts[b]));
    }
    for node in &mut nodes {
        node.units.sort_by(|a, b| a.y0.total_cmp(&b.y0));
    }

    // ---- 前序遍历 ----
    let mut out = Vec::with_capacity(nodes.len());
    let mut stack = vec![0usize];
    while let Some(ni) = stack.pop() {
        let node = &nodes[ni];
        out.extend(node.units.iter().map(|u| u.idx));
        for &ci in node.children.iter().rev() {
            stack.push(ci);
        }
    }
    out
}

/// 结束节点：挂到父节点（已完成的、底部在它上方且水平投影包含其右边界的最低节点；
/// 同高取最右），并加入完成列表。
fn complete_node(nodes: &mut [Node], completed: &mut Vec<usize>, ni: usize) {
    let node_r = nodes[ni].x_right - 2.0;
    let node_top = nodes[ni].r_top;
    let mut max_nodes: Vec<usize> = Vec::new();
    let mut max_r = -2i32;
    for &ci in completed.iter() {
        let cn = &nodes[ci];
        if node_r < cn.x_left || node_r > cn.x_right + 1e-4 {
            continue;
        }
        if cn.r_bottom >= node_top {
            continue;
        }
        if cn.r_bottom > max_r {
            max_r = cn.r_bottom;
            max_nodes = vec![ci];
        } else if cn.r_bottom == max_r {
            max_nodes.push(ci);
        }
    }
    // 极端坐标（NaN / 超大值）下可能没有任何候选父节点：降级挂到根节点 0，节点不丢、不 panic。
    let parent = max_nodes
        .iter()
        .copied()
        .max_by(|&a, &b| nodes[a].x_right.total_cmp(&nodes[b].x_right))
        .unwrap_or(0);
    // 根节点自身不能挂到自己下面，否则前序遍历会死循环。
    if parent != ni {
        nodes[parent].children.push(ni);
    }
    completed.push(ni);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Point;

    #[test]
    fn reading_order_survives_extreme_coordinates() {
        let rects = vec![
            rect(f32::NAN, 10.0, 20.0, 10.0),
            rect(1e30, -1e30, 20.0, 10.0),
            rect(5.0, f32::INFINITY, 20.0, 10.0),
            rect(5.0, 5.0, 20.0, 10.0),
        ];
        let mut order = reading_order(&rects);
        order.sort_unstable();
        assert_eq!(order, vec![0, 1, 2, 3], "每个框恰好出现一次，不 panic、不丢失");
    }

    fn rect(cx: f32, cy: f32, w: f32, h: f32) -> RotatedRect {
        RotatedRect { center: Point::new(cx, cy), width: w, height: h, angle: 0.0 }
    }

    #[test]
    fn same_line_joins_split_boxes_of_one_line() {
        // 同一行被检测切成左右两段：高度相同、纵向重叠、间距 4px（行高 20 的 0.2 倍）
        assert!(same_line(rect(50.0, 20.0, 100.0, 20.0), rect(154.0, 20.0, 100.0, 20.0)));
        // 轻微上下抖动仍算同一行
        assert!(same_line(rect(50.0, 20.0, 100.0, 20.0), rect(154.0, 23.0, 100.0, 20.0)));
        // 并排的独立控件（间距 1 倍行高）不并：如状态栏分段
        assert!(!same_line(rect(50.0, 20.0, 100.0, 20.0), rect(170.0, 20.0, 100.0, 20.0)));
        // 间距 0.35 倍行高（菜单项「应用 / 编辑」）不并
        assert!(!same_line(rect(50.0, 20.0, 100.0, 20.0), rect(157.0, 20.0, 100.0, 20.0)));
    }

    #[test]
    fn same_line_rejects_stacked_far_and_reversed() {
        // 上下堆叠（任务栏时间/日期）：纵向不重叠
        assert!(!same_line(rect(50.0, 20.0, 100.0, 20.0), rect(50.0, 45.0, 100.0, 20.0)));
        // 间距远大于 1.5 倍行高（多栏）
        assert!(!same_line(rect(50.0, 20.0, 100.0, 20.0), rect(400.0, 20.0, 100.0, 20.0)));
        // 后者在前者左侧
        assert!(!same_line(rect(400.0, 20.0, 100.0, 20.0), rect(50.0, 20.0, 100.0, 20.0)));
        // 高度差异过大（大标题与小字）
        assert!(!same_line(rect(50.0, 20.0, 100.0, 40.0), rect(170.0, 20.0, 100.0, 12.0)));
    }

    #[test]
    fn reading_order_empty() {
        assert!(reading_order(&[]).is_empty());
    }

    #[test]
    fn reading_order_single_box() {
        assert_eq!(reading_order(&[rect(5.0, 5.0, 10.0, 10.0)]), vec![0]);
    }

    #[test]
    fn reading_order_single_column_top_to_bottom() {
        // 单栏：不同长短的行，退化为从上到下
        let boxes = [
            rect(400.0, 50.0, 700.0, 30.0),  // 宽标题
            rect(150.0, 100.0, 200.0, 20.0), // 短行
            rect(400.0, 150.0, 600.0, 20.0), // 长行
        ];
        assert_eq!(reading_order(&boxes), vec![0, 1, 2]);
    }

    #[test]
    fn reading_order_indented_paragraph_single_column() {
        // 缩进段落：左右边界轻微抖动，仍是单栏从上到下
        let boxes = [
            rect(150.0, 50.0, 500.0, 20.0),
            rect(100.0, 100.0, 550.0, 20.0),
            rect(105.0, 150.0, 540.0, 20.0),
        ];
        assert_eq!(reading_order(&boxes), vec![0, 1, 2]);
    }

    #[test]
    fn reading_order_same_line_tolerates_jitter() {
        // 同一行被切成三个碎片：行内从左到右
        let boxes = [
            rect(50.0, 100.0, 80.0, 20.0),
            rect(200.0, 103.0, 80.0, 20.0),
            rect(350.0, 98.0, 80.0, 20.0),
        ];
        assert_eq!(reading_order(&boxes), vec![0, 1, 2], "同行碎片按 x 拼接");
    }

    #[test]
    fn reading_order_two_rows_are_two_columns() {
        // 两个窄栏错开成两行两列：GapTree 语义下列主序（先左栏后右栏）。
        // （Umi-OCR 同样如此：跨行稳定的竖直空白带即栏边界）
        let boxes = [
            rect(300.0, 200.0, 100.0, 20.0), // 右列第 2 行
            rect(250.0, 100.0, 100.0, 20.0), // 右列第 1 行
            rect(50.0, 100.0, 100.0, 20.0),  // 左列第 1 行
            rect(40.0, 200.0, 100.0, 20.0),  // 左列第 2 行
        ];
        assert_eq!(reading_order(&boxes), vec![2, 3, 1, 0], "先左列上下，再右列上下");
    }

    #[test]
    fn reading_order_two_columns_column_major() {
        // 旧简化算法的已知局限用例：双栏同行不再混排
        let boxes = [
            rect(600.0, 100.0, 200.0, 20.0), // 右栏第 1 行
            rect(100.0, 100.0, 200.0, 20.0), // 左栏第 1 行
            rect(100.0, 200.0, 200.0, 20.0), // 左栏第 2 行
        ];
        assert_eq!(reading_order(&boxes), vec![1, 2, 0], "左栏读完再读右栏");
    }

    #[test]
    fn reading_order_two_columns_two_lines_each() {
        let make = |(col, lin): &(usize, usize)| {
            rect(if *col == 0 { 120.0 } else { 600.0 }, 50.0 + *lin as f32 * 100.0, 200.0, 20.0)
        };
        // (栏, 行) 编号：L1=0 L2=1 R1=2 R2=3，乱序输入
        let cases: [Vec<(usize, usize)>; 2] =
            [vec![(0, 0), (0, 1), (1, 0), (1, 1)], vec![(1, 1), (0, 1), (0, 0), (1, 0)]];
        let expect = [[0, 1, 2, 3], [2, 1, 3, 0]];
        for (case, exp) in cases.iter().zip(expect.iter()) {
            let boxes: Vec<RotatedRect> = case.iter().map(make).collect();
            assert_eq!(reading_order(&boxes), exp.to_vec(), "列主序：左1左2右1右2，输入 {case:?}");
        }
    }

    #[test]
    fn reading_order_spans_heading_keeps_body_together() {
        // 跨全宽的标题 + 两栏正文：先标题，再左栏，再右栏
        let boxes = [
            rect(400.0, 50.0, 700.0, 30.0),  // 标题
            rect(120.0, 100.0, 200.0, 20.0), // 左栏 1
            rect(600.0, 100.0, 200.0, 20.0), // 右栏 1
            rect(120.0, 150.0, 200.0, 20.0), // 左栏 2
            rect(600.0, 150.0, 200.0, 20.0), // 右栏 2
        ];
        assert_eq!(reading_order(&boxes), vec![0, 1, 3, 2, 4], "标题 -> 左栏 -> 右栏");
    }

    #[test]
    fn reading_order_vertical_separated_rows_not_treated_as_columns() {
        // 920×160 哨兵形状：上方右偏单块 + 下方左侧三块，相邻行 x 无重叠。
        // 修复前 GapTree 把上方块误判为右栏，列主序导致它最后输出。
        let boxes = [
            rect(640.0, 95.0, 167.0, 19.0),  // GLM-5.3（上，x 556..724）
            rect(25.0, 141.0, 55.0, 21.0),   // 8 tok/s（下左）
            rect(143.0, 141.0, 122.0, 20.0), // 缓存命中（下中）
            rect(266.0, 142.0, 58.0, 19.0),  // 27%（下右）
        ];
        assert_eq!(reading_order(&boxes), vec![0, 1, 2, 3], "应先上后下，行内左→右");
    }

    #[test]
    fn reading_order_non_overlapping_rows_row_major() {
        // 相邻行横向完全分离：纯上下结构，不被当作多栏
        let boxes = [
            rect(100.0, 50.0, 200.0, 20.0),  // 行1
            rect(400.0, 150.0, 200.0, 20.0), // 行2 左
            rect(700.0, 155.0, 160.0, 20.0), // 行2 右
        ];
        assert_eq!(reading_order(&boxes), vec![0, 1, 2]);
    }

    #[test]
    fn reading_order_two_columns_still_column_major() {
        // 相邻行 x 有重叠（栏之间），保留列主序
        let boxes = [
            rect(200.0, 100.0, 200.0, 20.0), // 左栏 1
            rect(600.0, 100.0, 200.0, 20.0), // 右栏 1
            rect(200.0, 200.0, 200.0, 20.0), // 左栏 2
            rect(600.0, 200.0, 200.0, 20.0), // 右栏 2
        ];
        assert_eq!(reading_order(&boxes), vec![0, 2, 1, 3], "列主序仍生效");
    }

    #[test]
    fn reading_order_rotated_box_uses_axis_aligned_extent() {
        // 45° 旋转的框：x 区间按四角投影计算，不与水平框误聚类
        let vertical = RotatedRect {
            center: Point::new(600.0, 100.0),
            width: 200.0,
            height: 20.0,
            angle: std::f32::consts::FRAC_PI_2,
        };
        let boxes = [
            rect(100.0, 100.0, 200.0, 20.0),
            vertical, // x 投影很窄（~20px 宽），但 y 覆盖大
        ];
        let order = reading_order(&boxes);
        assert_eq!(order.len(), 2);
    }
}
