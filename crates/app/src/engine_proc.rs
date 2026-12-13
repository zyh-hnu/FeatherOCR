//! 识别引擎子进程。
//!
//! 背景（docs/benchmark.md「卸载后私有不回基线定位」）：ORT 运行时惰性保留的私有内存
//! 在进程内无法靠配置归还，只有进程退出才会还给系统。所以把引擎放进一个随时可退出的
//! 子进程：主进程常驻只剩托盘，空闲时关掉管道、子进程退出，内存整体归零。
//!
//! 同一个 exe 以 `--engine-worker` 启动为子进程（`main` 最先分流，不碰日志/单实例/DPI），
//! 通过 stdin/stdout 走二进制帧协议：
//!
//! - 请求 `K_LOAD`：加载模型（预热用，应答 `{}`）；
//! - 请求 `K_RECOGNIZE`：`u32 宽 | u32 高 | u32 行距 | u8 补空格 | u64 长度 | BGRA 像素`；
//! - 应答：`u8 状态 | u32 长度 | 载荷`（成功为 JSON 结果，失败为错误文本）。
//!
//! stdin 读到 EOF 即退出（父进程退出或主动关闭管道都会触发）。

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use featherocr_capture::Frame;
use featherocr_engine::geom::Point;
use featherocr_engine::{
    Engine, EngineConfig, ModelFiles, OcrResult, Provider, RecognizeOptions, Scratch, TextBox,
    Timing,
};
use serde::{Deserialize, Serialize};

/// 子进程模式的命令行开关。
pub const FLAG: &str = "--engine-worker";

const K_LOAD: u8 = 1;
const K_RECOGNIZE: u8 = 2;
const ST_OK: u8 = 0;
const ST_ERR: u8 = 1;
/// 单帧像素上限（防御损坏的长度字段）。
const MAX_FRAME_BYTES: u64 = 512 << 20;
/// 单条应答载荷上限。
const MAX_REPLY_BYTES: usize = 64 << 20;

// ======================================================================
// 协议编解码（父子共用，可单测）
// ======================================================================

/// 请求头；像素读进调用方复用的缓冲，有效长度为 `len`。
struct Request {
    width: u32,
    height: u32,
    stride: u32,
    insert_cjk_spaces: bool,
    len: usize,
}

fn write_recognize(
    w: &mut impl Write,
    width: u32,
    height: u32,
    stride: u32,
    insert_cjk_spaces: bool,
    data: &[u8],
) -> io::Result<()> {
    let mut head = [0u8; 22];
    head[0] = K_RECOGNIZE;
    head[1..5].copy_from_slice(&width.to_le_bytes());
    head[5..9].copy_from_slice(&height.to_le_bytes());
    head[9..13].copy_from_slice(&stride.to_le_bytes());
    head[13] = u8::from(insert_cjk_spaces);
    head[14..22].copy_from_slice(&(data.len() as u64).to_le_bytes());
    w.write_all(&head)?;
    w.write_all(data)?;
    w.flush()
}

/// 读取 `K_RECOGNIZE` 请求体（类型字节已被调用方读走）。
///
/// 像素读进 `data`（跨请求复用：只在需要更大时才扩容，避免每帧分配/释放整块缓冲）。
fn read_recognize(r: &mut impl Read, data: &mut Vec<u8>) -> io::Result<Request> {
    let mut head = [0u8; 21];
    r.read_exact(&mut head)?;
    let u32_at = |i: usize| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    let len = u64::from_le_bytes([
        head[13], head[14], head[15], head[16], head[17], head[18], head[19], head[20],
    ]);
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "帧长度异常"));
    }
    let len = len as usize;
    if data.len() < len {
        data.resize(len, 0);
    }
    r.read_exact(&mut data[..len])?;
    Ok(Request {
        width: u32_at(0),
        height: u32_at(4),
        stride: u32_at(8),
        insert_cjk_spaces: head[12] != 0,
        len,
    })
}

fn write_reply(w: &mut impl Write, reply: &Result<Vec<u8>, String>) -> io::Result<()> {
    let (status, payload): (u8, &[u8]) = match reply {
        Ok(p) => (ST_OK, p.as_slice()),
        Err(m) => (ST_ERR, m.as_bytes()),
    };
    w.write_all(&[status])?;
    w.write_all(&(payload.len() as u32).to_le_bytes())?;
    w.write_all(payload)?;
    w.flush()
}

