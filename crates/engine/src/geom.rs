//! 二维计算几何：凸包、最小外接旋转矩形、点与旋转矩形的关系。
//!
//! 坐标系：图像坐标，x 向右，y 向下。所有坐标为 `f32`。

/// 二维点。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    fn sub(self, o: Point) -> Point {
        Point::new(self.x - o.x, self.y - o.y)
    }
}

/// 最小外接旋转矩形。
///
/// - `width` 沿 `angle` 方向（从 +x 轴转向 +y 轴为正，弧度），且恒有 `width >= height`。
/// - `angle` 归一化到 `(-PI/2, PI/2]`。
/// - 局部坐标 `(lx, ly)` 映射到世界坐标：`center + lx * (cos a, sin a) + ly * (-sin a, cos a)`。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RotatedRect {
    pub center: Point,
    pub width: f32,
    pub height: f32,
    pub angle: f32,
}

/// 向量 `o->a` 与 `o->b` 的叉积。
#[inline]
fn cross(o: Point, a: Point, b: Point) -> f32 {
    let da = a.sub(o);
    let db = b.sub(o);
    da.x * db.y - da.y * db.x
}

/// 去除 NaN / 无穷大的点，按 (x, y) 排序并去重，结果写入 `out`（先清空，复用其容量）。
fn clean_sorted_into(points: &[Point], out: &mut Vec<Point>) {
    out.clear();
    out.extend(points.iter().copied().filter(|p| p.x.is_finite() && p.y.is_finite()));
    out.sort_by(|a, b| {
        a.x.partial_cmp(&b.x)
            .expect("已过滤非有限值")
            .then(a.y.partial_cmp(&b.y).expect("已过滤非有限值"))
    });
    out.dedup();
}

/// 凸包（Andrew 单调链），去掉共线的中间点。
///
/// 返回顺序：从最左的点出发，先沿上边缘（y 较小）走到最右点，再沿下边缘回来。
/// 非有限坐标的点被忽略。少于 3 个点时原样返回。
pub fn convex_hull(points: &[Point]) -> Vec<Point> {
    let (mut scratch, mut hull) = (Vec::new(), Vec::new());
    convex_hull_into(points, &mut scratch, &mut hull);
    hull
}

/// 同 [`convex_hull`]，但排序用的临时缓冲 `scratch` 与结果 `hull` 都由调用方提供（先清空，复用容量）。
pub fn convex_hull_into(points: &[Point], scratch: &mut Vec<Point>, hull: &mut Vec<Point>) {
    clean_sorted_into(points, scratch);
    hull.clear();
    let n = scratch.len();
    if n <= 2 {
        hull.extend_from_slice(scratch);
        return;
    }
    hull.reserve(2 * n);
    for &p in scratch.iter() {
        while hull.len() >= 2 && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
            hull.pop();
        }
        hull.push(p);
    }
    // 下一个循环不得弹出下边缘的结果
    let lower_size = hull.len() + 1;
    for &p in scratch.iter().rev().skip(1) {
        while hull.len() >= lower_size
            && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0
        {
            hull.pop();
        }
        hull.push(p);
    }
    hull.pop(); // 首尾是同一个点
}

/// 把角度归一化到 `(-PI/2, PI/2]`。
fn normalize_angle(mut a: f32) -> f32 {
    const PI: f32 = std::f32::consts::PI;
    while a > PI / 2.0 {
        a -= PI;
    }
    while a <= -PI / 2.0 {
        a += PI;
    }
    a
}

