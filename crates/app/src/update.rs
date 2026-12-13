//! 版本更新机制（内网优先）。
//!
//! 更新源协议：`update_url` 指向一个“基础目录”（HTTP(S) URL 或本地路径 / UNC），
//! 目录下需提供（与发行包同目录生成）：
//! - `latest.json`：
//!   ```json
//!   { "version": "0.1.1", "notes": "修复 xxx", "zip": "FeatherOCR-0.1.1-win64.zip", "sha256": "…" }
//!   ```
//! - `zip` 字段对应的发行 zip（顶层为一个文件夹，内部为 exe/dll/models/LICENSE）。`zip` 只能是纯文件名。
//! - `latest.json.sig`：对 `latest.json` 原始字节的 ed25519 detached 签名（hex）。
//!   用 `tools/make-update-manifest.ps1` 生成；公钥内置在本文件的 `UPDATE_PUBKEY_HEX`。
//!
//! 流程：检查 latest.json → 版本比较 → 流式下载 zip 到磁盘（边写边算 SHA256，不整包进内存）→ 校验 → 解压到
//! `%LOCALAPPDATA%\FeatherOCR\update\stage` → 生成 `apply-update.bat`（等旧进程
//! 退出后把 stage 内容覆盖到 exe 目录并重启）→ 退出当前进程。
//!
//! 安全与可靠性：
//! - 任何网络/IO 失败只返回错误给界面，不影响主流程。
//! - 远程更新源只允许 https；清单必须带有效签名（SHA256 与清单同源，单靠它防不了被攻陷的源），
//!   验签失败 / 缺签名一律拒绝；SHA256 不匹配也拒绝安装。
//! - 覆盖前先检查 stage 里确有当前 exe，并把将被覆盖的旧文件备份到 `backup/`；
//!   `xcopy` 重试仍失败则从备份还原，再启动旧版本，不会留下新旧混杂的目录。
//! - 更新包不触碰配置目录（config.json / usage.jsonl / logs）。

use std::cmp::Ordering;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;

