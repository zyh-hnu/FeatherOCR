//! 段落合并：区分硬换行（段落边界）与软换行（排版自动折行）。
//!
//! 只依赖识别结果里已有的框与文本，不重跑模型；结果窗口切换「按原行 / 合并段落」时
//! 仅需重新调用 [`merge_paragraphs`]。
//!
//! 判定一行 `cur` 是上一行 `prev` 的软换行续行，需同时满足（单位 `h` = 两行较高者的行高）：
//! 1. 纵向紧邻：`prev` 底到 `cur` 顶的间距在 `[-0.5h, 0.9h]`（段间距通常更大；负得太多说明并排的栏）；
//! 2. 字号一致：两行行高之比 ≤ 1.35（标题 / 正文不会被并）；
//! 3. 左边界对齐：`cur` 左边界相对本段最左边界在 `[-3h, +1.2h]`（右缩进 > 1.2h 视为新段首行缩进；
//!    首行缩进后的续行回到左边界则允许）；
//! 4. `prev` 是「写满」的行：宽度 ≥ 6h，且右边缘距同栏最右边缘不超过 3h（短行说明作者主动换行）；
//! 5. `cur` 不以列表符号（`•` / `- ` / `1.` / `1、` 等）开头。
//!
//! 软换行处按 [`post::line_joiner`] 补分隔（中文不补、英文补空格）；行尾连字符 `-` 后接小写字母时
//! 保留连字符、不补空格（`inter-` + `national` → `inter-national`），不擅自删除原文字符。

use crate::{TextBox, layout, post};

/// 两行行高之比上限。
const MAX_HEIGHT_RATIO: f32 = 1.35;
/// 软换行最大行间距（÷ 行高）。
const MAX_LINE_GAP: f32 = 0.9;
/// 允许的最大负间距（÷ 行高）：更小说明两行在纵向上并排。
const MIN_LINE_GAP: f32 = -0.5;
/// 续行相对段落左边界的最大右缩进（÷ 行高）。
const MAX_INDENT: f32 = 1.2;
/// 续行相对段落左边界的最大左缩出（÷ 行高）。
const MAX_OUTDENT: f32 = 3.0;
/// 「写满」的行右边缘距同栏最右边缘的容差（÷ 行高）。
const FULL_LINE_SLACK: f32 = 3.0;
/// 能作为折行上一行的最小宽度（÷ 行高）：过短的行（菜单项、按钮）不并。
const MIN_WRAP_WIDTH: f32 = 6.0;
/// 两行水平投影重叠占较窄者的比例下限（判定「同栏」）。
const SAME_COLUMN_OVERLAP: f32 = 0.5;

#[derive(Clone, Copy, Debug)]
struct Bounds {
    x0: f32,
    x1: f32,
    y0: f32,
    y1: f32,
}

impl Bounds {
    fn of(b: &TextBox) -> Self {
        let mut r = Bounds {
            x0: f32::INFINITY,
            x1: f32::NEG_INFINITY,
            y0: f32::INFINITY,
            y1: f32::NEG_INFINITY,
        };
        for p in &b.quad {
            r.x0 = r.x0.min(p.x);
            r.x1 = r.x1.max(p.x);
            r.y0 = r.y0.min(p.y);
            r.y1 = r.y1.max(p.y);
        }
        r
    }

    fn union(self, o: Bounds) -> Bounds {
        Bounds {
            x0: self.x0.min(o.x0),
            x1: self.x1.max(o.x1),
            y0: self.y0.min(o.y0),
            y1: self.y1.max(o.y1),
        }
    }

    fn width(self) -> f32 {
        self.x1 - self.x0
    }

    fn height(self) -> f32 {
        self.y1 - self.y0
    }

    fn tuple(self) -> (f32, f32, f32, f32) {
        (self.x0, self.x1, self.y0, self.y1)
    }
}

/// 视觉上的一行（同行碎片已按 `same_line` 拼好）。
struct Line {
    text: String,
    b: Bounds,
}