/// 凸多边形的最小面积外接矩形（对每条边方向做投影，取面积最小者）。
///
/// `hull` 必须是 [`convex_hull`] 的输出（凸、无重复相邻点）。空输入返回 `None`。
pub fn min_area_rect(hull: &[Point]) -> Option<RotatedRect> {
    let n = hull.len();
    match n {
        0 => return None,
        1 => {
            return Some(RotatedRect { center: hull[0], width: 0.0, height: 0.0, angle: 0.0 });
        }
        2 => {
            let dx = hull[1].x - hull[0].x;
            let dy = hull[1].y - hull[0].y;
            return Some(RotatedRect {
                center: Point::new((hull[0].x + hull[1].x) / 2.0, (hull[0].y + hull[1].y) / 2.0),
                width: (dx * dx + dy * dy).sqrt(),
                height: 0.0,
                angle: normalize_angle(dy.atan2(dx)),
            });
        }
        _ => {}
    }

    // (area, center, w, h, angle)
    let mut best: Option<(f32, Point, f32, f32, f32)> = None;
    for i in 0..n {
        let a = hull[i];
        let b = hull[(i + 1) % n];
        let ux = b.x - a.x;
        let uy = b.y - a.y;
        let len = (ux * ux + uy * uy).sqrt();
        if len <= f32::EPSILON {
            continue;
        }
        let (ux, uy) = (ux / len, uy / len);
        let (vx, vy) = (-uy, ux);
        let (mut umin, mut umax) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut vmin, mut vmax) = (f32::INFINITY, f32::NEG_INFINITY);
        for &p in hull {
            let dx = p.x - a.x;
            let dy = p.y - a.y;
            let u = dx * ux + dy * uy;
            let v = dx * vx + dy * vy;
            umin = umin.min(u);
            umax = umax.max(u);
            vmin = vmin.min(v);
            vmax = vmax.max(v);
        }
        let area = (umax - umin) * (vmax - vmin);
        // 容差：面积几乎相同时保留先找到的方向
        let better = match best {
            None => true,
            Some((best_area, ..)) => area < best_area * (1.0 - 1e-6),
        };
        if better {
            let (uc, vc) = ((umin + umax) / 2.0, (vmin + vmax) / 2.0);
            let center = Point::new(a.x + uc * ux + vc * vx, a.y + uc * uy + vc * vy);
            best = Some((area, center, umax - umin, vmax - vmin, uy.atan2(ux)));
        }
    }
    let (area, center, mut w, mut h, mut angle) = best?;
    debug_assert!(area.is_finite(), "最小外接矩形面积应为有限值");
    if w < h {
        std::mem::swap(&mut w, &mut h);
        angle += std::f32::consts::FRAC_PI_2;
    }
    Some(RotatedRect { center, width: w, height: h, angle: normalize_angle(angle) })
}

/// 矩形四个角：局部坐标 `(-w/2,-h/2) (w/2,-h/2) (w/2,h/2) (-w/2,h/2)` 变换到世界坐标。
/// 水平文本时依次为 左上、右上、右下、左下。
pub fn rect_corners(rect: RotatedRect) -> [Point; 4] {
    let (c, s) = (rect.angle.cos(), rect.angle.sin());
    let (hw, hh) = (rect.width / 2.0, rect.height / 2.0);
    [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)].map(|(lx, ly)| {
        Point::new(rect.center.x + lx * c - ly * s, rect.center.y + lx * s + ly * c)
    })
}

/// 点是否在矩形内（含边界，容差 1e-3）。
pub fn rect_contains(rect: RotatedRect, p: Point) -> bool {
    rect_contains_cs(rect, rect.angle.cos(), rect.angle.sin(), p)
}

/// 同 [`rect_contains`]，但 `c = cos(angle)`、`s = sin(angle)` 由调用方预先算好。
/// 在对同一矩形反复判断大量点的内层循环里使用，避免每个点都重算三角函数；结果与 `rect_contains` 逐位一致。
#[inline]
pub fn rect_contains_cs(rect: RotatedRect, c: f32, s: f32, p: Point) -> bool {
    let dx = p.x - rect.center.x;
    let dy = p.y - rect.center.y;
    let lx = dx * c + dy * s;
    let ly = -dx * s + dy * c;
    const EPS: f32 = 1e-3;
    lx.abs() <= rect.width / 2.0 + EPS && ly.abs() <= rect.height / 2.0 + EPS
}

/// 多边形面积（鞋带公式，取绝对值）。少于 3 个点返回 0。
pub fn polygon_area(poly: &[Point]) -> f32 {
    if poly.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    let n = poly.len();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        sum += a.x * b.y - b.x * a.y;
    }
    (sum / 2.0).abs()
}