/// 语义化版本 `x.y.z[-预发布]`。预发布版本低于同号正式版（`1.2.3-beta < 1.2.3`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    /// 预发布标识（`-` 之后，如 `beta.1`）；空串 = 正式版。
    pub pre: String,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre)?;
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| cmp_pre(&self.pre, &other.pre))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 预发布标识比较（SemVer 2.0 §11）：空串（正式版）最大；按 `.` 分段，
/// 纯数字段按数值比、且小于字母段；前缀相同时段数少的更小。
fn cmp_pre(a: &str, b: &str) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }
    let (mut ai, mut bi) = (a.split('.'), b.split('.'));
    loop {
        let ord = match (ai.next(), bi.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => match (x.parse::<u64>(), y.parse::<u64>()) {
                (Ok(x), Ok(y)) => x.cmp(&y),
                (Ok(_), Err(_)) => Ordering::Less,
                (Err(_), Ok(_)) => Ordering::Greater,
                (Err(_), Err(_)) => x.cmp(y),
            },
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
}

impl Version {
    /// 解析 `[v]x.y[.z][-预发布][+构建元数据]`。预发布标识（如 `beta.1`）参与比较，
    /// 构建元数据（`+` 之后）忽略。
    pub fn parse(s: &str) -> Result<Self> {
        let raw = s.trim().trim_start_matches(['v', 'V']);
        let no_build = raw.split('+').next().unwrap_or("");
        let (core, pre) = no_build.split_once('-').unwrap_or((no_build, ""));
        if no_build.contains('-') {
            let valid_chars =
                pre.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
            if pre.is_empty() || !valid_chars || pre.split('.').any(str::is_empty) {
                bail!("预发布标识非法：{raw}");
            }
        }
        let mut parts = core.split('.');
        let major = parts.next().unwrap_or("").trim();
        let minor = parts.next().ok_or_else(|| anyhow!("版本号缺少 minor：{raw}"))?.trim();
        let patch = parts.next().map_or("0", str::trim);
        if parts.next().is_some() {
            bail!("版本号段过多：{raw}");
        }
        Ok(Self {
            major: major.parse().with_context(|| format!("major 非数字：{raw}"))?,
            minor: minor.parse().with_context(|| format!("minor 非数字：{raw}"))?,
            patch: patch.parse().with_context(|| format!("patch 非数字：{raw}"))?,
            pre: pre.to_owned(),
        })
    }

    pub fn current() -> Self {
        // Cargo 保证包版本是合法 semver；万一解析失败也不能 panic（release 是 panic=abort，
        // 会带走整个托盘进程）：记日志并退化为 0.0.0，有清单验签兜底，最坏只是多提示一次更新。
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or_else(|e| {
            tracing::error!("程序版本号无法解析：{e:#}");
            Self { major: 0, minor: 0, patch: 0, pre: String::new() }
        })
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
/// 解压后总字节数上限（2 GiB），防 Zip Bomb：压缩包本身小，解出来却能撑爆磁盘。
const MAX_UNZIPPED_BYTES: u64 = 2 << 30;
/// ZIP 条目数上限。
const MAX_ZIP_ENTRIES: usize = 20_000;

/// HTTP(S) GET，返回响应体。https 使用系统 TLS（SChannel），信任 Windows 证书库。
/// `what` 仅用于错误信息（如「HTTP 请求」「下载」）。
fn http_open(url: &str, timeout: Duration, what: &str) -> Result<Box<dyn Read + Send + Sync>> {
    let tls = native_tls::TlsConnector::new().context("初始化系统 TLS 失败")?;
    let agent = ureq::AgentBuilder::new().tls_connector(Arc::new(tls)).timeout(timeout).build();
    let resp = agent.get(url).call().map_err(|e| anyhow!("{what}失败：{e}"))?;
    Ok(resp.into_reader())
}

/// HTTP(S) GET 整个读进内存——只用于小文件（清单）；大文件用 [`download_zip`] 流式落盘。
fn http_get(url: &str, timeout: Duration, max_bytes: u64, what: &str) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    http_open(url, timeout, what)?
        .take(max_bytes + 1)
        .read_to_end(&mut buf)
        .with_context(|| format!("读取{what}内容失败"))?;
    if buf.len() as u64 > max_bytes {
        bail!("{what}内容超过大小上限（{max_bytes} 字节）");
    }
    Ok(buf)
}

/// 远程更新源只允许 https：明文 http 下中间人能同时替换清单和 zip。本地路径 / UNC 不受影响。
fn ensure_secure_source(base: &str) -> Result<()> {
    if base.trim().to_ascii_lowercase().starts_with("http://") {
        bail!("更新源必须使用 https://（明文 http 可被中间人篡改）：{base}");
    }
    Ok(())
}

/// `zip` 字段只接受纯文件名（ASCII 字母数字与 `.-_+`，以 `.zip` 结尾）。
/// 否则 `../x`、绝对路径、`C:x`、UNC 会让本地源读到任意文件，或让 URL 指向别处；
/// 同时排除 `CON.zip` 这类 Windows 设备名。
pub fn validate_zip_name(name: &str) -> Result<()> {
    const RESERVED: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "COM", "LPT"];
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = RESERVED.iter().any(|r| {
        stem == *r
            || (stem.len() == 4
                && (*r == "COM" || *r == "LPT")
                && stem.starts_with(r)
                && stem.ends_with(|c: char| c.is_ascii_digit() && c != '0'))
    });
    let ok = !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name.to_ascii_lowercase().ends_with(".zip")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        && !device;
    if !ok {
        bail!("清单里的 zip 文件名不合法（只允许纯文件名）：{name:?}");
    }
    Ok(())
}

/// 内置的更新签名公钥（ed25519，hex）。对应私钥由发布者保管，见 `tools/make-update-manifest.ps1`。
const UPDATE_PUBKEY_HEX: &str = "6288a17f8a10c2749853bb67987448ce1aec22b9f55d4be7ec2ed63973b436ca";

fn decode_hex(s: &str) -> Result<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        bail!("十六进制长度或字符非法");
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| anyhow!("含非十六进制字符")))
        .collect()
}

fn embedded_key() -> Result<VerifyingKey> {
    let arr: [u8; 32] =
        decode_hex(UPDATE_PUBKEY_HEX)?.try_into().map_err(|_| anyhow!("公钥长度应为 32 字节"))?;
    VerifyingKey::from_bytes(&arr).map_err(|e| anyhow!("公钥无效：{e}"))
}

/// 校验清单的 detached 签名（`sig_text` 为 hex，可带首尾空白）。
fn verify_manifest_signature(data: &[u8], sig_text: &[u8], key: &VerifyingKey) -> Result<()> {
    let hex = std::str::from_utf8(sig_text).context("签名文件不是文本")?.trim();
    let arr: [u8; 64] = decode_hex(hex)?.try_into().map_err(|_| anyhow!("签名长度应为 64 字节"))?;
    key.verify_strict(data, &Signature::from_bytes(&arr))
        .map_err(|_| anyhow!("清单签名校验失败：更新源可能被篡改，已拒绝"))
}

/// 读取基础目录下的小文件（清单 / 签名）。
fn read_source_file(base: &str, name: &str) -> Result<Vec<u8>> {
    if is_http(base) {
        http_get(
            &format!("{}/{name}", base.trim_end_matches('/')),
            Duration::from_secs(8),
            MAX_MANIFEST_BYTES,
            "HTTP 请求",
        )
    } else {
        let p = Path::new(base).join(name);
        fs::read(&p).with_context(|| format!("读取 {} 失败", p.display()))
    }
}