fn read_reply(r: &mut impl Read) -> io::Result<Result<Vec<u8>, String>> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > MAX_REPLY_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "应答长度异常"));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok(if head[0] == ST_OK {
        Ok(payload)
    } else {
        Err(String::from_utf8_lossy(&payload).into_owned())
    })
}

// 应答载荷的线上格式：用 derive 结构体直接序列化/反序列化，不再先建 `serde_json::Value` 树
// （每个框原先要多次堆分配）。字段名保持不变，缺省字段按 0 / 空处理（与旧解码一致）。

#[derive(Serialize)]
struct WireBoxOut<'a> {
    q: [[f32; 2]; 4],
    t: &'a str,
    c: f32,
}

#[derive(Serialize)]
struct WireOut<'a> {
    boxes: Vec<WireBoxOut<'a>>,
    text: &'a str,
    timing: WireTiming,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WireBoxIn {
    q: [[f32; 2]; 4],
    t: String,
    c: f32,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WireIn {
    boxes: Vec<WireBoxIn>,
    text: String,
    timing: WireTiming,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct WireTiming {
    loaded: bool,
    load: f32,
    det: f32,
    cls: f32,
    rec: f32,
    rec_pre: f32,
    rec_infer: f32,
    post: f32,
    total: f32,
}

fn encode_result(r: &OcrResult) -> Vec<u8> {
    let t = &r.timing;
    let out = WireOut {
        boxes: r
            .boxes
            .iter()
            .map(|b| WireBoxOut { q: b.quad.map(|p| [p.x, p.y]), t: &b.text, c: b.confidence })
            .collect(),
        text: &r.text,
        timing: WireTiming {
            loaded: t.loaded_models,
            load: t.load_ms,
            det: t.det_ms,
            cls: t.cls_ms,
            rec: t.rec_ms,
            rec_pre: t.rec_pre_ms,
            rec_infer: t.rec_infer_ms,
            post: t.post_ms,
            total: t.total_ms,
        },
    };
    serde_json::to_vec(&out).unwrap_or_default()
}

fn decode_result(payload: &[u8]) -> Result<OcrResult, String> {
    let v: WireIn =
        serde_json::from_slice(payload).map_err(|e| format!("解析识别结果失败：{e}"))?;
    let t = v.timing;
    Ok(OcrResult {
        boxes: v
            .boxes
            .into_iter()
            .map(|b| TextBox {
                quad: b.q.map(|[x, y]| Point::new(x, y)),
                text: b.t,
                confidence: b.c,
            })
            .collect(),
        text: v.text,
        timing: Timing {
            loaded_models: t.loaded,
            load_ms: t.load,
            det_ms: t.det,
            cls_ms: t.cls,
            rec_ms: t.rec,
            rec_pre_ms: t.rec_pre,
            rec_infer_ms: t.rec_infer,
            post_ms: t.post,
            total_ms: t.total,
        },
    })
}

// ======================================================================
// 子进程侧
// ======================================================================

fn config_from_args(args: &[String]) -> Result<EngineConfig, String> {
    let (mut models, mut ort, mut provider) = (None, None, Provider::Cpu);
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--models" => models = it.next().cloned(),
            "--ort" => ort = it.next().cloned(),
            "--provider" => {
                if let Some(p) = it.next()
                    && matches!(p.as_str(), "directml" | "dml" | "gpu")
                {
                    provider = Provider::DirectMl;
                }
            }
            _ => {}
        }
    }
    let models = models.ok_or("缺少 --models 参数")?;
    let mut cfg = EngineConfig::new(models);
    cfg.models = ModelFiles::ppocrv5_mobile();
    cfg.provider = provider;
    cfg.ort_dll = ort.map(PathBuf::from);
    Ok(cfg)
}

/// 子进程主循环：返回进程退出码。
pub fn serve(args: &[String]) -> i32 {
    let cfg = match config_from_args(args) {
        Ok(c) => c,
        Err(m) => {
            eprintln!("{m}");
            return 2;
        }
    };
    let mut engine = Engine::new(cfg);
    let mut scratch = Scratch::default();
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    // 帧缓冲跨请求复用：只增不减，进程空闲退出时一并归还
    let mut frame_buf: Vec<u8> = Vec::new();
    loop {
        let mut kind = [0u8; 1];
        if input.read_exact(&mut kind).is_err() {
            return 0; // 管道关闭：父进程要求退出
        }
        let reply: Result<Vec<u8>, String> = match kind[0] {
            K_LOAD => engine.load(false).map(|()| b"{}".to_vec()).map_err(|e| format!("{e:#}")),
            K_RECOGNIZE => {
                let Ok(req) = read_recognize(&mut input, &mut frame_buf) else {
                    return 0;
                };
                let opts = RecognizeOptions {
                    insert_cjk_spaces: req.insert_cjk_spaces,
                    ..RecognizeOptions::default()
                };
                engine
                    .recognize_bgra_with(
                        req.width,
                        req.height,
                        req.stride,
                        &frame_buf[..req.len],
                        &opts,
                        &mut scratch,
                    )
                    .map(|r| encode_result(&r))
                    .map_err(|e| format!("{e:#}"))
            }
            _ => return 3,
        };
        if write_reply(&mut out, &reply).is_err() {
            return 0;
        }
    }
}

