//! 开机自启：读写 HKCU 下 Run 键（Software/Microsoft/Windows/CurrentVersion/Run），无需管理员权限。
//!
//! 注册表是唯一事实来源（用户也可能在任务管理器「启动」页里关掉它），
//! 所以不进 config.json，设置页打开时直接读注册表。

use std::path::Path;

use anyhow::{Context, Result};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "FeatherOCR";

/// Run 键里写入的命令：带引号的 exe 路径（路径含空格也安全）。
fn run_command(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// 两条命令是否指向同一个 exe（忽略引号与大小写）。
fn same_command(a: &str, b: &str) -> bool {
    a.trim().trim_matches('"').eq_ignore_ascii_case(b.trim().trim_matches('"'))
}

fn current_value() -> Option<String> {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(RUN_KEY, KEY_READ)
        .and_then(|key| key.get_value::<String, _>(VALUE_NAME))
        .ok()
}

/// 当前是否已开启开机自启。
pub fn is_enabled() -> bool {
    current_value().is_some()
}

/// 开启 / 关闭开机自启。
pub fn set_enabled(on: bool) -> Result<()> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if on {
        let exe = std::env::current_exe().context("获取程序路径失败")?;
        let (key, _) = hkcu
            .create_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
            .context("打开注册表 Run 键失败")?;
        key.set_value(VALUE_NAME, &run_command(&exe)).context("写入开机自启失败")?;
    } else if let Ok(key) = hkcu.open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE) {
        match key.delete_value(VALUE_NAME) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("删除开机自启失败"),
        }
    }
    Ok(())
}

/// 已开启但指向的 exe 变了（程序被移动 / 更新换了目录）时，改写为当前路径。
/// 未开启则什么都不做。
pub fn refresh() {
    let Some(existing) = current_value() else { return };
    let Ok(exe) = std::env::current_exe() else { return };
    let wanted = run_command(&exe);
    if !same_command(&existing, &wanted)
        && let Err(err) = set_enabled(true)
    {
        tracing::warn!("刷新开机自启路径失败：{err:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_is_quoted() {
        let cmd = run_command(Path::new(r"C:\Program Files\Feather OCR\featherocr-app.exe"));
        assert_eq!(cmd, "\"C:\\Program Files\\Feather OCR\\featherocr-app.exe\"");
    }

    #[test]
    fn same_command_ignores_quotes_and_case() {
        assert!(same_command(r#""C:\App\a.exe""#, r#"c:\app\A.EXE"#));
        assert!(!same_command(r#""C:\App\a.exe""#, r#""D:\App\a.exe""#));
    }
}
