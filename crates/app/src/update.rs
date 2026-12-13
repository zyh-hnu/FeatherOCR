//! 版本更新机制（内网优先）。
//!
//! 更新源协议：`update_url` 指向一个“基础目录”（HTTP(S) URL 或本地路径 / UNC），
//! 目录下需提供（与发行包同目录生成）：
//! - `latest.json`：
//!   ```json
//!   { "version": "0.1.1", "notes": "修复 xxx", "zip": "FeatherOCR-0.1.1-win64.zip", "sha256": "…" }
//!   ```
//! - `zip` 字段对应的发行 zip（顶层为一个文件夹，内部为 exe/dll/models/LICENSE）。
//!
//! 流程：检查 latest.json → 版本比较 → 下载 zip → SHA256 校验 → 解压到
//! `%LOCALAPPDATA%\FeatherOCR\update\stage` → 生成 `apply-update.bat`（等旧进程
//! 退出后把 stage 内容覆盖到 exe 目录并重启）→ 退出当前进程。
//!
//! 安全与可靠性：
//! - 任何网络/IO 失败只返回错误给界面，不影响主流程。
//! - SHA256 不匹配则拒绝安装。
//! - 更新包不触碰配置目录（config.json / usage.jsonl / logs）。

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

/// 语义化版本 `x.y.z`（仅数值三段；忽略预发布后缀）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl Version {
    /// 解析 `x.y[.z]`；允许带 `v` 前缀或尾部后缀（如 `0.1.0-beta1`，忽略后缀）。
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim().trim_start_matches('v').trim_start_matches('V');
        let mut parts = s.split('.');
        let major = parts.next().ok_or_else(|| anyhow!("版本号缺少 major：{s}"))?.trim();
        let minor = parts.next().ok_or_else(|| anyhow!("版本号缺少 minor：{s}"))?.trim();
        // patch 可选；可取数字前缀（忽略 `-beta` 等后缀）
        let patch = match parts.next() {
            Some(raw) => raw.trim().split(|c: char| !c.is_ascii_digit()).next().unwrap_or(""),
            None => "0",
        };
        if parts.next().is_some() {
            bail!("版本号段过多：{s}");
        }
        Ok(Self {
            major: major.parse().context("major 非数字")?,
            minor: minor.parse().context("minor 非数字")?,
            patch: if patch.is_empty() { 0 } else { patch.parse().context("patch 非数字")? },
        })
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("程序版本号应合法")
    }
}

/// `latest.json` 内容。
#[derive(Debug, Clone, Deserialize)]
pub struct LatestInfo {
    pub version: String,
    #[serde(default)]
    pub notes: String,
    pub zip: String,
    pub sha256: String,
}

/// 检查结果。
#[derive(Debug, Clone)]
pub enum CheckOutcome {
    UpToDate,
    Available(LatestInfo),
    /// 检查失败（网络不通 / 无清单 / 格式错误等）。
    Error(String),
}

/// 判断基础目录是 HTTP(S) 还是本地路径。
fn is_http(base: &str) -> bool {
    let b = base.trim().to_ascii_lowercase();
    b.starts_with("http://") || b.starts_with("https://")
}

/// `latest.json` 大小上限（1 MiB），防止异常源把内存撑爆。
const MAX_MANIFEST_BYTES: u64 = 1 << 20;
/// 发行 zip 大小上限（1 GiB）。
const MAX_ZIP_BYTES: u64 = 1 << 30;

/// HTTP(S) GET，返回响应体。https 使用系统 TLS（SChannel），信任 Windows 证书库。
/// `what` 仅用于错误信息（如「HTTP 请求」「下载」）。
fn http_get(url: &str, timeout: Duration, max_bytes: u64, what: &str) -> Result<Vec<u8>> {
    let tls = native_tls::TlsConnector::new().context("初始化系统 TLS 失败")?;
    let agent = ureq::AgentBuilder::new().tls_connector(Arc::new(tls)).timeout(timeout).build();
    let resp = agent.get(url).call().map_err(|e| anyhow!("{what}失败：{e}"))?;
    let mut buf = Vec::new();
    resp.into_reader()
        .take(max_bytes + 1)
        .read_to_end(&mut buf)
        .with_context(|| format!("读取{what}内容失败"))?;
    if buf.len() as u64 > max_bytes {
        bail!("{what}内容超过大小上限（{max_bytes} 字节）");
    }
    Ok(buf)
}

/// 读取基础目录下的 `latest.json`。
fn fetch_manifest(base: &str) -> Result<LatestInfo> {
    let data = if is_http(base) {
        http_get(
            &format!("{}/latest.json", base.trim_end_matches('/')),
            Duration::from_secs(8),
            MAX_MANIFEST_BYTES,
            "HTTP 请求",
        )?
    } else {
        fs::read(Path::new(base).join("latest.json")).with_context(|| {
            format!("读取 {} 失败", Path::new(base).join("latest.json").display())
        })?
    };
    serde_json::from_slice(&data).context("latest.json 格式错误")
}

