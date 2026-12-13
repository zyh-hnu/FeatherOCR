//! 更新清单签名工具（发布者使用，不随程序分发）。
//!
//! ```text
//! cargo run -p featherocr-app --example sign_manifest -- pubkey <种子文件>
//! cargo run -p featherocr-app --example sign_manifest -- sign <种子文件> <latest.json>
//! ```
//!
//! - 种子文件：64 位十六进制（32 字节随机数），私钥种子，**不要入库、不要外传**；
//! - `pubkey`：打印对应公钥（hex），写入 `crates/app/src/update.rs` 的 `UPDATE_PUBKEY_HEX`；
//! - `sign`：对 `latest.json` 的原始字节签名，写出同目录的 `latest.json.sig`（hex）。
//!
//! 一般不直接调用，用 `tools/make-update-manifest.ps1` 一步生成清单并签名。

use std::process::ExitCode;

use ed25519_dalek::{Signer, SigningKey};

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn load_key(path: &str) -> Result<SigningKey, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("读取种子文件 {path} 失败：{e}"))?;
    let t = text.trim();
    if t.len() != 64 || !t.is_ascii() {
        return Err("种子应为 64 位十六进制（32 字节）".into());
    }
    let mut seed = [0u8; 32];
    for (i, b) in seed.iter_mut().enumerate() {
        *b = u8::from_str_radix(&t[2 * i..2 * i + 2], 16)
            .map_err(|_| "种子含非十六进制字符".to_string())?;
    }
    Ok(SigningKey::from_bytes(&seed))
}

fn run(args: &[String]) -> Result<(), String> {
    match args {
        [cmd, seed] if cmd == "pubkey" => {
            println!("{}", to_hex(load_key(seed)?.verifying_key().as_bytes()));
            Ok(())
        }
        [cmd, seed, file] if cmd == "sign" => {
            let key = load_key(seed)?;
            let data = std::fs::read(file).map_err(|e| format!("读取 {file} 失败：{e}"))?;
            let sig = key.sign(&data);
            let out = format!("{file}.sig");
            std::fs::write(&out, to_hex(&sig.to_bytes()))
                .map_err(|e| format!("写入 {out} 失败：{e}"))?;
            println!("已签名：{out}");
            Ok(())
        }
        _ => Err("用法：sign_manifest pubkey <种子文件> | sign <种子文件> <latest.json>".into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