/// 与 `Engine` 输出 `text` 相同的同行拼接，但保留每行的包围盒。
fn group_lines(boxes: &[TextBox], cjk_spaces: bool) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    let mut prev: Option<Bounds> = None;
    for tb in boxes {
        let bb = Bounds::of(tb);
        match (lines.last_mut(), prev) {
            (Some(l), Some(p)) if layout::same_line_bounds(p.tuple(), bb.tuple()) => {
                let sep = post::line_joiner(&l.text, &tb.text, cjk_spaces);
                l.text.push_str(sep);
                l.text.push_str(&tb.text);
                l.b = l.b.union(bb);
            }
            _ => lines.push(Line { text: tb.text.clone(), b: bb }),
        }
        prev = Some(bb);
    }
    lines
}

/// 文本是否以列表符号开头（项目符号 / 编号），这类行总是新起一项。
fn starts_new_item(text: &str) -> bool {
    let mut it = text.chars();
    let Some(c) = it.next() else { return false };
    match c {
        '•' | '·' | '●' | '○' | '■' | '□' | '◆' | '◇' | '▪' | '▶' | '►' => {
            true
        }
        '-' | '–' | '—' | '*' | '+' => it.next().is_some_and(char::is_whitespace),
        c if c.is_ascii_digit() => {
            let rest = text.trim_start_matches(|c: char| c.is_ascii_digit());
            if text.len() - rest.len() > 3 {
                return false;
            }
            let mut r = rest.chars();
            match r.next() {
                Some('、') | Some('）') => true,
                // `3.14`、`2).5` 这类数字不是编号：标记后不能紧跟数字
                Some('.') | Some(')') => !r.next().is_some_and(|n| n.is_ascii_digit()),
                _ => false,
            }
        }
        _ => false,
    }
}

/// `cur` 是否为 `prev` 的软换行续行。`para_left` 为当前段落已出现的最左边界。
fn is_soft_wrap(prev: &Line, cur: &Line, para_left: f32, all: &[Line]) -> bool {
    let (ph, ch) = (prev.b.height(), cur.b.height());
    if ph <= 0.0 || ch <= 0.0 || starts_new_item(&cur.text) {
        return false;
    }
    let (h_min, h) = (ph.min(ch), ph.max(ch));
    if h > h_min * MAX_HEIGHT_RATIO {
        return false;
    }
    let gap = cur.b.y0 - prev.b.y1;
    if gap > MAX_LINE_GAP * h || gap < MIN_LINE_GAP * h {
        return false;
    }
    let dx = cur.b.x0 - para_left;
    if dx > MAX_INDENT * h || dx < -MAX_OUTDENT * h {
        return false;
    }
    if prev.b.width() < MIN_WRAP_WIDTH * h {
        return false;
    }
    // 同栏最右边缘：与 prev 水平投影明显重叠的所有行的右边缘最大值
    let col_right = all
        .iter()
        .filter(|o| {
            let overlap = o.b.x1.min(prev.b.x1) - o.b.x0.max(prev.b.x0);
            overlap >= SAME_COLUMN_OVERLAP * o.b.width().min(prev.b.width())
        })
        .map(|o| o.b.x1)
        .fold(prev.b.x1, f32::max);
    prev.b.x1 + FULL_LINE_SLACK * h >= col_right
}

/// 软换行处接上 `next`。
fn join_soft(out: &mut String, next: &str, cjk_spaces: bool) {
    let mut rev = out.chars().rev();
    let (last, before) = (rev.next(), rev.next());
    let hyphen_wrap = last == Some('-')
        && before.is_some_and(|c| c.is_ascii_alphabetic())
        && next.chars().next().is_some_and(|c| c.is_ascii_lowercase());
    if !hyphen_wrap {
        let sep = post::line_joiner(out, next, cjk_spaces);
        out.push_str(sep);
    }
    out.push_str(next);
}