/// 检查是否有新版本。
pub fn check_latest(base: &str) -> CheckOutcome {
    let info = match fetch_manifest(base) {
        Ok(i) => i,
        Err(e) => return CheckOutcome::Error(format!("{e:#}")),
    };
    let remote = match Version::parse(&info.version) {
        Ok(v) => v,
        Err(e) => return CheckOutcome::Error(format!("远端版本号非法：{e:#}")),
    };
    if remote > Version::current() { CheckOutcome::Available(info) } else { CheckOutcome::UpToDate }
}

/// 下载 zip 并校验 SHA256，返回字节。
pub fn download_zip(base: &str, info: &LatestInfo) -> Result<Vec<u8>> {
    let data = if is_http(base) {
        http_get(
            &format!("{}/{}", base.trim_end_matches('/'), info.zip),
            Duration::from_secs(60),
            MAX_ZIP_BYTES,
            "下载",
        )?
    } else {
        fs::read(Path::new(base).join(&info.zip))
            .with_context(|| format!("读取 {} 失败", Path::new(base).join(&info.zip).display()))?
    };
    verify_sha256(&data, &info.sha256)?;
    Ok(data)
}

/// 校验 SHA256（hex 小写）。
pub fn verify_sha256(data: &[u8], expected_hex: &str) -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(data);
    let got = format!("{:x}", hasher.finalize());
    if !got.eq_ignore_ascii_case(expected_hex.trim()) {
        bail!("SHA256 不匹配：期望 {expected_hex}，实际 {got}");
    }
    Ok(())
}

/// 更新暂存根目录：`%LOCALAPPDATA%\FeatherOCR\update`。
pub fn update_root() -> Result<PathBuf> {
    let local = dirs::data_local_dir().context("找不到本地应用数据目录")?;
    Ok(local.join("FeatherOCR").join("update"))
}

/// 把 ZIP 解压到 `stage/`，并剥掉顶层单文件夹（发行包布局）。
pub fn unzip_to_stage(zip_bytes: &[u8], root: &Path) -> Result<PathBuf> {
    let stage = root.join("stage");
    if stage.exists() {
        fs::remove_dir_all(&stage).context("清理旧 stage 失败")?;
    }
    fs::create_dir_all(&stage).context("创建 stage 失败")?;

    let reader = std::io::Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(reader).context("ZIP 解析失败")?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).context("读取 ZIP 条目失败")?;
        let name = entry.name().context("ZIP 条目名无效")?.to_string();
        // 防止路径穿越
        let rel = Path::new(&name);
        if rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir))
        {
            bail!("ZIP 含非法路径：{name}");
        }
        let out_path = stage.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path).ok();
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).ok();
            }
            let mut f = fs::File::create(&out_path)
                .with_context(|| format!("创建 {} 失败", out_path.display()))?;
            std::io::copy(&mut entry, &mut f).context("解压写入失败")?;
        }
    }

    // 剥掉顶层单文件夹（发行包 zip 含 `FeatherOCR-<版本>-win64/` 顶层）
    let entries: Vec<_> = fs::read_dir(&stage)?.filter_map(|e| e.ok()).collect();
    if entries.len() == 1 && entries[0].file_type().map(|t| t.is_dir()).unwrap_or(false) {
        let inner = entries[0].path();
        for e in fs::read_dir(&inner)? {
            let e = e?;
            let dest = stage.join(e.file_name());
            fs::rename(e.path(), &dest)
                .with_context(|| format!("移动 {} 失败", e.path().display()))?;
        }
        fs::remove_dir_all(&inner).ok();
    }
    Ok(stage)
}

/// apply-update.bat 模板（`@TARGET@` / `@PID@` 由 [`write_apply_bat`] 替换）。
///
/// 设计要点：
/// - 第二行 `chcp 65001`：文件以无 BOM 的 UTF-8 写出，安装路径含中文也能被 cmd 正确解析；
/// - 不用 `timeout`（无控制台句柄时会直接返回，等于没等）；改为 `ping` 定时 + 按 PID 轮询，
///   旧进程自己退出最好，超过约 15 s 才 `taskkill /pid` 强杀；
/// - `xcopy` 失败（文件仍被占用）最多重试 5 次，只有复制成功才删除 stage，失败写 apply-update.log；
/// - 全程只用 goto、不用括号块，避免路径里的 `)` 破坏解析。
const APPLY_BAT_TEMPLATE: &str = r#"@echo off
chcp 65001 >nul
set "TARGET=@TARGET@"
set "PID=@PID@"
set /a N=0
:wait
tasklist /fi "PID eq %PID%" /nh 2>nul | find "%PID%" >nul
if errorlevel 1 goto copy
set /a N+=1
if %N% geq 15 goto force
ping -n 2 127.0.0.1 >nul
goto wait
:force
taskkill /pid %PID% /f >nul 2>&1
ping -n 3 127.0.0.1 >nul
:copy
set /a C=0
:docopy
xcopy /y /e /q "%~dp0stage" "%TARGET%" >nul 2>&1
if not errorlevel 1 goto ok
set /a C+=1
if %C% geq 5 goto fail
ping -n 3 127.0.0.1 >nul
goto docopy
:ok
rd /s /q "%~dp0stage" >nul 2>&1
goto launch
:fail
echo %date% %time% xcopy failed, stage kept >> "%~dp0apply-update.log"
:launch
start "" "%TARGET%\featherocr-app.exe"
del "%~f0" >nul 2>&1
"#;

