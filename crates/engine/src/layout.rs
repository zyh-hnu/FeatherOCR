//! 阅读顺序排序（简化版）。
//!
//! 把文本框按"视觉行"分组：垂直中心相近的框归为同一行，行内按 x 排序，行间按 y 排序。
//! 对单栏文本（绝大多数截图）效果正确；多栏排版的精细处理（移植 Umi-OCR 的 GapTree 算法）留待后续。

use crate::geom::RotatedRect;

/// 返回按阅读顺序排列的下标。
pub fn reading_order(boxes: &[RotatedRect]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..boxes.len()).collect();
    idx.sort_by(|&a, &b| {
        boxes[a]
            .center
            .y
            .total_cmp(&boxes[b].center.y)
            .then(boxes[a].center.x.total_cmp(&boxes[b].center.x))
    });
    // 每个视觉行：(成员下标, y 中心和, 高度和)
    let mut lines: Vec<(Vec<usize>, f32, f32)> = Vec::new();
    for i in idx {
        let b = &boxes[i];
        let h = b.height.min(b.width).max(1.0);
        let join = lines.iter_mut().find(|(m, sy, sh)| {
            let n = m.len() as f32;
            let (ly, lh) = (sy / n, sh / n);
            (b.center.y - ly).abs() <= 0.6 * lh.max(h)
        });
        match join {
            Some((m, sy, sh)) => {
                m.push(i);
                *sy += b.center.y;
                *sh += h;
            }
            None => lines.push((vec![i], b.center.y, h)),
        }
    }
    lines.sort_by(|a, b| (a.1 / a.0.len() as f32).total_cmp(&(b.1 / b.0.len() as f32)));
    let mut out = Vec::with_capacity(boxes.len());
    for (m, ..) in lines {
        let mut m = m;
        m.sort_by(|&a, &b| boxes[a].center.x.total_cmp(&boxes[b].center.x));
        out.extend(m);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Point;

    fn rect(cx: f32, cy: f32, w: f32, h: f32) -> RotatedRect {
        RotatedRect { center: Point::new(cx, cy), width: w, height: h, angle: 0.0 }
    }

    #[test]
    fn reading_order_empty() {
        assert!(reading_order(&[]).is_empty());
    }

    #[test]
    fn reading_order_two_rows_left_to_right() {
        // 乱序给出：第二行右、第一行右、第一行左、第二行左
        let boxes = [
            rect(300.0, 200.0, 100.0, 20.0),
            rect(250.0, 100.0, 100.0, 20.0),
            rect(50.0, 100.0, 100.0, 20.0),
            rect(40.0, 200.0, 100.0, 20.0),
        ];
        assert_eq!(reading_order(&boxes), vec![2, 1, 3, 0], "先第一行从左到右，再第二行");
    }

    #[test]
    fn reading_order_same_line_tolerates_jitter() {
        let boxes = [
            rect(50.0, 100.0, 80.0, 20.0),
            rect(200.0, 103.0, 80.0, 20.0),
            rect(350.0, 98.0, 80.0, 20.0),
        ];
        assert_eq!(reading_order(&boxes), vec![0, 1, 2], "几个像素的上下抖动不应拆成多行");
    }

    #[test]
    fn reading_order_single_and_two_columns_limitation() {
        assert_eq!(reading_order(&[rect(5.0, 5.0, 10.0, 10.0)]), vec![0]);
        // 双栏同行：简化算法会把它们排在同一视觉行（已知局限，左栏先）
        let boxes = [
            rect(600.0, 100.0, 200.0, 20.0),
            rect(100.0, 100.0, 200.0, 20.0),
            rect(100.0, 200.0, 200.0, 20.0),
        ];
        assert_eq!(reading_order(&boxes), vec![1, 0, 2]);
    }
}
