# 代码质量监控

> 一句话：**本地 `tools/quality.ps1` 一条命令跑全部门禁，CI 按 job 分工兜底，
> unsafe 与依赖供应链有专门的强制约束。**
> 机制设计参考了 tokio / rustls / rust-analyzer / ripgrep 等项目的 CI（2026-12 调研）。

## 1. 总览：谁能抓住什么问题

| 门禁 | 抓什么问题 | 本地 | CI |
|---|---|---|---|
| rustfmt | 风格漂移、无意义的 diff 噪音 | `cargo fmt --all` | job `fmt` |
| clippy `-D warnings` | 明显的坏味道、低效写法、错误倾向的 API 用法 | quality.ps1 ② | job `clippy` |
| 单元 + 集成测试 | 算法回归（几何/解码/排版） | quality.ps1 ② | job `test` |
| 模型测试（`#[ignore]`） | 识别准确率回归（合成夹具） | quality.ps1（本机有模型时） | job `model-tests`（自动下载模型+ORT dll，缓存模型） |
| 真实截图测试（`model_real_screenshots`） | 真实屏幕内容的识别回归 | 同上；无数据集自动跳过 | CI 中无数据集自动跳过（数据隐私不入库） |
| unsafe 白名单 | unsafe 悄悄扩散到白名单之外 | quality.ps1 ① | job `unsafe` |
| 文档构建 `-D warnings` | 坏掉的 intra-doc 链接、烂文档 | quality.ps1 ③ | job `docs` |
| cargo-deny | 依赖漏洞（RustSec）、许可证不合规、通配符/来源异常 | quality.ps1 ④ | job `deny` + 每日 `audit.yml` |
| MSRV（1.95） | 误用了新版本才有的语言/库特性 | 手动 `cargo +1.95.0 check` | job `msrv` |
| typos / machete | 英文拼写错误；Cargo.toml 里没用的依赖 | — | job `typos` / `machete` |

本地一条命令跑前六项：

```powershell
powershell -File tools/quality.ps1          # 全部（含模型测试）
powershell -File tools/quality.ps1 -Fast     # 跳过模型测试
```

## 2. unsafe 架构约束（本项目特有）

文档与代码的长期约定是"unsafe 集中、个个有 SAFETY 注释"。落地形态：

1. 每个 crate 根 `#![deny(unsafe_code)]`（engine / capture 的 lib.rs，app / bench 的 main.rs）；
2. 个别确实要碰 Win32 的模块用 `#![allow(unsafe_code)]` 显式豁免；
3. **豁免清单是受检视的白名单**，写死在 [tools/check-unsafe.ps1](../tools/check-unsafe.ps1)：
   - 新文件想用 unsafe → 必须改白名单 → 这就是一次显式决策，绕不过去；
   - 白名单文件必须带 `SAFETY` 注释，否则检查失败；
   - engine 全 crate 至今零 unsafe，请保持。

本地与 CI 都跑这个脚本（CI 上它是秒级的独立 job，不过就不必等编译）。

## 3. 依赖供应链（cargo-deny）

为什么选 cargo-deny 而不是 cargo-audit：一个工具覆盖四类检查
（advisories / licenses / bans / sources），tokio、rustls 的 CI 都用它，cargo-audit 反而没有
任何一个顶级项目在 CI 里用（cargo-audit 的价值在 `cargo audit fix`，属于临时修复工具）。

- 配置：根目录 [deny.toml](../deny.toml)（许可证白名单逐项注明出处）；
- 主流水线每次 PR 都查；
- **每日定时**再查一次（[audit.yml](../.github/workflows/audit.yml)）：
  代码没变、新漏洞披露了也能被抓住；
- 本地：`cargo deny check`（`cargo install cargo-deny --locked` 装一次）。
  本机到 github.com 不通导致 RustSec 数据库拉取失败时，quality.ps1 会降级：
  黄字提示后跳过漏洞检查（licenses/bans/sources 照常拦），CI 兜底漏洞检查。

发行包里除了 Rust 依赖还带着 ONNX Runtime dll 与 PP-OCR 模型（Apache-2.0），
许可证合规不靠记忆靠机器——LICENSE 末尾的分发声明与 deny.toml 的白名单互为印证。

## 4. 本地 → 提交 → 推送的分工

```
写代码    cargo fmt --all                        （随手跑）
推送前    .git/hooks/pre-push                    （快检查：fmt + unsafe + clippy，可选安装）
提 PR 前  powershell -File tools/quality.ps1     （完整门禁）
合并后    CI 全部 job + 每日 audit               （兜底）
```

- 安装 pre-push 钩子（可选）：`powershell -File tools/install-hooks.ps1`；
  WIP 阶段强行推送用 `git push --no-verify`。
- GitHub 分支保护建议：把 `ci-ok` 设为唯一的 required status check
  （它收口全部 job 的结果，Settings → Branches → Require status checks）。

## 5. 明确不做的，以及为什么

参考顶级项目的做法，这些**暂时不做**（避免为机制而机制）：

| 不做 | 原因 | 什么时候再考虑 |
|---|---|---|
| 覆盖率门槛（cargo-llvm-cov） | 与 testing.md 的哲学一致：不追求覆盖率数字，追求"改坏了能被发现"；449 个依赖的 GUI 应用做插桩成本高 | 单元测试规模再翻几倍后，可选加 `cargo llvm-cov` 观察趋势（不设门槛） |
| miri | unsafe 集中在 Win32 FFI，miri 无法解释 C 侧；engine 虽纯 Rust 但零 unsafe，收益低 | 若将来在纯 Rust 里写并发原语/自实现容器 |
| cargo-hack 特性组合 | workspace 没有声明任何 feature（设备切换是运行时配置，不是编译期 feature），无组合可查 | 引入第一个可选 feature 时 |
| cargo-semver-checks | 不发 crates.io，无 API 稳定性承诺对象 | 若把 engine 拆出去发布 |
| loom / fuzz | 不自研并发原语；解析输入是像素而非不可信数据流 | 若引入不可信输入解析器 |
| clippy 版本固定 | 单人开发，clippy 新 lint 突袭的影响面小 | 多人协作、主干频繁被新 lint 打红时 |

## 6. 依赖维护的日常

- **升级依赖**：改根 `Cargo.toml` 的 `[workspace.dependencies]` → `cargo update -p <crate>`
  → 跑 `tools/quality.ps1`；deny 与 audit 会把已知有漏洞的版本挡下来。
- **豁免 advisory**：deny.toml 的 `[advisories].ignore` 必须带 `reason` 与 `expiry`，
  过期自动恢复拦截，防止"临时豁免"变永久。
- **升级 MSRV**：改根 `Cargo.toml` 的 `rust-version` → 同步 `.github/workflows/ci.yml`
  msrv job 里的 `dtolnay/rust-toolchain@<版本>`（文件里有注释提醒）→ `rustup install` 对应版本本地验证。
