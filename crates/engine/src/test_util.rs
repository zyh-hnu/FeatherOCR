//! 单元测试共享工具（仅 `cfg(test)` 编译）。

/// 确定性伪随机数（LCG），测试专用，不引入 rand。
///
/// 字段公开：需要「原样种子」的用例直接写 `Lcg(42)`；`new` 会把种子置奇（`| 1`）。
pub struct Lcg(pub u64);

impl Lcg {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    pub fn next_u32(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }

    pub fn next_f32(&mut self, min: f32, max: f32) -> f32 {
        min + (self.next_u32() as f32 / u32::MAX as f32) * (max - min)
    }
}
