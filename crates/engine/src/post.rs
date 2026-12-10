//! 识别结果文本后处理。
//!
//! PP-OCR 的中文识别模型对空格的支持不稳定：常把中文与英文/数字交界处的
//! 空格丢掉（例如「工具 FeatherOCR」识别成「工具FeatherOCR」）。
//! [`insert_cjk_ascii_spaces`] 在中西文边界补一个空格（“盘古之白”），
//! 是否启用由调用方按数据决定（见 docs/decisions/0009-cjk-space-post.md）。

/// 判断是否为 CJK 表意字符（汉字；不含全角标点，避免影响标点排版）。
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF     // CJK 扩展 A
        | 0x4E00..=0x9FFF   // CJK 统一表意
        | 0xF900..=0xFAFF   // CJK 兼容表意
        | 0x20000..=0x2A6DF // CJK 扩展 B
        | 0x2A700..=0x2EBEF // CJK 扩展 C-F
    )
}

/// 判断是否为 ASCII 字母 / 数字（后处理只动中西文边界，不碰标点与符号）。
fn is_ascii_alnum(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

/// 在 CJK 与 ASCII 字母/数字的交界处插入一个空格。
///
/// - 只看相邻两个字符：`(CJK, alnum)` 或 `(alnum, CJK)` 之间没有空格时补一个；
/// - 界处已有空白或隔着标点（如全角冒号「订单号：2026…」）则不动；
/// - 不在行首 / 行尾补空格。
pub fn insert_cjk_ascii_spaces(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for (i, &c) in chars.iter().enumerate() {
        out.push(c);
        let Some(&next) = chars.get(i + 1) else { continue };
        if (is_cjk(c) && is_ascii_alnum(next)) || (is_ascii_alnum(c) && is_cjk(next)) {
            out.push(' ');
        }
    }
    out
}

/// 同一行被拆成多个框时，相邻两段文本之间应补的分隔符。
///
/// - 任一侧已有空白、或两侧都是宽字符（汉字/假名/全角标点）：不补；
/// - 汉字与 ASCII 字母数字相邻：`cjk_spaces` 为真时补一个空格（与行内盘古之白一致）；
/// - 两侧都是窄字符（英文单词等）：补一个空格。
pub fn line_joiner(prev: &str, next: &str, cjk_spaces: bool) -> &'static str {
    let (Some(a), Some(b)) = (prev.chars().last(), next.chars().next()) else {
        return "";
    };
    if a.is_whitespace() || b.is_whitespace() {
        return "";
    }
    let wide = |c: char| c as u32 >= 0x2E80;
    match (wide(a), wide(b)) {
        (true, true) => "",
        (false, false) => " ",
        (true, false) => {
            if cjk_spaces && is_cjk(a) && is_ascii_alnum(b) {
                " "
            } else {
                ""
            }
        }
        (false, true) => {
            if cjk_spaces && is_ascii_alnum(a) && is_cjk(b) {
                " "
            } else {
                ""
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserts_space_both_directions() {
        assert_eq!(insert_cjk_ascii_spaces("工具FeatherOCR"), "工具 FeatherOCR");
        assert_eq!(insert_cjk_ascii_spaces("OCR取字"), "OCR 取字");
        assert_eq!(
            insert_cjk_ascii_spaces("工具 FeatherOCR"),
            "工具 FeatherOCR",
            "已有空格不重复补"
        );
        assert_eq!(insert_cjk_ascii_spaces("大小 2.4 MB"), "大小 2.4 MB", "已有空格不重复补");
    }

    #[test]
    fn leaves_punctuation_boundaries_alone() {
        // 全角标点（冒号、括号、逗号）与数字/字母之间不补
        assert_eq!(insert_cjk_ascii_spaces("订单号：20261201-0042"), "订单号：20261201-0042");
        assert_eq!(insert_cjk_ascii_spaces("金额（USD 100）"), "金额（USD 100）");
        // 百分号、点等符号边界不动
        assert_eq!(insert_cjk_ascii_spaces("识别率98%"), "识别率 98%", "数字算 alnum");
        assert_eq!(insert_cjk_ascii_spaces("91110108MA01ABCD2X"), "91110108MA01ABCD2X");
    }

    #[test]
    fn line_joiner_cases() {
        assert_eq!(line_joiner("你好", "世界", true), "");
        assert_eq!(line_joiner("hello", "world", true), " ");
        assert_eq!(line_joiner("工具", "OCR", true), " ");
        assert_eq!(line_joiner("工具", "OCR", false), "");
        assert_eq!(line_joiner("OCR", "取字", true), " ");
        assert_eq!(line_joiner("订单号：", "2026", true), "");
        assert_eq!(line_joiner("a ", "b", true), "");
        assert_eq!(line_joiner("", "b", true), "");
    }

    #[test]
    fn pure_text_unchanged() {
        for s in ["", "hello, world", "你好，世界。", "中英混排", "12345", "Vec<u32>"] {
            assert_eq!(insert_cjk_ascii_spaces(s), s, "纯 ASCII / 纯中文 / 符号串不应变化：{s}");
        }
    }

    #[test]
    fn code_line_boundaries() {
        // `hello, 世界`：o 后是逗号与空格；世界 与引号之间是标点 → 都不动
        assert_eq!(
            insert_cjk_ascii_spaces("println!(\"hello, 世界\");"),
            "println!(\"hello, 世界\");"
        );
        // `let n个数=3` 这类混合：数 与 = 不动，= 与 3 不动，n 与 数 之间补
        assert_eq!(insert_cjk_ascii_spaces("let n数=3"), "let n 数=3");
    }

    #[test]
    fn cjk_ranges() {
        assert!(is_cjk('一') && is_cjk('𠀀') && is_cjk('漢'));
        assert!(!is_cjk('：') && !is_cjk('，') && !is_cjk('，') && !is_cjk('a') && !is_cjk('9'));
        assert!(!is_cjk('あ') && !is_cjk('ア'), "假名不属于汉字（此模型范围外）");
    }
}
