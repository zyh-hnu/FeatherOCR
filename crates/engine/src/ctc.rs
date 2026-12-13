//! CTC 贪心解码（PP-OCR 识别模型输出）、字典加载、文字准确率指标。
//!
//! 识别模型输出 `[N, T, C]` 的 softmax 概率，`C = 字典条目数 + 1`，下标 0 为 CTC blank。

/// 字典 + 解码器。
#[derive(Debug, Clone)]
pub struct Decoder {
    /// 下标 0 为 blank（空串），其后依次为字典条目，可能追加空格。
    labels: Vec<String>,
}

impl Decoder {
    /// 从字典文本构建。`append_space` 为 true 时在末尾追加空格（对应 PaddleOCR `use_space_char`）。
    /// 空行（去掉 BOM / 换行后长度为 0）跳过，不占下标；重复字符不去重。
    pub fn from_dict_text(dict_text: &str, append_space: bool) -> Decoder {
        let text = dict_text.strip_prefix('\u{FEFF}').unwrap_or(dict_text);
        let mut labels = vec![String::new()];
        for line in text.lines() {
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                continue;
            }
            labels.push(line.to_owned());
        }
        if append_space {
            labels.push(" ".to_owned());
        }
        Decoder { labels }
    }

    /// 类别数 C（含 blank）。
    pub fn class_count(&self) -> usize {
        self.labels.len()
    }

    /// 第 `i` 个类别对应的字符串（`i == 0` 为空串）。越界返回空串。
    pub fn label(&self, index: usize) -> &str {
        self.labels.get(index).map(String::as_str).unwrap_or("")
    }

    /// 贪心解码单个样本。`probs` 为 `[T, C]` 行优先切片，长度必须等于 `timesteps * classes`。
    ///
    /// 每个时间步取 argmax（并列时取最小下标）；合并连续相同标签；去掉 blank；
    /// 置信度 = 被保留标签的概率均值（每个 run 取首个时间步的概率，概率先 clamp 到 ≥ 1e-6）；
    /// 没有任何字符时置信度为 0.0。
    pub fn decode(&self, probs: &[f32], timesteps: usize, classes: usize) -> (String, f32) {
        self.try_decode(probs, timesteps, classes).expect("CTC 解码输入非法")
    }

    /// 同 [`Self::decode`]，但输入非法（长度不符 / 某个时间步没有有限的最大概率）时返回 `Err`，
    /// 不 panic。引擎热路径用它：推理后端（如 DirectML）吐出异常值时只让这次识别失败，不击穿进程。
    pub fn try_decode(
        &self,
        probs: &[f32],
        timesteps: usize,
        classes: usize,
    ) -> anyhow::Result<(String, f32)> {
        anyhow::ensure!(
            timesteps.checked_mul(classes) == Some(probs.len()),
            "概率切片长度 {} 不等于 {timesteps} * {classes}",
            probs.len()
        );
        let mut out = String::new();
        let mut confidence = 0.0f32;
        let mut kept = 0usize;
        let mut prev = 0usize;
        for t in 0..timesteps {
            let row = &probs[t * classes..(t + 1) * classes];
            let mut best = 0usize;
            let mut best_p = f32::NEG_INFINITY;
            for (c, &p) in row.iter().enumerate() {
                if p > best_p {
                    best_p = p;
                    best = c;
                }
            }
            // 内层循环不再逐类判断（利于编译器优化）；每个时间步只查一次最大值：
            // 全是 NaN 时 best_p 保持 -inf，出现 +inf 时 best_p 为 inf，两种都视为非法。
            anyhow::ensure!(best_p.is_finite(), "概率出现非有限值（t={t}）");
            if best != 0 && best != prev {
                out.push_str(self.label(best));
                confidence += best_p.max(1e-6);
                kept += 1;
            }
            prev = best;
        }
        Ok((out, if kept == 0 { 0.0 } else { confidence / kept as f32 }))
    }
}

