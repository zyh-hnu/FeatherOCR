//! 识别引擎子进程的集成测试：启动真实的 `featherocr-app --engine-worker`，
//! 按 `engine_proc` 的二进制帧协议收发（协议常量在此复刻，协议改动时这里会先报错）。
//!
//! - 不需要模型的用例（EOF 退出、未知指令、崩溃检测）默认运行；
//! - 需要模型与 onnxruntime.dll 的用例标 `#[ignore]`：
//!   `cargo test -p featherocr-app --test engine_worker -- --include-ignored`

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const K_LOAD: u8 = 1;
const K_RECOGNIZE: u8 = 2;
const ST_OK: u8 = 0;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").canonicalize().expect("仓库根目录")
}

struct Worker {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: ChildStdout,
}

impl Worker {
    fn start() -> Self {
        let root = repo_root();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_featherocr-app"));
        cmd.arg("--engine-worker").arg("--models").arg(root.join("models/pp-ocrv5-mobile"));
        let dll = root.join("vendor/onnxruntime/cpu/onnxruntime.dll");
        if dll.is_file() {
            cmd.arg("--ort").arg(dll);
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = cmd.spawn().expect("启动子进程");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("子进程 stdout");
        Self { child, stdin, stdout }
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        let w = self.stdin.as_mut().ok_or_else(|| io::Error::other("stdin 已关闭"))?;
        w.write_all(bytes)?;
        w.flush()
    }

    fn reply(&mut self) -> io::Result<(u8, Vec<u8>)> {
        let mut head = [0u8; 5];
        self.stdout.read_exact(&mut head)?;
        let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
        let mut payload = vec![0u8; len];
        self.stdout.read_exact(&mut payload)?;
        Ok((head[0], payload))
    }

    fn load(&mut self) -> io::Result<(u8, Vec<u8>)> {
        self.send(&[K_LOAD])?;
        self.reply()
    }

    fn recognize(&mut self, width: u32, height: u32, bgra: &[u8]) -> io::Result<(u8, Vec<u8>)> {
        let mut msg = Vec::with_capacity(22 + bgra.len());
        msg.push(K_RECOGNIZE);
        msg.extend_from_slice(&width.to_le_bytes());
        msg.extend_from_slice(&height.to_le_bytes());
        msg.extend_from_slice(&(width * 4).to_le_bytes());
        msg.push(1); // insert_cjk_spaces
        msg.extend_from_slice(&(bgra.len() as u64).to_le_bytes());
        msg.extend_from_slice(bgra);
        self.send(&msg)?;
        self.reply()
    }

    /// 关闭 stdin（EOF = 要求退出），等待子进程退出；超时返回 None。
    fn close_and_wait(&mut self, timeout: Duration) -> Option<ExitStatus> {
        self.stdin.take();
        wait_exit(&mut self.child, timeout)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // 测试失败路径上也不留孤儿进程
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_exit(child: &mut Child, timeout: Duration) -> Option<ExitStatus> {
    let t0 = Instant::now();
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if t0.elapsed() > timeout {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn assets_present() -> bool {
    let root = repo_root();
    root.join("models/pp-ocrv5-mobile/ch_PP-OCRv5_rec_mobile.onnx").is_file()
        && root.join("vendor/onnxruntime/cpu/onnxruntime.dll").is_file()
}

/// 夹具 PNG → BGRA 像素。
fn fixture_bgra(name: &str) -> (u32, u32, Vec<u8>) {
    let path = repo_root().join("crates/engine/tests/fixtures").join(format!("{name}.png"));
    let img = image::open(&path).expect("打开夹具").to_rgba8();
    let (w, h) = (img.width(), img.height());
    let mut bgra = img.into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    (w, h, bgra)
}

fn text_of(payload: &[u8]) -> String {
    let v: serde_json::Value = serde_json::from_slice(payload).expect("应答应为 JSON");
    v["text"].as_str().unwrap_or("").to_owned()
}

#[test]
fn exits_cleanly_when_stdin_closes() {
    let mut w = Worker::start();
    let status = w.close_and_wait(Duration::from_secs(10)).expect("关闭管道后应在 10 秒内退出");
    assert!(status.success(), "EOF 应以退出码 0 结束：{status:?}");
}

#[test]
fn unknown_request_kind_exits_with_code_3() {
    let mut w = Worker::start();
    w.send(&[0x7F]).expect("写入未知指令");
    let status = wait_exit(&mut w.child, Duration::from_secs(10)).expect("未知指令应使子进程退出");
    assert_eq!(status.code(), Some(3));
}

#[test]
fn killed_worker_is_detected_by_the_parent() {
    let mut w = Worker::start();
    w.child.kill().expect("结束子进程");
    let _ = w.child.wait();
    let blank = vec![255u8; 8 * 8 * 4];
    assert!(w.recognize(8, 8, &blank).is_err(), "子进程已死，通信必须报错（父进程据此重启）");
}

#[test]
#[ignore = "需要真实模型与 onnxruntime.dll"]
fn load_recognize_reuse_buffer_and_exit() {
    if !assets_present() {
        eprintln!("跳过：缺少模型或 onnxruntime.dll");
        return;
    }
    let mut w = Worker::start();
    let (st, payload) = w.load().expect("预热应答");
    assert_eq!(st, ST_OK);
    assert_eq!(payload, b"{}");

    let (fw, fh, bgra) = fixture_bgra("zh_single_28");
    let (st, payload) = w.recognize(fw, fh, &bgra).expect("识别应答");
    assert_eq!(st, ST_OK, "识别应成功：{}", String::from_utf8_lossy(&payload));
    assert!(!text_of(&payload).trim().is_empty(), "夹具应识别出文字");

    // 更小的下一帧：子进程复用读缓冲，不应读到上一帧的残留
    let blank = vec![255u8; 64 * 64 * 4];
    let (st, payload) = w.recognize(64, 64, &blank).expect("小帧应答");
    assert_eq!(st, ST_OK);
    assert!(text_of(&payload).trim().is_empty(), "空白图不应识别出文字");

    // 再来一次大帧，确认缓冲复用后仍正确
    let (st, payload) = w.recognize(fw, fh, &bgra).expect("第二次识别应答");
    assert_eq!(st, ST_OK);
    assert!(!text_of(&payload).trim().is_empty());

    let status = w.close_and_wait(Duration::from_secs(15)).expect("关闭管道后应退出（无残留进程）");
    assert!(status.success(), "{status:?}");
}

#[test]
#[ignore = "需要真实模型与 onnxruntime.dll"]
fn restart_after_crash_recovers() {
    if !assets_present() {
        eprintln!("跳过：缺少模型或 onnxruntime.dll");
        return;
    }
    let mut first = Worker::start();
    assert_eq!(first.load().expect("预热").0, ST_OK);
    first.child.kill().expect("模拟崩溃");
    let _ = first.child.wait();
    let blank = vec![255u8; 32 * 32 * 4];
    assert!(first.recognize(32, 32, &blank).is_err(), "崩溃后通信应报错");

    // 父进程的恢复动作：丢弃旧管道、重新拉起一个子进程
    drop(first);
    let mut second = Worker::start();
    let (st, _) = second.recognize(32, 32, &blank).expect("重启后的子进程应能直接识别");
    assert_eq!(st, ST_OK);
    let status = second.close_and_wait(Duration::from_secs(15)).expect("应退出");
    assert!(status.success());
}
