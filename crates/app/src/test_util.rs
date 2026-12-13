//! 单元测试共享工具（仅 `cfg(test)` 编译）。

use std::path::PathBuf;

/// 每个测试独立的临时目录，`Drop` 时删除。
///
/// 底层用 `tempfile`；`.0` 是目录路径（供测试直接取用），第二个字段只负责持有清理守卫。
#[allow(dead_code)]
pub struct TempDir(pub PathBuf, tempfile::TempDir);

impl TempDir {
    /// `prefix` 只用于目录名，方便排查残留时认出是哪个测试。
    pub fn new(prefix: &str) -> Self {
        let inner = tempfile::Builder::new()
            .prefix(&format!("featherocr-{prefix}-"))
            .tempdir()
            .expect("创建临时目录");
        Self(inner.path().to_path_buf(), inner)
    }

    pub fn path(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }
}