/// 读取并验签基础目录下的 `latest.json`（detached 签名 `latest.json.sig`）。
/// 先验签再解析：未经验证的内容不进 JSON 解析器。
fn fetch_manifest(base: &str, key: &VerifyingKey) -> Result<LatestInfo> {
    ensure_secure_source(base)?;
    let data = read_source_file(base, "latest.json")?;
    let sig = read_source_file(base, "latest.json.sig")
        .context("读取清单签名失败（更新源缺少 latest.json.sig）")?;
    verify_manifest_signature(&data, &sig, key)?;
    let info: LatestInfo = serde_json::from_slice(&data).context("latest.json 格式错误")?;
    validate_zip_name(&info.zip)?;
    Ok(info)
}

/// 检查是否有新版本（用内置公钥验签）。
pub fn check_latest(base: &str) -> CheckOutcome {
    match embedded_key() {
        Ok(key) => check_latest_with_key(base, &key),
        Err(e) => CheckOutcome::Error(format!("内置更新公钥无效：{e:#}")),
    }
}

/// 同 [`check_latest`]，公钥由调用方给出（测试用）。
fn check_latest_with_key(base: &str, key: &VerifyingKey) -> CheckOutcome {
    let info = match fetch_manifest(base, key) {
        Ok(i) => i,
        Err(e) => return CheckOutcome::Error(format!("{e:#}")),
    };
    let remote = match Version::parse(&info.version) {
        Ok(v) => v,
        Err(e) => return CheckOutcome::Error(format!("远端版本号非法：{e:#}")),
    };
    if remote > Version::current() { CheckOutcome::Available(info) } else { CheckOutcome::UpToDate }
}

/// 边读边写盘并计算 SHA256（hex 小写），返回摘要。全程只占一个 64 KiB 缓冲，
/// 超过 `max_bytes` 立即中止——整包 zip 不再读进内存。
fn copy_hashed(
    mut reader: impl Read,
    writer: &mut impl Write,
    max_bytes: u64,
    what: &str,
) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 << 10];
    let mut total: u64 = 0;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e).with_context(|| format!("读取{what}内容失败")),
        };
        total += n as u64;
        if total > max_bytes {
            bail!("{what}内容超过大小上限（{max_bytes} 字节）");
        }
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n]).with_context(|| format!("写入{what}文件失败"))?;
    }
    writer.flush().with_context(|| format!("写入{what}文件失败"))?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// 比对 SHA256 摘要（不区分大小写）。
fn check_digest(got_hex: &str, expected_hex: &str) -> Result<()> {
    if !got_hex.eq_ignore_ascii_case(expected_hex.trim()) {
        bail!("SHA256 不匹配：期望 {expected_hex}，实际 {got_hex}");
    }
    Ok(())
}

/// 流式下载 zip 到 `dest` 并校验 SHA256；失败（含校验不符）会删除已写出的文件。
pub fn download_zip(base: &str, info: &LatestInfo, dest: &Path) -> Result<()> {
    // 清单已验签，这里仍再校验一遍：download_zip 是公开入口，不能信任调用方传入的 info
    ensure_secure_source(base)?;
    validate_zip_name(&info.zip)?;
    let mut file =
        fs::File::create(dest).with_context(|| format!("创建 {} 失败", dest.display()))?;
    let copied = if is_http(base) {
        let url = format!("{}/{}", base.trim_end_matches('/'), info.zip);
        http_open(&url, Duration::from_secs(60), "下载")
            .and_then(|r| copy_hashed(r, &mut file, MAX_ZIP_BYTES, "下载"))
    } else {
        let src = Path::new(base).join(&info.zip);
        fs::File::open(&src)
            .with_context(|| format!("读取 {} 失败", src.display()))
            .and_then(|r| copy_hashed(r, &mut file, MAX_ZIP_BYTES, "下载"))
    };
    drop(file);
    let verified = copied.and_then(|digest| check_digest(&digest, &info.sha256));
    if verified.is_err() {
        let _ = fs::remove_file(dest);
    }
    verified
}

/// 更新暂存根目录：`%LOCALAPPDATA%\FeatherOCR\update`。
pub fn update_root() -> Result<PathBuf> {
    let local = dirs::data_local_dir().context("找不到本地应用数据目录")?;
    Ok(local.join("FeatherOCR").join("update"))
}

/// 把磁盘上的 ZIP 解压到 `root/stage/`，并剥掉顶层单文件夹（发行包布局）。
pub fn unzip_to_stage(zip_path: &Path, root: &Path) -> Result<PathBuf> {
    let file =
        fs::File::open(zip_path).with_context(|| format!("打开 {} 失败", zip_path.display()))?;
    unzip_to_stage_limited(file, root, MAX_UNZIPPED_BYTES)
}