/// 闭合多边形周长（含最后一点回到第一点的边）。
pub fn polygon_perimeter(poly: &[Point]) -> f32 {
    match poly.len() {
        0 | 1 => 0.0,
        2 => dist(poly[0], poly[1]),
        n => (0..n).map(|i| dist(poly[i], poly[(i + 1) % n])).sum(),
    }
}

fn dist(a: Point, b: Point) -> f32 {
    let d = a.sub(b);
    (d.x * d.x + d.y * d.y).sqrt()
}

/// 点是否在凸四边形内（顶点按环绕顺序给出，含边界，容差 1e-3）。
pub fn point_in_quad(quad: [Point; 4], p: Point) -> bool {
    let orient = cross(quad[0], quad[1], quad[2]);
    if orient == 0.0 {
        // 退化四边形：拆成两个三角形判断
        return tri_contains(quad[0], quad[1], quad[2], p)
            || tri_contains(quad[0], quad[2], quad[3], p);
    }
    let sign = if orient > 0.0 { 1.0 } else { -1.0 };
    for i in 0..4 {
        let (a, b) = (quad[i], quad[(i + 1) % 4]);
        let len = dist(a, b);
        if len <= f32::EPSILON {
            continue;
        }
        // 到边所在直线的有向距离（朝内为正），与边的长度无关
        if sign * cross(a, b, p) / len < -1e-3 {
            return false;
        }
    }
    true
}