// ======================================================================
// 父进程侧
// ======================================================================

/// 一个运行中的引擎子进程。丢弃即关闭管道并等待其退出（超时强杀）。
pub struct Remote {
    /// `Drop` 时移交给后台回收线程，所以是 `Option`。
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: ChildStdout,
    /// 已发出但尚未读取应答的预热请求数（应答按顺序返回）。
    pending: usize,
}

/// 把子进程 stderr 转发进日志（`featherocr.log`）：子进程的 panic、ORT / DirectML 初始化
/// 报错原先被丢弃。读到 EOF（子进程退出）线程自行结束；管道必须一直被读空，否则子进程写满会阻塞。
fn forward_stderr(stderr: ChildStderr) {
    const MAX_LOGGED_LINES: usize = 200;
    let _ = std::thread::Builder::new().name("featherocr-engine-stderr".into()).spawn(move || {
        use std::io::BufRead;
        let mut reader = io::BufReader::new(stderr);
        let mut buf = Vec::new();
        let mut logged = 0usize;
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if logged >= MAX_LOGGED_LINES {
                continue;
            }
            let line = String::from_utf8_lossy(&buf);
            let line = line.trim_end();
            if line.is_empty() {
                continue;
            }
            logged += 1;
            let shown: String = line.chars().take(2000).collect();
            tracing::warn!("识别子进程 stderr：{shown}");
            if logged == MAX_LOGGED_LINES {
                tracing::warn!("识别子进程 stderr 已记录 {MAX_LOGGED_LINES} 行，后续不再记录");
            }
        }
    });
}

fn broken() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "识别子进程管道已关闭")
}