/// 更新准备的完整流程：流式下载 → 校验 → 解压到 stage，返回 stage 目录。
/// 中间的 `root/update.zip` 无论成败都会删除。
pub fn fetch_and_stage(base: &str, info: &LatestInfo, root: &Path) -> Result<PathBuf> {
    fs::create_dir_all(root).with_context(|| format!("创建 {} 失败", root.display()))?;
    let zip_path = root.join("update.zip");
    let staged = download_zip(base, info, &zip_path).and_then(|()| unzip_to_stage(&zip_path, root));
    if let Err(e) = fs::remove_file(&zip_path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("清理更新包 {} 失败：{e}", zip_path.display());
    }
    staged
}

/// 路径是否只由普通分量组成（拒绝 `..`、根、盘符前缀，以及带 `:` 的分量——NTFS 备用数据流）。
fn is_safe_relative(rel: &Path) -> bool {
    rel.components().all(|c| match c {
        std::path::Component::Normal(s) => !s.to_string_lossy().contains(':'),
        std::path::Component::CurDir => true,
        _ => false,
    })
}

/// 同 [`unzip_to_stage`]，`max_total` 为解压后总字节数上限。
fn unzip_to_stage_limited(
    reader: impl Read + std::io::Seek,
    root: &Path,
    max_total: u64,
) -> Result<PathBuf> {
    let stage = root.join("stage");
    if stage.exists() {
        fs::remove_dir_all(&stage).context("清理旧 stage 失败")?;
    }
    fs::create_dir_all(&stage).context("创建 stage 失败")?;

    let mut archive = zip::ZipArchive::new(reader).context("ZIP 解析失败")?;
    if archive.len() > MAX_ZIP_ENTRIES {
        bail!("ZIP 条目过多：{}（上限 {MAX_ZIP_ENTRIES}）", archive.len());
    }
    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).context("读取 ZIP 条目失败")?;
        let name = entry.name().context("ZIP 条目名无效")?.to_string();
        // 防止路径穿越，两层检查：
        // 1) 先对原始条目名做严格检查：只放行普通分量，盘符前缀（C:/、C:x）、根、`..`、
        //    带 `:` 的分量（NTFS 备用数据流）一律拒绝。zip 库的 enclosed_name 对前导根 / 盘符
        //    是“剥掉”而不是拒绝（`C:/evil.txt` → `evil.txt`），所以不能单独依赖它；
        // 2) 再交给 enclosed_name 兜底（Windows 保留设备名、结尾点 / 空格、`\0` 等）。
        if !is_safe_relative(Path::new(&name)) {
            bail!("ZIP 含非法路径：{name}");
        }
        let Some(rel) = entry.enclosed_name() else {
            bail!("ZIP 含非法路径：{name}");
        };
        let out_path = stage.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .with_context(|| format!("创建目录 {} 失败", out_path.display()))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("创建目录 {} 失败", parent.display()))?;
            }
            let mut f = fs::File::create(&out_path)
                .with_context(|| format!("创建 {} 失败", out_path.display()))?;
            // 以实际读到的字节数计总量（不信任条目头里声明的大小）；多读 1 字节用来判断是否越界。
            let remaining = max_total.saturating_sub(total);
            let n = std::io::copy(&mut (&mut entry).take(remaining + 1), &mut f)
                .context("解压写入失败")?;
            total += n;
            if total > max_total {
                bail!("ZIP 解压后总大小超过上限（{max_total} 字节），已中止");
            }
        }
    }

    // 剥掉顶层单文件夹（发行包 zip 含 `FeatherOCR-<版本>-win64/` 顶层）
    let entries: Vec<fs::DirEntry> = fs::read_dir(&stage)
        .context("读取 stage 目录失败")?
        .collect::<std::io::Result<Vec<_>>>()
        .context("枚举 stage 目录失败")?;
    if entries.len() == 1 && entries[0].file_type().map(|t| t.is_dir()).unwrap_or(false) {
        let inner = entries[0].path();
        for e in fs::read_dir(&inner)? {
            let e = e?;
            let dest = stage.join(e.file_name());
            fs::rename(e.path(), &dest)
                .with_context(|| format!("移动 {} 失败", e.path().display()))?;
        }
        fs::remove_dir_all(&inner).with_context(|| format!("清理 {} 失败", inner.display()))?;
    }
    Ok(stage)
}