/// 按 Unicode 字符（非字节）计算的 Levenshtein 编辑距离。滚动数组实现，空间 O(min(len))。
pub fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = if a.chars().count() >= b.chars().count() {
        (a.chars().collect(), b.chars().collect())
    } else {
        (b.chars().collect(), a.chars().collect())
    };
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// 字符错误率 `CER = 编辑距离 / 参考文本字符数`。参考为空时：假设也为空返回 0.0，否则 1.0。可能大于 1.0。
pub fn char_error_rate(reference: &str, hypothesis: &str) -> f64 {
    let n = reference.chars().count();
    if n == 0 {
        return if hypothesis.is_empty() { 0.0 } else { 1.0 };
    }
    edit_distance(reference, hypothesis) as f64 / n as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_dict_text_basic() {
        let d = Decoder::from_dict_text("甲\n乙\n丙\n", false);
        assert_eq!(d.class_count(), 4, "3 条字典 + blank");
        assert_eq!(d.label(0), "");
        assert_eq!(d.label(1), "甲");
        assert_eq!(d.label(3), "丙");
        assert_eq!(d.label(9), "", "越界返回空串");
    }

    #[test]
    fn from_dict_text_space_crlf_bom_blank_lines() {
        let d = Decoder::from_dict_text("a\r\nb", true);
        assert_eq!(d.class_count(), 4, "2 条 + blank + 空格");
        assert_eq!(d.label(3), " ", "末尾应为空格");
        let d = Decoder::from_dict_text("\u{FEFF}x\n\ny\n", false);
        assert_eq!(d.class_count(), 3, "BOM 应去掉、空行不占下标");
        assert_eq!(d.label(2), "y");
        assert_eq!(Decoder::from_dict_text("", false).class_count(), 1, "空字典只有 blank");
        assert_eq!(Decoder::from_dict_text("", true).class_count(), 2);
        let d = Decoder::from_dict_text("ab\n", false);
        assert_eq!(d.label(1), "ab", "多字符条目算一个标签");
        let d = Decoder::from_dict_text("0\n1\n2\n中\n", true);
        assert_eq!(d.class_count(), 6, "4 条 + blank + 空格");
    }

    /// 构造 one-hot 概率行：每步 `labels[t]` 类别概率为 0.9，其余均分。
    fn rows(labels: &[usize], classes: usize) -> Vec<f32> {
        let mut v = vec![0.1 / (classes as f32 - 1.0); labels.len() * classes];
        for (t, &l) in labels.iter().enumerate() {
            v[t * classes..(t + 1) * classes].fill(0.1 / (classes as f32 - 1.0));
            v[t * classes + l] = 0.9;
        }
        v
    }

    #[test]
    fn decode_collapse_and_blanks() {
        let d = Decoder::from_dict_text("a\nb\n", false); // 0=blank 1=a 2=b
        let p = rows(&[1, 1, 2], 3);
        let (s, c) = d.decode(&p, 3, 3);
        assert_eq!(s, "ab", "连续相同标签应合并");
        assert!((c - 0.9).abs() < 1e-6, "置信度应为 0.9，实际 {c}");
        assert_eq!(d.decode(&rows(&[1, 0, 1], 3), 3, 3).0, "aa", "blank 分隔的重复字符都保留");
        assert_eq!(d.decode(&rows(&[0, 0], 3), 2, 3), (String::new(), 0.0), "全 blank");
        assert_eq!(d.decode(&rows(&[2, 0], 3), 2, 3).0, "b", "末尾 blank 忽略");
        assert_eq!(d.decode(&[], 0, 3), (String::new(), 0.0), "0 个时间步");
    }

    #[test]
    fn decode_confidence_uses_first_of_run() {
        let d = Decoder::from_dict_text("a\nb\n", false);
        // a .9 | a .8 | blank .5 | a .7 | b .6
        let p = [0.05, 0.9, 0.05, 0.1, 0.8, 0.1, 0.5, 0.25, 0.25, 0.15, 0.7, 0.15, 0.2, 0.2, 0.6];
        let (s, c) = d.decode(&p, 5, 3);
        assert_eq!(s, "aab");
        assert!(
            (c - (0.9 + 0.7 + 0.6) / 3.0).abs() < 1e-6,
            "置信度应取每个 run 的首个概率，实际 {c}"
        );
    }

    #[test]
    fn decode_ties_lowest_index_and_cjk() {
        let d = Decoder::from_dict_text("你\n好\n", false);
        let p = vec![0.25f32; 4];
        assert_eq!(d.decode(&p, 1, 4).0, "", "并列时取下标 0（blank）");
        let p = rows(&[1, 2, 1], 3);
        assert_eq!(d.decode(&p, 3, 3).0, "你好你");
    }

    #[test]
    #[should_panic(expected = "长度")]
    fn decode_wrong_length_panics() {
        Decoder::from_dict_text("a", false).decode(&[0.5, 0.5], 2, 2);
    }

    #[test]
    #[should_panic(expected = "非有限值")]
    fn decode_nan_panics() {
        Decoder::from_dict_text("a", false).decode(&[f32::NAN, f32::NAN], 1, 2);
    }

    #[test]
    fn try_decode_returns_err_instead_of_panicking() {
        let d = Decoder::from_dict_text("a", false);
        assert!(d.try_decode(&[f32::NAN, f32::NAN], 1, 2).is_err(), "整步全 NaN");
        assert!(d.try_decode(&[f32::INFINITY, 0.5], 1, 2).is_err(), "出现 +inf");
        assert!(d.try_decode(&[0.5, 0.5], 2, 2).is_err(), "长度不符");
        assert!(d.try_decode(&[0.5], usize::MAX, 2).is_err(), "乘法溢出也不 panic");
        // 非最大值位置上的 NaN 不影响 argmax，不当作错误。
        assert_eq!(d.try_decode(&[f32::NAN, 0.9], 1, 2).unwrap().0, "a");
    }

    #[test]
    fn decode_random_one_hot_matches_naive() {
        struct Lcg(u64);
        impl Lcg {
            fn next(&mut self) -> u32 {
                self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (self.0 >> 33) as u32
            }
        }
        let d = Decoder::from_dict_text("甲\n乙\n丙\n丁\n戊\n", true); // 7 类
        let mut rng = Lcg(9);
        for _ in 0..200 {
            let t = (rng.next() % 12) as usize;
            let labels: Vec<usize> = (0..t).map(|_| (rng.next() % 7) as usize).collect();
            let p = rows(&labels, 7);
            // 朴素参考：先合并再过滤
            let mut merged: Vec<usize> = Vec::new();
            for &l in &labels {
                if merged.last() != Some(&l) {
                    merged.push(l);
                }
            }
            let expect: String = merged.iter().filter(|&&l| l != 0).map(|&l| d.label(l)).collect();
            let (got, conf) = d.decode(&p, t, 7);
            assert_eq!(got, expect, "标签 {labels:?}");
            let any = merged.iter().any(|&l| l != 0);
            assert!((conf - if any { 0.9 } else { 0.0 }).abs() < 1e-6, "one-hot 置信度应为 0.9");
        }
    }

    #[test]
    fn edit_distance_classic() {
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(edit_distance("flaw", "lawn"), 2);
        assert_eq!(edit_distance("abc", ""), 3);
        assert_eq!(edit_distance("", ""), 0);
        assert_eq!(edit_distance("", "你好"), 2);
        assert_eq!(edit_distance("😀a😀", "a"), 2, "emoji 各算一个字符");
        assert_eq!(edit_distance("same", "same"), 0);
    }

    #[test]
    fn char_error_rate_cases() {
        assert_eq!(char_error_rate("你好世界", "你好世界"), 0.0);
        assert_eq!(char_error_rate("你好世界", "你好世间"), 0.25, "4 字错 1 字");
        assert_eq!(char_error_rate("", ""), 0.0);
        assert_eq!(char_error_rate("", "x"), 1.0);
        assert_eq!(char_error_rate("a", "xyz"), 3.0, "CER 可以大于 1");
        assert!((char_error_rate("😀😀", "😀") - 0.5).abs() < 1e-9);
    }

    #[test]
    fn edit_distance_random_vs_full_matrix() {
        struct Lcg(u64);
        impl Lcg {
            fn next(&mut self) -> u32 {
                self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (self.0 >> 33) as u32
            }
        }
        fn naive(a: &str, b: &str) -> usize {
            let a: Vec<char> = a.chars().collect();
            let b: Vec<char> = b.chars().collect();
            let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
            for (i, row) in d.iter_mut().enumerate() {
                row[0] = i;
            }
            for (j, cell) in d[0].iter_mut().enumerate() {
                *cell = j;
            }
            for i in 1..=a.len() {
                for j in 1..=b.len() {
                    d[i][j] = (d[i - 1][j] + 1)
                        .min(d[i][j - 1] + 1)
                        .min(d[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]));
                }
            }
            d[a.len()][b.len()]
        }
        let alphabet = ['a', 'b', '中', '文', 'x'];
        let mut rng = Lcg(31);
        for _ in 0..300 {
            let mut s = String::new();
            for _ in 0..rng.next() % 8 {
                s.push(alphabet[(rng.next() as usize) % alphabet.len()]);
            }
            let mut t = String::new();
            for _ in 0..rng.next() % 8 {
                t.push(alphabet[(rng.next() as usize) % alphabet.len()]);
            }
            assert_eq!(edit_distance(&s, &t), naive(&s, &t), "s={s:?} t={t:?}");
        }
    }
}