/// bat 里 `%` 会被当作变量展开，写进脚本前须转义成 `%%`。
fn bat_escape(s: &str) -> String {
    s.replace('%', "%%")
}

/// 生成 apply-update.bat（等旧进程退出→覆盖 exe 目录→重启）。
///
/// `exe_dir` 是当前运行 exe 所在目录；新版内容位于 `root/stage`；`pid` 是要等待退出的当前进程。
/// 文件为 UTF-8（无 BOM）+ CRLF，配合脚本里的 `chcp 65001`。
pub fn write_apply_bat(root: &Path, exe_dir: &Path, pid: u32) -> Result<PathBuf> {
    let bat = root.join("apply-update.bat");
    let content = APPLY_BAT_TEMPLATE
        .replace("@TARGET@", &bat_escape(&exe_dir.display().to_string()))
        .replace("@PID@", &pid.to_string())
        .replace('\n', "\r\n");
    fs::write(&bat, content).with_context(|| format!("写入 {} 失败", bat.display()))?;
    Ok(bat)
}

/// 启动 apply-update.bat：脱离当前进程、不弹控制台窗口。
/// 直接执行 .bat（标准库会为其经 cmd 并正确转义参数），不再经 `cmd /c start`。
pub fn launch_apply_bat(bat: &Path) -> Result<()> {
    let mut cmd = std::process::Command::new(bat);
    if let Some(dir) = bat.parent() {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn().with_context(|| format!("启动 {} 失败", bat.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let dir =
                std::env::temp_dir().join(format!("featherocr-update-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("创建临时目录");
            let _ = name;
            Self(dir)
        }
        fn path(&self, file: &str) -> PathBuf {
            self.0.join(file)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn version_parse_compare() {
        assert_eq!(Version::parse("0.1.0").unwrap(), Version { major: 0, minor: 1, patch: 0 });
        assert_eq!(Version::parse("v1.2.3").unwrap(), Version { major: 1, minor: 2, patch: 3 });
        assert_eq!(Version::parse("1.2.3-beta").unwrap(), Version { major: 1, minor: 2, patch: 3 });
        assert_eq!(Version::parse("1.2").unwrap(), Version { major: 1, minor: 2, patch: 0 });
        assert!(Version::parse("1.2.3").unwrap() > Version::parse("1.2.2").unwrap());
        assert!(Version::parse("1.3.0").unwrap() > Version::parse("1.2.99").unwrap());
        assert!(Version::parse("0.1.1").unwrap() > Version::parse("0.1.0").unwrap());
        assert!(Version::parse("x.y.z").is_err());
        assert!(Version::parse("").is_err());
    }

    #[test]
    fn sha256_verify() {
        // "abc" 的 SHA256
        let data = b"abc";
        verify_sha256(data, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
            .unwrap();
        verify_sha256(data, "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD")
            .unwrap();
        assert!(
            verify_sha256(data, "0000000000000000000000000000000000000000000000000000000000000000")
                .is_err()
        );
    }

    #[test]
    fn manifest_parse() {
        let info: LatestInfo = serde_json::from_str(
            r#"{"version":"0.1.1","notes":"修复","zip":"a.zip","sha256":"abc"}"#,
        )
        .unwrap();
        assert_eq!(info.version, "0.1.1");
        assert_eq!(info.notes, "修复");
        assert_eq!(info.sha256, "abc");
        // notes 可省略
        let info: LatestInfo =
            serde_json::from_str(r#"{"version":"0.1.1","zip":"a.zip","sha256":"abc"}"#).unwrap();
        assert_eq!(info.notes, "");
    }

    #[test]
    fn check_latest_local_source() {
        let tmp = TempDir::new("check");
        // 本地“更新源”：latest.json + 一个 zip（随便内容，仅验证流程）
        let zip_bytes = make_zip();
        let sha = sha_hex(&zip_bytes);
        fs::write(
            tmp.path("latest.json"),
            format!(
                r#"{{"version":"0.1.1","notes":"测试更新","zip":"test.zip","sha256":"{sha}"}}"#
            ),
        )
        .unwrap();
        fs::write(tmp.path("test.zip"), &zip_bytes).unwrap();

        match check_latest(tmp.0.to_str().unwrap()) {
            CheckOutcome::Available(info) => {
                assert_eq!(info.version, "0.1.1");
                assert_eq!(info.zip, "test.zip");
            }
            other => panic!("应检测到新版，实际 {other:?}"),
        }

        // 相同版本 → UpToDate
        fs::write(
            tmp.path("latest.json"),
            format!(
                r#"{{"version":"{}","zip":"test.zip","sha256":"{sha}"}}"#,
                env!("CARGO_PKG_VERSION")
            ),
        )
        .unwrap();
        assert!(matches!(check_latest(tmp.0.to_str().unwrap()), CheckOutcome::UpToDate));

        // 残缺源 → Error
        let empty = TempDir::new("empty");
        assert!(matches!(check_latest(empty.0.to_str().unwrap()), CheckOutcome::Error(_)));
    }

    #[test]
    fn download_verify_and_unzip() {
        let tmp = TempDir::new("dl");
        let zip_bytes = make_zip();
        let sha = sha_hex(&zip_bytes);
        fs::write(tmp.path("test.zip"), &zip_bytes).unwrap();
        let info = LatestInfo {
            version: "0.1.1".into(),
            notes: String::new(),
            zip: "test.zip".into(),
            sha256: sha.clone(),
        };
        let data = download_zip(tmp.0.to_str().unwrap(), &info).unwrap();
        assert_eq!(data, zip_bytes);

        // sha 错误应拒绝
        let bad = LatestInfo { sha256: "00".repeat(64), ..info.clone() };
        assert!(download_zip(tmp.0.to_str().unwrap(), &bad).is_err());

        // 解压并剥顶层文件夹
        let root = tmp.path("update_root");
        fs::create_dir_all(&root).unwrap();
        let stage = unzip_to_stage(&data, &root).unwrap();
        assert!(stage.join("featherocr-app.exe").is_file(), "顶层文件夹应被剥掉");
        assert!(stage.join("models/pp-ocrv5-mobile/.gitkeep").is_file());
    }

    #[test]
    fn write_bat_contains_expected() {
        let tmp = TempDir::new("bat");
        fs::create_dir_all(tmp.path("stage")).unwrap();
        let bat = write_apply_bat(&tmp.0, &PathBuf::from("C:\\App\\Fe 中文%x%"), 4242).unwrap();
        let bytes = fs::read(&bat).unwrap();
        assert!(bytes.starts_with(b"@echo off\r\nchcp 65001"), "无 BOM，首行即 @echo off");
        let text = String::from_utf8(bytes).expect("bat 应为合法 UTF-8");
        // 中文原样保留，% 被转义
        assert!(text.contains("set \"TARGET=C:\\App\\Fe 中文%%x%%\""));
        assert!(text.contains("set \"PID=4242\""));
        assert!(text.contains("taskkill /pid %PID% /f"));
        assert!(text.contains("start \"\" \"%TARGET%\\featherocr-app.exe\""));
        // 不再依赖 timeout（无控制台时会跳过等待）
        assert!(!text.contains("timeout"));
        // 全部是 CRLF，没有裸 LF
        assert!(!text.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn bat_escape_doubles_percent() {
        assert_eq!(bat_escape("C:\\a%b%"), "C:\\a%%b%%");
        assert_eq!(bat_escape("plain"), "plain");
    }

    #[test]
    fn system_tls_connector_available() {
        // https 更新源依赖系统 TLS；至少保证连接器能初始化（不触网）。
        assert!(native_tls::TlsConnector::new().is_ok());
        assert!(is_http("HTTPS://example.com/x"));
    }

    // ---- helpers ----

    fn sha_hex(data: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(data);
        format!("{:x}", h.finalize())
    }

    /// 制造一个「顶层文件夹」布局的 zip：FeatherOCR-0.1.1-win64/featherocr-app.exe 等。
    fn make_zip() -> Vec<u8> {
        use std::io::Write;
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            let top = "FeatherOCR-0.1.1-win64";
            zip.add_directory(format!("{top}/"), opts).unwrap();
            zip.start_file(format!("{top}/featherocr-app.exe"), opts).unwrap();
            zip.write_all(b"MZ-exe-placeholder").unwrap();
            zip.start_file(format!("{top}/models/pp-ocrv5-mobile/.gitkeep"), opts).unwrap();
            zip.write_all(b"").unwrap();
            zip.finish().unwrap();
        }
        buf.into_inner()
    }
}