/// apply-update.bat 模板（`@TARGET@` / `@EXE@` / `@PID@` 由 [`write_apply_bat`] 替换）。
///
/// 设计要点：
/// - 第二行 `chcp 65001`：文件以无 BOM 的 UTF-8 写出，安装路径含中文也能被 cmd 正确解析；
/// - 不用 `timeout`（无控制台句柄时会直接返回，等于没等）；改为 `ping` 定时 + 按 PID 轮询，
///   旧进程自己退出最好，超过约 15 s 才 `taskkill /pid` 强杀；
/// - `xcopy` 失败（文件仍被占用）最多重试 5 次；只有复制成功才删除 stage 与 backup；
///   仍失败则从 `backup/`（覆盖前由 [`prepare_rollback`] 备份的旧文件）还原再启动旧版，结果写 apply-update.log；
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
rd /s /q "%~dp0backup" >nul 2>&1
goto launch
:fail
echo %date% %time% xcopy failed, rolling back from backup >> "%~dp0apply-update.log"
set /a R=0
:dorestore
xcopy /y /e /q "%~dp0backup" "%TARGET%" >nul 2>&1
if not errorlevel 1 goto restored
set /a R+=1
if %R% geq 5 goto restorefail
ping -n 3 127.0.0.1 >nul
goto dorestore
:restored
echo %date% %time% rollback ok, old version restored >> "%~dp0apply-update.log"
goto launch
:restorefail
echo %date% %time% ROLLBACK FAILED, backup kept in %~dp0backup >> "%~dp0apply-update.log"
:launch
start "" "%TARGET%\@EXE@"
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
pub fn write_apply_bat(root: &Path, exe_dir: &Path, exe_name: &str, pid: u32) -> Result<PathBuf> {
    let bat = root.join("apply-update.bat");
    let content = APPLY_BAT_TEMPLATE
        .replace("@EXE@", &bat_escape(exe_name))
        .replace("@TARGET@", &bat_escape(&exe_dir.display().to_string()))
        .replace("@PID@", &pid.to_string())
        .replace('\n', "\r\n");
    fs::write(&bat, content).with_context(|| format!("写入 {} 失败", bat.display()))?;
    Ok(bat)
}

/// 安装目录是否可写（写一个探针文件再删掉）。
/// `Program Files` 等目录没有管理员权限时 xcopy 会静默失败，所以在下载前先探测，
/// 不可写就直接给界面一条可操作的错误，而不是下载完又悄悄拉起旧版。
pub fn ensure_dir_writable(dir: &Path) -> Result<()> {
    let probe = dir.join(format!(".featherocr-write-test-{}", std::process::id()));
    fs::write(&probe, b"").with_context(|| {
        format!(
            "安装目录 {} 不可写（可能需要管理员权限）：请以管理员身份运行本程序，或手动下载并覆盖",
            dir.display()
        )
    })?;
    let _ = fs::remove_file(&probe);
    Ok(())
}

/// 覆盖前的准备：确认 stage 里确有当前 exe，并把 stage 将覆盖的旧文件备份到 `root/backup`。
///
/// - stage 缺目标 exe（包不对 / exe 被改名）时直接报错：否则覆盖后 bat 启动的仍是旧 exe；
/// - 只备份「stage 里有且安装目录里已存在」的文件，不整目录复制；
/// - 备份目录每次先清空。`apply-update.bat` 在 xcopy 失败时用它还原。
pub fn prepare_rollback(
    stage: &Path,
    exe_dir: &Path,
    exe_name: &str,
    root: &Path,
) -> Result<PathBuf> {
    let staged_exe = stage.join(exe_name);
    let exe_ok = fs::metadata(&staged_exe).map(|m| m.is_file() && m.len() > 0).unwrap_or(false);
    if !exe_ok {
        bail!("更新包里没有 {exe_name}，已中止（包不完整，或程序文件被改名）");
    }
    let backup = root.join("backup");
    if backup.exists() {
        fs::remove_dir_all(&backup).context("清理旧备份失败")?;
    }
    fs::create_dir_all(&backup).context("创建备份目录失败")?;
    backup_replaced(stage, stage, exe_dir, &backup)?;
    Ok(backup)
}