impl Remote {
    pub fn spawn(cfg: &EngineConfig) -> io::Result<Self> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg(FLAG)
            .arg("--models")
            .arg(&cfg.models_dir)
            .arg("--provider")
            .arg(cfg.provider.as_str());
        if let Some(dll) = &cfg.ort_dll {
            cmd.arg("--ort").arg(dll);
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW：调试构建（控制台子系统）下也不闪黑窗
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn()?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            return Err(io::Error::other("无法获取子进程管道"));
        };
        if let Some(stderr) = child.stderr.take() {
            forward_stderr(stderr);
        }
        Ok(Self { child: Some(child), stdin: Some(stdin), stdout, pending: 0 })
    }

    /// 让子进程开始加载模型（不等待完成）。用于「按下快捷键 → 用户拖选区」期间并行加载。
    pub fn prewarm(&mut self) -> io::Result<()> {
        let w = self.stdin.as_mut().ok_or_else(broken)?;
        w.write_all(&[K_LOAD])?;
        w.flush()?;
        self.pending += 1;
        Ok(())
    }

    /// 等待所有已发出的预热完成。
    pub fn sync(&mut self) -> io::Result<()> {
        while self.pending > 0 {
            let _ = read_reply(&mut self.stdout)?;
            self.pending -= 1;
        }
        Ok(())
    }

    /// 识别一帧。外层 `Err` = 通信失败（子进程已死，应重启）；内层 `Err` = 引擎报错。
    pub fn recognize(
        &mut self,
        frame: &Frame,
        insert_cjk_spaces: bool,
    ) -> io::Result<Result<OcrResult, String>> {
        self.sync()?;
        let w = self.stdin.as_mut().ok_or_else(broken)?;
        write_recognize(
            w,
            frame.width,
            frame.height,
            frame.stride,
            insert_cjk_spaces,
            &frame.bgra,
        )?;
        Ok(read_reply(&mut self.stdout)?.and_then(|p| decode_result(&p)))
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.stdin.take(); // 关闭管道 → 子进程读到 EOF 自行退出
        let Some(mut child) = self.child.take() else { return };
        // 回收放到后台线程：驱动卸载卡顿时最多等 3 秒，不能让识别线程陪着阻塞、
        // 拖慢下一轮预热和识别。超时强杀。
        let spawned =
            std::thread::Builder::new().name("featherocr-engine-reap".into()).spawn(move || {
                let t0 = Instant::now();
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => return,
                        Ok(None) if t0.elapsed() < Duration::from_secs(3) => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return;
                        }
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("启动子进程回收线程失败（子进程会因管道关闭自行退出）：{e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample() -> OcrResult {
        let q = |x: f32| {
            [
                Point::new(x, 1.5),
                Point::new(x + 10.25, 1.5),
                Point::new(x + 10.25, 20.0),
                Point::new(x, 20.0),
            ]
        };
        OcrResult {
            boxes: vec![
                TextBox { quad: q(3.0), text: "你好 world".into(), confidence: 0.987_654 },
                TextBox { quad: q(40.5), text: "第二行".into(), confidence: 0.5 },
            ],
            text: "你好 world\n第二行".into(),
            timing: Timing {
                loaded_models: true,
                load_ms: 12.5,
                det_ms: 30.25,
                cls_ms: 0.0,
                rec_ms: 55.125,
                rec_pre_ms: 3.5,
                rec_infer_ms: 50.0,
                post_ms: 0.75,
                total_ms: 100.0,
            },
        }
    }

    #[test]
    fn result_roundtrips_exactly() {
        let r = sample();
        assert_eq!(decode_result(&encode_result(&r)).unwrap(), r);
    }

    #[test]
    fn decode_rejects_garbage() {
        assert!(decode_result(b"not json").is_err());
    }

    #[test]
    fn recognize_request_roundtrips() {
        let data: Vec<u8> = (0..64u8).collect();
        let mut buf = Vec::new();
        write_recognize(&mut buf, 4, 4, 16, true, &data).unwrap();
        let mut cur = Cursor::new(buf);
        let mut kind = [0u8; 1];
        cur.read_exact(&mut kind).unwrap();
        assert_eq!(kind[0], K_RECOGNIZE);
        let mut buf = Vec::new();
        let req = read_recognize(&mut cur, &mut buf).unwrap();
        assert_eq!((req.width, req.height, req.stride), (4, 4, 16));
        assert!(req.insert_cjk_spaces);
        assert_eq!(&buf[..req.len], &data[..]);

        // 缓冲复用：更小的下一帧不应重新分配，且只读取自己的长度
        let small: Vec<u8> = (0..16u8).collect();
        let mut buf2 = Vec::new();
        write_recognize(&mut buf2, 2, 2, 8, false, &small).unwrap();
        let mut cur2 = Cursor::new(buf2);
        cur2.read_exact(&mut kind).unwrap();
        let cap = buf.capacity();
        let req2 = read_recognize(&mut cur2, &mut buf).unwrap();
        assert_eq!(&buf[..req2.len], &small[..]);
        assert_eq!(buf.capacity(), cap, "更小的帧应复用原缓冲，不重新分配");
    }

    #[test]
    fn oversized_frame_is_rejected() {
        let mut head = vec![0u8; 21];
        head[13..21].copy_from_slice(&(MAX_FRAME_BYTES + 1).to_le_bytes());
        assert!(read_recognize(&mut Cursor::new(head), &mut Vec::new()).is_err());
    }

    #[test]
    fn reply_roundtrips_ok_and_err() {
        let mut buf = Vec::new();
        write_reply(&mut buf, &Ok(b"abc".to_vec())).unwrap();
        write_reply(&mut buf, &Err("模型缺失".into())).unwrap();
        let mut cur = Cursor::new(buf);
        assert_eq!(read_reply(&mut cur).unwrap(), Ok(b"abc".to_vec()));
        assert_eq!(read_reply(&mut cur).unwrap(), Err("模型缺失".to_string()));
        assert!(read_reply(&mut cur).is_err(), "流结束应报错");
    }

    #[test]
    fn args_build_engine_config() {
        let args: Vec<String> = [
            "app.exe",
            FLAG,
            "--models",
            "D:/m",
            "--provider",
            "directml",
            "--ort",
            "D:/o/onnxruntime.dll",
        ]
        .map(String::from)
        .to_vec();
        let cfg = config_from_args(&args).unwrap();
        assert_eq!(cfg.models_dir, PathBuf::from("D:/m"));
        assert_eq!(cfg.provider, Provider::DirectMl);
        assert_eq!(cfg.ort_dll, Some(PathBuf::from("D:/o/onnxruntime.dll")));
        assert!(config_from_args(&[FLAG.to_string()]).is_err(), "缺少 --models 应报错");
    }
}