fn tri_contains(a: Point, b: Point, c: Point, p: Point) -> bool {
    let s = cross(a, b, c);
    if s == 0.0 {
        return false;
    }
    cross(a, b, p) * s >= -1e-3 && cross(b, c, p) * s >= -1e-3 && cross(c, a, p) * s >= -1e-3
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::{FRAC_PI_2, PI};

    /// 确定性伪随机数（LCG），测试专用，不引入 rand。
    struct Lcg(u64);
    impl Lcg {
        fn new(seed: u64) -> Self {
            Self(seed | 1)
        }
        fn next_u32(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }
        fn next_f32(&mut self, min: f32, max: f32) -> f32 {
            min + (self.next_u32() as f32 / u32::MAX as f32) * (max - min)
        }
    }

    fn p(x: f32, y: f32) -> Point {
        Point::new(x, y)
    }

    fn assert_close(a: f32, b: f32, eps: f32, what: &str) {
        assert!((a - b).abs() <= eps, "{what}：期望 {b}，实际 {a}（容差 {eps}）");
    }

    fn rotate(pt: Point, angle: f32) -> Point {
        let (c, s) = (angle.cos(), angle.sin());
        p(pt.x * c - pt.y * s, pt.x * s + pt.y * c)
    }

    fn rect_of(pts: &[Point]) -> RotatedRect {
        min_area_rect(&convex_hull(pts)).expect("非空点集应有外接矩形")
    }

    // ---------------- convex_hull ----------------

    #[test]
    fn convex_hull_empty() {
        assert!(convex_hull(&[]).is_empty(), "空输入应返回空");
    }

    #[test]
    fn convex_hull_single_and_duplicate() {
        assert_eq!(convex_hull(&[p(1.0, 2.0)]).len(), 1);
        assert_eq!(
            convex_hull(&[p(1.0, 2.0), p(1.0, 2.0), p(1.0, 2.0)]).len(),
            1,
            "重复点应合并为一个"
        );
    }

    #[test]
    fn convex_hull_two_points() {
        let h = convex_hull(&[p(2.0, 2.0), p(0.0, 0.0)]);
        assert_eq!(h, vec![p(0.0, 0.0), p(2.0, 2.0)], "两个点按 x 排序原样返回");
    }

    #[test]
    fn convex_hull_collinear_keeps_extremes_only() {
        let h = convex_hull(&[p(0.0, 0.0), p(1.0, 1.0), p(2.0, 2.0), p(3.0, 3.0)]);
        assert_eq!(h.len(), 2, "共线点只应保留两端，实际 {h:?}");
        assert_eq!(h[0], p(0.0, 0.0));
        assert_eq!(h[1], p(3.0, 3.0));
    }

    #[test]
    fn convex_hull_square_drops_interior_and_edge_points() {
        let pts = [
            p(0.0, 0.0),
            p(10.0, 0.0),
            p(10.0, 10.0),
            p(0.0, 10.0),
            p(5.0, 5.0),  // 内部
            p(5.0, 0.0),  // 上边中点
            p(10.0, 5.0), // 右边中点
        ];
        let h = convex_hull(&pts);
        assert_eq!(h.len(), 4, "内部点和边上的共线点都应去掉，实际 {h:?}");
        for corner in [p(0.0, 0.0), p(10.0, 0.0), p(10.0, 10.0), p(0.0, 10.0)] {
            assert!(h.contains(&corner), "凸包应包含角点 {corner:?}");
        }
    }

    #[test]
    fn convex_hull_order_starts_leftmost_along_top() {
        let h = convex_hull(&[p(0.0, 5.0), p(5.0, 0.0), p(10.0, 5.0), p(5.0, 10.0)]);
        assert_eq!(h.len(), 4);
        assert_eq!(h[0], p(0.0, 5.0), "起点应为最左点");
        assert_eq!(h[1], p(5.0, 0.0), "应先沿上边缘（y 小）走");
        assert_eq!(h[2], p(10.0, 5.0));
        assert_eq!(h[3], p(5.0, 10.0));
    }

    #[test]
    fn convex_hull_nan_filtered() {
        let h = convex_hull(&[p(0.0, 0.0), p(f32::NAN, 1.0), p(2.0, 2.0), p(f32::INFINITY, 0.0)]);
        assert_eq!(h, vec![p(0.0, 0.0), p(2.0, 2.0)], "NaN/inf 点应被忽略");
    }

    #[test]
    fn convex_hull_random_points_inside_or_on() {
        let mut rng = Lcg::new(7);
        for _ in 0..30 {
            let pts: Vec<Point> =
                (0..150).map(|_| p(rng.next_f32(-50.0, 50.0), rng.next_f32(-50.0, 50.0))).collect();
            let hull = convex_hull(&pts);
            assert!(hull.len() >= 3, "150 个随机点的凸包应至少 3 个点");
            for &q in &pts {
                let inside =
                    (0..hull.len()).all(|i| cross(hull[i], hull[(i + 1) % hull.len()], q) >= -1e-2);
                assert!(inside, "输入点 {q:?} 必须在凸包内或边上，凸包 {hull:?}");
            }
        }
    }

    // ---------------- min_area_rect ----------------

    #[test]
    fn min_area_rect_empty_and_single() {
        assert!(min_area_rect(&[]).is_none(), "空输入返回 None");
        let r = min_area_rect(&[p(3.0, 4.0)]).unwrap();
        assert_eq!(r.center, p(3.0, 4.0));
        assert_eq!(r.width, 0.0);
        assert_eq!(r.height, 0.0);
    }

    #[test]
    fn min_area_rect_two_points() {
        let r = min_area_rect(&[p(0.0, 0.0), p(3.0, 4.0)]).unwrap();
        assert_close(r.width, 5.0, 1e-4, "两点间距离");
        assert_eq!(r.height, 0.0);
        assert_close(r.center.x, 1.5, 1e-5, "中心 x");
        assert_close(r.center.y, 2.0, 1e-5, "中心 y");
        assert_close(r.angle, (4.0f32).atan2(3.0), 1e-5, "角度");
    }

    #[test]
    fn min_area_rect_axis_aligned_square() {
        let r = rect_of(&[p(0.0, 0.0), p(4.0, 0.0), p(4.0, 4.0), p(0.0, 4.0), p(2.0, 1.0)]);
        assert_close(r.width, 4.0, 1e-3, "宽");
        assert_close(r.height, 4.0, 1e-3, "高");
        assert!(
            r.angle.abs() < 1e-4 || (r.angle - FRAC_PI_2).abs() < 1e-4,
            "正方形的角度应为 0 或 90°，实际 {}",
            r.angle
        );
        assert_close(r.center.x, 2.0, 1e-3, "中心 x");
        assert_close(r.center.y, 2.0, 1e-3, "中心 y");
    }

    #[test]
    fn min_area_rect_axis_aligned_rectangle() {
        let r = rect_of(&[p(0.0, 0.0), p(10.0, 0.0), p(10.0, 4.0), p(0.0, 4.0)]);
        assert_close(r.width, 10.0, 1e-3, "宽");
        assert_close(r.height, 4.0, 1e-3, "高");
        assert!(r.width >= r.height, "宽应不小于高");
        assert_close(r.angle, 0.0, 1e-4, "角度应为 0");
    }

    #[test]
    fn min_area_rect_rotated_rectangle() {
        let base = [p(-5.0, -2.0), p(5.0, -2.0), p(5.0, 2.0), p(-5.0, 2.0)];
        for deg in [30.0_f32, 45.0, 90.0, 120.0, -37.0] {
            let a = deg.to_radians();
            let pts: Vec<Point> = base.iter().map(|&q| rotate(q, a)).collect();
            let r = rect_of(&pts);
            assert_close(r.width, 10.0, 1e-2, "旋转 {deg}° 后宽");
            assert_close(r.height, 4.0, 1e-2, "旋转 {deg}° 后高");
            assert_close(r.center.x, 0.0, 1e-2, "旋转 {deg}° 后中心 x");
            assert_close(r.center.y, 0.0, 1e-2, "旋转 {deg}° 后中心 y");
            assert!(rect_contains_all(r, &pts), "旋转 {deg}° 后矩形应包含所有点");
        }
    }

    fn rect_contains_all(rect: RotatedRect, pts: &[Point]) -> bool {
        pts.iter().all(|&q| rect_contains(rect, q))
    }

    #[test]
    fn min_area_rect_angle_normalized() {
        let mut rng = Lcg::new(11);
        for _ in 0..200 {
            let pts: Vec<Point> =
                (0..60).map(|_| p(rng.next_f32(-10.0, 10.0), rng.next_f32(-10.0, 10.0))).collect();
            let r = rect_of(&pts);
            assert!(
                r.angle > -PI / 2.0 && r.angle <= PI / 2.0,
                "角度应在 (-90°, 90°]，实际 {}",
                r.angle
            );
            assert!(r.width >= r.height, "宽应 ≥ 高");
            assert!(rect_contains_all(r, &pts), "矩形应包含所有输入点");
        }
    }

    #[test]
    fn min_area_rect_random_vs_brute_force() {
        let mut rng = Lcg::new(42);
        for _ in 0..20 {
            let pts: Vec<Point> =
                (0..200).map(|_| p(rng.next_f32(-30.0, 30.0), rng.next_f32(-30.0, 30.0))).collect();
            let r = rect_of(&pts);
            let (w, h) = (r.width, r.height);

            // 暴力：每 0.1° 枚举一个方向，旋转所有点后取轴对齐包围盒
            let mut best = f32::MAX;
            let steps = 1800;
            for s in 0..steps {
                let a = (s as f32 / steps as f32) * PI;
                let (c, sn) = (a.cos(), a.sin());
                let (mut x0, mut y0) = (f32::MAX, f32::MAX);
                let (mut x1, mut y1) = (f32::MIN, f32::MIN);
                for &q in &pts {
                    let x = q.x * c + q.y * sn;
                    let y = -q.x * sn + q.y * c;
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x);
                    y1 = y1.max(y);
                }
                best = best.min((x1 - x0) * (y1 - y0));
            }
            assert!(
                w * h <= best * 1.05 + 1e-3,
                "旋转卡壳结果 {w}x{h}={} 应不比暴力 {best} 差 5% 以上",
                w * h
            );
        }
    }

    #[test]
    fn min_area_rect_bounding_area_between_hull_and_aabb() {
        let mut rng = Lcg::new(99);
        for _ in 0..100 {
            let pts: Vec<Point> =
                (0..80).map(|_| p(rng.next_f32(-20.0, 20.0), rng.next_f32(-20.0, 20.0))).collect();
            let hull = convex_hull(&pts);
            let r = min_area_rect(&hull).unwrap();
            let rect_area = r.width * r.height;
            assert!(
                rect_area >= polygon_area(&hull) * 0.99 - 1e-3,
                "外接矩形面积 {rect_area} 不应小于凸包面积 {}",
                polygon_area(&hull)
            );
            let xs: Vec<f32> = pts.iter().map(|q| q.x).collect();
            let ys: Vec<f32> = pts.iter().map(|q| q.y).collect();
            let aabb = (xs.iter().cloned().fold(f32::MIN, f32::max)
                - xs.iter().cloned().fold(f32::MAX, f32::min))
                * (ys.iter().cloned().fold(f32::MIN, f32::max)
                    - ys.iter().cloned().fold(f32::MAX, f32::min));
            assert!(rect_area <= aabb + 1e-2, "外接矩形面积不应超过轴对齐包围盒 {aabb}");
        }
    }

    // ---------------- rect_corners ----------------

    #[test]
    fn rect_corners_axis_aligned() {
        let r = RotatedRect { center: p(10.0, 20.0), width: 8.0, height: 4.0, angle: 0.0 };
        let c = rect_corners(r);
        assert_eq!(c[0], p(6.0, 18.0), "左上");
        assert_eq!(c[1], p(14.0, 18.0), "右上");
        assert_eq!(c[2], p(14.0, 22.0), "右下");
        assert_eq!(c[3], p(6.0, 22.0), "左下");
    }

    #[test]
    fn rect_corners_90_degrees_same_corner_set() {
        let a = RotatedRect { center: p(0.0, 0.0), width: 8.0, height: 4.0, angle: 0.0 };
        // 同一个矩形的另一种表示：宽高互换 + 旋转 90°（宽 4 沿 y 轴，高 8 沿 -x 轴）
        let b = RotatedRect { center: p(0.0, 0.0), width: 4.0, height: 8.0, angle: FRAC_PI_2 };
        let mut ca = rect_corners(a).to_vec();
        let mut cb = rect_corners(b).to_vec();
        let key = |q: &Point| (q.x, q.y);
        ca.sort_by(|x, y| key(x).partial_cmp(&key(y)).unwrap());
        cb.sort_by(|x, y| key(x).partial_cmp(&key(y)).unwrap());
        for (x, y) in ca.iter().zip(cb.iter()) {
            assert_close(x.x, y.x, 1e-3, "90° 表示法的角点 x");
            assert_close(x.y, y.y, 1e-3, "90° 表示法的角点 y");
        }
    }

    #[test]
    fn rect_corners_equidistant_from_center() {
        let mut rng = Lcg::new(5);
        for _ in 0..50 {
            let r = RotatedRect {
                center: p(rng.next_f32(-5.0, 5.0), rng.next_f32(-5.0, 5.0)),
                width: rng.next_f32(1.0, 20.0),
                height: rng.next_f32(0.0, 20.0),
                angle: rng.next_f32(-1.5, 1.5),
            };
            let expect = ((r.width / 2.0).powi(2) + (r.height / 2.0).powi(2)).sqrt();
            for c in rect_corners(r) {
                let d = dist(c, r.center);
                assert_close(d, expect, 1e-3, "角点到中心距离");
            }
        }
    }

    // ---------------- rect_contains ----------------

    #[test]
    fn rect_contains_basic() {
        let r = RotatedRect { center: p(0.0, 0.0), width: 10.0, height: 4.0, angle: 0.0 };
        assert!(rect_contains(r, p(0.0, 0.0)), "中心在内部");
        for c in rect_corners(r) {
            assert!(rect_contains(r, c), "角点 {c:?} 应算在矩形内（含边界）");
        }
        assert!(!rect_contains(r, p(5.1, 0.0)), "右侧外 0.1 应在矩形外");
        assert!(!rect_contains(r, p(-5.1, 0.0)), "左侧外 0.1 应在矩形外");
        assert!(!rect_contains(r, p(0.0, 2.1)), "下方外 0.1 应在矩形外");
        assert!(!rect_contains(r, p(0.0, -2.1)), "上方外 0.1 应在矩形外");
        assert!(rect_contains(r, p(5.0, 2.0)), "恰好落在角点上应算在矩形内");
        assert!(!rect_contains(r, p(5.05, 2.05)), "角外 0.05 应在矩形外");
    }

    #[test]
    fn rect_contains_random_vs_reference() {
        let mut rng = Lcg::new(3);
        for _ in 0..100 {
            let r = RotatedRect {
                center: p(rng.next_f32(-5.0, 5.0), rng.next_f32(-5.0, 5.0)),
                width: rng.next_f32(0.5, 10.0),
                height: rng.next_f32(0.5, 10.0),
                angle: rng.next_f32(-1.5, 1.5),
            };
            let quad = rect_corners(r);
            for _ in 0..200 {
                let q = p(rng.next_f32(-12.0, 12.0), rng.next_f32(-12.0, 12.0));
                // 独立参考实现：先转到局部坐标再比较（手写 sin/cos，不复用被测代码）
                let (c, s) = (r.angle.cos(), r.angle.sin());
                let (dx, dy) = (q.x - r.center.x, q.y - r.center.y);
                let (lx, ly) = (dx * c + dy * s, -dx * s + dy * c);
                let inside = lx.abs() <= r.width / 2.0 + 1e-3 && ly.abs() <= r.height / 2.0 + 1e-3;
                assert_eq!(rect_contains(r, q), inside, "点 {q:?} 矩形 {r:?}");
                assert_eq!(
                    point_in_quad(quad, q),
                    inside,
                    "point_in_quad 与 rect_contains 应一致：点 {q:?}"
                );
            }
        }
    }

    // ---------------- polygon_area / perimeter ----------------

    #[test]
    fn polygon_area_and_perimeter_basic() {
        let square = [p(0.0, 0.0), p(3.0, 0.0), p(3.0, 3.0), p(0.0, 3.0)];
        assert_close(polygon_area(&square), 9.0, 1e-4, "正方形面积");
        assert_close(polygon_perimeter(&square), 12.0, 1e-4, "正方形周长");
        let tri = [p(0.0, 0.0), p(4.0, 0.0), p(0.0, 3.0)];
        assert_close(polygon_area(&tri), 6.0, 1e-4, "三角形面积");
        assert_close(polygon_perimeter(&tri), 12.0, 1e-4, "三角形周长");
        assert_eq!(polygon_area(&[]), 0.0);
        assert_eq!(polygon_area(&[p(1.0, 1.0)]), 0.0);
        assert_eq!(polygon_perimeter(&[]), 0.0);
        assert_eq!(polygon_perimeter(&[p(1.0, 1.0)]), 0.0);
        assert_close(polygon_perimeter(&[p(0.0, 0.0), p(3.0, 4.0)]), 5.0, 1e-4, "两点周长");
    }

    // ---------------- point_in_quad ----------------

    #[test]
    fn point_in_quad_axis_aligned_and_rotated() {
        let quad = [p(0.0, 0.0), p(10.0, 0.0), p(10.0, 4.0), p(0.0, 4.0)];
        assert!(point_in_quad(quad, p(5.0, 2.0)), "内部点");
        assert!(point_in_quad(quad, p(0.0, 0.0)), "顶点");
        assert!(point_in_quad(quad, p(5.0, 4.0)), "边上的点");
        assert!(!point_in_quad(quad, p(10.1, 2.0)), "外部点");
        assert!(!point_in_quad(quad, p(5.0, -0.1)), "外部点（上方）");

        let a = 0.6;
        let rot: [Point; 4] =
            [p(-3.0, -1.0), p(3.0, -1.0), p(3.0, 1.0), p(-3.0, 1.0)].map(|q| rotate(q, a));
        assert!(point_in_quad(rot, rotate(p(2.0, 0.5), a)), "旋转四边形内部点");
        assert!(!point_in_quad(rot, rotate(p(3.5, 0.5), a)), "旋转四边形外部点");
    }
}