fn backup_replaced(dir: &Path, stage: &Path, target: &Path, backup: &Path) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("读取 {} 失败", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            backup_replaced(&path, stage, target, backup)?;
            continue;
        }
        let rel = path.strip_prefix(stage).context("stage 路径异常")?;
        let old = target.join(rel);
        if old.is_file() {
            let dst = backup.join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&old, &dst).with_context(|| format!("备份 {} 失败", old.display()))?;
        }
    }
    Ok(())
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

    use crate::test_util::TempDir;

    #[test]
    fn version_parse_compare() {
        let v = |s: &str| Version::parse(s).unwrap();
        let rel = |major, minor, patch| Version { major, minor, patch, pre: String::new() };
        assert_eq!(v("0.1.0"), rel(0, 1, 0));
        assert_eq!(v("v1.2.3"), rel(1, 2, 3));
        assert_eq!(v("1.2"), rel(1, 2, 0));
        assert_eq!(v("1.2.3+build5"), v("1.2.3"), "构建元数据忽略");
        assert!(v("1.2.3") > v("1.2.2"));
        assert!(v("1.3.0") > v("1.2.99"));
        assert!(v("0.1.1") > v("0.1.0"));
    }

    #[test]
    fn version_prerelease_ordering() {
        assert_eq!(v_pre("1.2.3-beta"), "beta");
        assert_eq!(Version::parse("1.2.3-beta.1").unwrap().to_string(), "1.2.3-beta.1");
        let v = |s: &str| Version::parse(s).unwrap();
        // 预发布 < 同号正式版，但 > 上一个正式版
        assert!(v("1.2.3-beta") < v("1.2.3"));
        assert!(v("1.2.3-rc.1") > v("1.2.2"));
        assert!(v("1.2.3-alpha") < v("1.2.3-beta"));
        assert!(v("1.2.3-beta.2") < v("1.2.3-beta.10"), "数字段按数值比");
        assert!(v("1.2.3-beta") < v("1.2.3-beta.1"), "前缀相同段数少者更小");
        assert!(v("1.2.3-1") < v("1.2.3-alpha"), "数字段小于字母段");
        for bad in ["x.y.z", "", "1", "1.2.3.4", "1.2.3-", "1.2.3-be ta", "1.2.3-a..b", "1.2.x"] {
            assert!(Version::parse(bad).is_err(), "应拒绝 {bad:?}");
        }
    }

    fn v_pre(s: &str) -> String {
        Version::parse(s).unwrap().pre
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

    fn test_key() -> ed25519_dalek::SigningKey {
        ed25519_dalek::SigningKey::from_bytes(&[7u8; 32])
    }

    fn to_hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// 在 `dir` 写 latest.json 与对应签名。
    fn write_signed(dir: &TempDir, json: &str, key: &ed25519_dalek::SigningKey) {
        use ed25519_dalek::Signer;
        fs::write(dir.path("latest.json"), json).unwrap();
        let sig = key.sign(json.as_bytes());
        fs::write(dir.path("latest.json.sig"), to_hex(&sig.to_bytes())).unwrap();
    }

    #[test]
    fn embedded_public_key_is_valid() {
        embedded_key().expect("内置公钥必须是合法的 ed25519 公钥");
    }

    #[test]
    fn check_latest_local_source() {
        let tmp = TempDir::new("check");
        let key = test_key();
        let vk = key.verifying_key();
        let zip_bytes = make_zip();
        let sha = sha_hex(&zip_bytes);
        write_signed(
            &tmp,
            &format!(
                r#"{{"version":"0.1.1","notes":"测试更新","zip":"test.zip","sha256":"{sha}"}}"#
            ),
            &key,
        );
        fs::write(tmp.path("test.zip"), &zip_bytes).unwrap();
        let base = tmp.0.to_str().unwrap();

        match check_latest_with_key(base, &vk) {
            CheckOutcome::Available(info) => {
                assert_eq!(info.version, "0.1.1");
                assert_eq!(info.zip, "test.zip");
            }
            other => panic!("应检测到新版，实际 {other:?}"),
        }

        // 相同版本 → UpToDate
        write_signed(
            &tmp,
            &format!(
                r#"{{"version":"{}","zip":"test.zip","sha256":"{sha}"}}"#,
                env!("CARGO_PKG_VERSION")
            ),
            &key,
        );
        assert!(matches!(check_latest_with_key(base, &vk), CheckOutcome::UpToDate));

        // 残缺源 → Error
        let empty = TempDir::new("empty");
        assert!(matches!(
            check_latest_with_key(empty.0.to_str().unwrap(), &vk),
            CheckOutcome::Error(_)
        ));
    }

    #[test]
    fn manifest_signature_is_enforced() {
        let tmp = TempDir::new("sig");
        let key = test_key();
        let vk = key.verifying_key();
        let base = tmp.0.to_str().unwrap();
        let json = r#"{"version":"9.9.9","zip":"a.zip","sha256":"00"}"#;

        // 缺签名文件
        fs::write(tmp.path("latest.json"), json).unwrap();
        assert!(matches!(check_latest_with_key(base, &vk), CheckOutcome::Error(_)), "缺签名应拒绝");

        // 正确签名通过
        write_signed(&tmp, json, &key);
        assert!(matches!(check_latest_with_key(base, &vk), CheckOutcome::Available(_)));

        // 清单被篡改（签名不变）
        fs::write(tmp.path("latest.json"), json.replace("9.9.9", "9.9.8")).unwrap();
        assert!(matches!(check_latest_with_key(base, &vk), CheckOutcome::Error(_)), "篡改应拒绝");

        // 别人的密钥签的
        let other = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
        write_signed(&tmp, json, &other);
        assert!(matches!(check_latest_with_key(base, &vk), CheckOutcome::Error(_)), "异密钥应拒绝");

        // 签名文件内容非法
        write_signed(&tmp, json, &key);
        fs::write(tmp.path("latest.json.sig"), "zz").unwrap();
        assert!(matches!(check_latest_with_key(base, &vk), CheckOutcome::Error(_)));
    }

    #[test]
    fn signed_manifest_with_path_in_zip_is_rejected() {
        let tmp = TempDir::new("zipname");
        let key = test_key();
        let vk = key.verifying_key();
        for bad in ["../secret.zip", "C:\\\\x.zip", "/abs.zip", "sub/a.zip"] {
            let json =
                format!(r#"{{"version":"9.9.9","zip":{},"sha256":"00"}}"#, serde_json::json!(bad));
            write_signed(&tmp, &json, &key);
            assert!(
                matches!(
                    check_latest_with_key(tmp.0.to_str().unwrap(), &vk),
                    CheckOutcome::Error(_)
                ),
                "签名有效但 zip 含路径也应拒绝：{bad}"
            );
        }
    }

    #[test]
    fn zip_name_validation() {
        for ok in ["a.zip", "FeatherOCR-0.1.1-win64.zip", "x_1+b.ZIP"] {
            assert!(validate_zip_name(ok).is_ok(), "应接受 {ok}");
        }
        for bad in [
            "",
            ".zip",
            "../a.zip",
            "..\\a.zip",
            "a/b.zip",
            "/abs.zip",
            "C:a.zip",
            "\\\\srv\\s\\a.zip",
            "a.exe",
            "a.zip.exe",
            "CON.zip",
            "nul.zip",
            "COM1.zip",
            "lpt9.zip",
            "a b.zip",
            "中文.zip",
            "a:stream.zip",
        ] {
            assert!(validate_zip_name(bad).is_err(), "应拒绝 {bad:?}");
        }
        assert!(validate_zip_name(&"a".repeat(130)).is_err(), "过长应拒绝");
    }

    #[test]
    fn plain_http_source_is_rejected() {
        let vk = test_key().verifying_key();
        match check_latest_with_key("http://example.invalid/featherocr", &vk) {
            CheckOutcome::Error(m) => assert!(m.contains("https"), "错误应说明要用 https：{m}"),
            other => panic!("http 源应被拒绝，实际 {other:?}"),
        }
        let info = LatestInfo {
            version: "9.9.9".into(),
            notes: String::new(),
            zip: "a.zip".into(),
            sha256: "00".into(),
        };
        let tmp = TempDir::new("http");
        assert!(download_zip("HTTP://example.invalid/x", &info, &tmp.path("o.zip")).is_err());
        assert!(!tmp.path("o.zip").exists());
    }

    #[test]
    fn download_rejects_zip_name_with_path() {
        let tmp = TempDir::new("dlpath");
        fs::write(tmp.path("secret.txt"), b"secret").unwrap();
        let sub = tmp.path("src");
        fs::create_dir_all(&sub).unwrap();
        let info = LatestInfo {
            version: "9.9.9".into(),
            notes: String::new(),
            zip: "../secret.txt".into(),
            sha256: sha_hex(b"secret"),
        };
        let dest = tmp.path("o.zip");
        assert!(download_zip(sub.to_str().unwrap(), &info, &dest).is_err());
        assert!(!dest.exists(), "不应读出源目录之外的文件");
    }

    #[test]
    fn prepare_rollback_backs_up_and_checks_exe() {
        let tmp = TempDir::new("rb");
        let (stage, target, root) = (tmp.path("stage"), tmp.path("app"), tmp.path("root"));
        fs::create_dir_all(stage.join("models")).unwrap();
        fs::create_dir_all(target.join("models")).unwrap();
        fs::create_dir_all(&root).unwrap();
        fs::write(target.join("a.exe"), b"old-exe").unwrap();
        fs::write(target.join("models/m.onnx"), b"old-model").unwrap();
        fs::write(target.join("config-like.json"), b"keep").unwrap();
        fs::write(stage.join("models/m.onnx"), b"new-model").unwrap();
        fs::write(stage.join("models/new.onnx"), b"brand-new").unwrap();

        // stage 里没有目标 exe → 中止，且不应动备份目录
        assert!(prepare_rollback(&stage, &target, "a.exe", &root).is_err());

        fs::write(stage.join("a.exe"), b"new-exe").unwrap();
        let backup = prepare_rollback(&stage, &target, "a.exe", &root).unwrap();
        assert_eq!(fs::read(backup.join("a.exe")).unwrap(), b"old-exe");
        assert_eq!(fs::read(backup.join("models/m.onnx")).unwrap(), b"old-model");
        assert!(!backup.join("models/new.onnx").exists(), "新增文件无需备份");
        assert!(!backup.join("config-like.json").exists(), "stage 不覆盖的文件不备份");

        // 空 exe 也视为不完整
        fs::write(stage.join("a.exe"), b"").unwrap();
        assert!(prepare_rollback(&stage, &target, "a.exe", &root).is_err());
    }

    #[test]
    fn bat_has_rollback_path() {
        let tmp = TempDir::new("bat-rb");
        let bat = write_apply_bat(&tmp.0, &PathBuf::from("C:\\App"), "a.exe", 1).unwrap();
        let text = fs::read_to_string(bat).unwrap();
        assert!(text.contains(":dorestore") && text.contains("%~dp0backup"), "失败要从备份还原");
        // 还原先于启动，且成功路径会清理备份
        assert!(text.find(":dorestore").unwrap() < text.find(":launch").unwrap());
        assert!(text.contains("rd /s /q \"%~dp0backup\""));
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
        let dest = tmp.path("downloaded.zip");
        download_zip(tmp.0.to_str().unwrap(), &info, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), zip_bytes);

        // sha 错误应拒绝，且不留下半成品文件
        let bad = LatestInfo { sha256: "00".repeat(32), ..info.clone() };
        let bad_dest = tmp.path("bad.zip");
        assert!(download_zip(tmp.0.to_str().unwrap(), &bad, &bad_dest).is_err());
        assert!(!bad_dest.exists(), "校验失败应删除已写出的文件");

        // 解压并剥顶层文件夹
        let root = tmp.path("update_root");
        fs::create_dir_all(&root).unwrap();
        let stage = unzip_to_stage(&dest, &root).unwrap();
        assert!(stage.join("featherocr-app.exe").is_file(), "顶层文件夹应被剥掉");
        assert!(stage.join("models/pp-ocrv5-mobile/.gitkeep").is_file());
    }

    #[test]
    fn fetch_and_stage_cleans_temp_zip() {
        let tmp = TempDir::new("fas");
        let zip_bytes = make_zip();
        fs::write(tmp.path("test.zip"), &zip_bytes).unwrap();
        let info = LatestInfo {
            version: "0.1.1".into(),
            notes: String::new(),
            zip: "test.zip".into(),
            sha256: sha_hex(&zip_bytes),
        };
        let root = tmp.path("root");
        let stage = fetch_and_stage(tmp.0.to_str().unwrap(), &info, &root).unwrap();
        assert!(stage.join("featherocr-app.exe").is_file());
        assert!(!root.join("update.zip").exists(), "中间 zip 应被删除");

        let bad = LatestInfo { sha256: "00".repeat(32), ..info };
        assert!(fetch_and_stage(tmp.0.to_str().unwrap(), &bad, &root).is_err());
        assert!(!root.join("update.zip").exists(), "校验失败也应清理");
    }

    #[test]
    fn write_bat_contains_expected() {
        let tmp = TempDir::new("bat");
        fs::create_dir_all(tmp.path("stage")).unwrap();
        let dir = PathBuf::from("C:\\App\\Fe 中文%x%");
        let bat = write_apply_bat(&tmp.0, &dir, "featherocr-app.exe", 4242).unwrap();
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
    fn bat_uses_actual_exe_name() {
        let tmp = TempDir::new("bat-exe");
        let bat = write_apply_bat(&tmp.0, &PathBuf::from("C:\\App"), "My OCR.exe", 1).unwrap();
        let text = fs::read_to_string(bat).unwrap();
        assert!(text.contains("start \"\" \"%TARGET%\\My OCR.exe\""));
        assert!(!text.contains("@EXE@"), "占位符必须被替换");
    }

    #[test]
    fn dir_writable_check() {
        let tmp = TempDir::new("w");
        assert!(ensure_dir_writable(&tmp.0).is_ok());
        assert!(ensure_dir_writable(&tmp.path("no-such-dir")).is_err());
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

    fn zip_with_entry(name: &str, body: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file(name, opts).unwrap();
            zip.write_all(body).unwrap();
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn unzip_rejects_unsafe_paths() {
        for name in [
            "../evil.txt",
            "a/../../evil.txt",
            "C:/evil.txt",
            "C:evil.txt",
            "/abs.txt",
            "a/b:stream",
        ] {
            let tmp = TempDir::new("evil");
            let root = tmp.path("r");
            fs::create_dir_all(&root).unwrap();
            let z = std::io::Cursor::new(zip_with_entry(name, b"x"));
            assert!(unzip_to_stage_limited(z, &root, MAX_UNZIPPED_BYTES).is_err(), "应拒绝 {name}");
            assert!(!tmp.path("evil.txt").exists(), "{name} 不应写出 stage 之外");
        }
    }

    #[test]
    fn unzip_enforces_total_size_limit() {
        let tmp = TempDir::new("bomb");
        let root = tmp.path("r");
        fs::create_dir_all(&root).unwrap();
        let z = zip_with_entry("a.bin", &[0u8; 4096]);
        let cur = || std::io::Cursor::new(z.as_slice());
        assert!(unzip_to_stage_limited(cur(), &root, 1024).is_err(), "超过上限应中止");
        assert!(unzip_to_stage_limited(cur(), &root, 8192).is_ok(), "上限内正常解压");
        assert!(is_safe_relative(Path::new("models/pp-ocrv5-mobile/.gitkeep")));
    }

    // ---- helpers ----

    /// 对内存数据校验 SHA256（生产代码只走流式 `copy_hashed` + `check_digest`）。
    fn verify_sha256(data: &[u8], expected_hex: &str) -> Result<()> {
        check_digest(&sha_hex(data), expected_hex)
    }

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