/// 把按阅读顺序排列的文本块合并成段落文本：软换行接成一行，段落之间用 `\n` 分隔。
///
/// `cjk_spaces` 与识别时的 `insert_cjk_spaces` 保持一致。
pub fn merge_paragraphs(boxes: &[TextBox], cjk_spaces: bool) -> String {
    let lines = group_lines(boxes, cjk_spaces);
    let mut out = String::new();
    let mut para_left = 0.0f32;
    for (i, line) in lines.iter().enumerate() {
        if i > 0 && is_soft_wrap(&lines[i - 1], line, para_left, &lines) {
            join_soft(&mut out, &line.text, cjk_spaces);
            para_left = para_left.min(line.b.x0);
        } else {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&line.text);
            para_left = line.b.x0;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Point;

    fn tb(x0: f32, y0: f32, x1: f32, y1: f32, text: &str) -> TextBox {
        TextBox {
            quad: [Point::new(x0, y0), Point::new(x1, y0), Point::new(x1, y1), Point::new(x0, y1)],
            text: text.into(),
            confidence: 0.99,
        }
    }

    #[test]
    fn empty_input() {
        assert_eq!(merge_paragraphs(&[], true), "");
    }

    #[test]
    fn soft_wraps_merge_and_big_gap_splits_paragraphs() {
        let boxes = [
            tb(0.0, 0.0, 400.0, 20.0, "The quick brown fox"),
            tb(0.0, 26.0, 400.0, 46.0, "jumps over the lazy"),
            tb(0.0, 52.0, 100.0, 72.0, "dog."),
            tb(0.0, 110.0, 300.0, 130.0, "Next paragraph"),
        ];
        assert_eq!(
            merge_paragraphs(&boxes, true),
            "The quick brown fox jumps over the lazy dog.\nNext paragraph"
        );
    }

    #[test]
    fn short_line_is_a_hard_break() {
        let boxes = [
            tb(0.0, 0.0, 400.0, 20.0, "aaa bbb"),
            tb(0.0, 26.0, 250.0, 46.0, "ccc"),
            tb(0.0, 52.0, 400.0, 72.0, "ddd"),
        ];
        assert_eq!(merge_paragraphs(&boxes, true), "aaa bbb ccc\nddd");
    }

    #[test]
    fn cjk_wraps_join_without_space() {
        let boxes = [
            tb(0.0, 0.0, 400.0, 20.0, "这是一个很长的句子"),
            tb(0.0, 26.0, 200.0, 46.0, "继续写下去"),
        ];
        assert_eq!(merge_paragraphs(&boxes, true), "这是一个很长的句子继续写下去");
    }

    #[test]
    fn hyphenated_wrap_keeps_hyphen_without_space() {
        let boxes =
            [tb(0.0, 0.0, 400.0, 20.0, "an inter-"), tb(0.0, 26.0, 400.0, 46.0, "national deal")];
        assert_eq!(merge_paragraphs(&boxes, true), "an inter-national deal");
    }

    #[test]
    fn list_items_and_indented_paragraphs_start_new_lines() {
        let boxes = [
            tb(0.0, 0.0, 400.0, 20.0, "intro text"),
            tb(0.0, 26.0, 400.0, 46.0, "1. first"),
            tb(0.0, 52.0, 400.0, 72.0, "- second"),
        ];
        assert_eq!(merge_paragraphs(&boxes, true), "intro text\n1. first\n- second");

        // 第二段首行缩进 40px（> 1.2h）：新段落
        let boxes =
            [tb(0.0, 0.0, 400.0, 20.0, "Para one"), tb(40.0, 26.0, 400.0, 46.0, "Para two starts")];
        assert_eq!(merge_paragraphs(&boxes, true), "Para one\nPara two starts");

        // 首行缩进、续行回到左边界：同一段
        let boxes = [
            tb(40.0, 0.0, 400.0, 20.0, "Indented first"),
            tb(0.0, 26.0, 400.0, 46.0, "line continues"),
        ];
        assert_eq!(merge_paragraphs(&boxes, true), "Indented first line continues");
    }

    #[test]
    fn marker_detection_ignores_numbers_in_text() {
        assert!(starts_new_item("1. a"));
        assert!(starts_new_item("12、项"));
        assert!(starts_new_item("• x"));
        assert!(starts_new_item("- x"));
        assert!(!starts_new_item("3.14 is pi"));
        assert!(!starts_new_item("-5 度"));
        assert!(!starts_new_item("2026年"));
    }

    #[test]
    fn same_line_fragments_join_and_columns_stay_separate() {
        let boxes = [tb(0.0, 0.0, 200.0, 20.0, "foo"), tb(204.0, 0.0, 400.0, 20.0, "bar")];
        assert_eq!(merge_paragraphs(&boxes, true), "foo bar");

        let boxes =
            [tb(0.0, 0.0, 200.0, 20.0, "left col"), tb(300.0, 0.0, 500.0, 20.0, "right col")];
        assert_eq!(merge_paragraphs(&boxes, true), "left col\nright col");
    }
}
