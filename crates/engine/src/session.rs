//! ONNX Runtime 运行时初始化与会话管理。
//!
//! 设计要点：
//! - `ort` 以 `load-dynamic` 方式在运行时加载 `onnxruntime.dll`，进程内只能加载一次；
//!   之后再次创建环境（例如空闲卸载模型后重新加载）走 `ort::init()`，复用已加载的库。
//! - 执行提供者（CPU / DirectML）在"会话"级别注册，而不是环境级别，避免重复注册。
//! - 所有内存相关开关集中在 [`SessionTuning`]，供基准测试逐项对比。

use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow};
use ort::environment::Environment;
use ort::ep::{DirectML, ExecutionProviderDispatch};
use ort::session::{Session, builder::GraphOptimizationLevel};
/// 进程级 ORT 环境。`ort` 的环境全进程只能创建一次（建过之后再 `build()` 一律报错，
/// 即使旧环境已销毁），所以这里保存一份，之后的 `Runtime::init` 直接克隆（内部是 `Arc`）。
/// 环境本来就常驻，不增加内存；`Engine` 因此可以安全地反复重建。
static ENV: Mutex<Option<Environment>> = Mutex::new(None);

/// 推理设备。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Provider {
    /// 纯 CPU。兼容性最好，启动最快。
    #[default]
    Cpu,
    /// DirectML：走 DirectX 12 显卡。需要 DirectML 版的 onnxruntime.dll。
    DirectMl,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Cpu => "cpu",
            Provider::DirectMl => "directml",
        }
    }
}

/// 图优化级别。越高推理越快，但创建会话越慢。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OptLevel {
    Disable,
    Basic,
    #[default]
    Extended,
    All,
}

/// 会话级调优参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionTuning {
    /// 算子内部并行线程数。0 = 使用 ORT 默认值（物理核心数）。
    pub intra_threads: usize,
    /// 内存模式：固定输入形状时复用分配，省分配开销、略增常驻内存。
    pub memory_pattern: bool,
    /// 使用环境分配器而非会话内存池：常驻内存更低，分配更频繁。
    pub env_allocators: bool,
    /// 图优化级别。
    pub opt_level: OptLevel,
}

impl Default for SessionTuning {
    fn default() -> Self {
        Self {
            intra_threads: 0,
            memory_pattern: false,
            env_allocators: true,
            opt_level: OptLevel::Extended,
        }
    }
}

/// 已初始化的 ONNX Runtime 环境。可重复用于创建多个会话。
pub struct Runtime {
    env: Environment,
    /// 当前使用的执行提供者。
    pub provider: Provider,
    /// 创建会话时使用的调优参数。
    pub tuning: SessionTuning,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("provider", &self.provider)
            .field("tuning", &self.tuning)
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// 初始化运行时。
    ///
    /// - `dll`：`onnxruntime.dll` 的路径。首次初始化时必须提供（或已设置环境变量 `ORT_DYLIB_PATH`）；
    ///   之后同进程内再调用本函数可以传 `None`。
    /// - DirectML 提供者要求 dll 是带 DirectML 支持的版本，否则在加载模型时报错。
    pub fn init(provider: Provider, dll: Option<&Path>, tuning: SessionTuning) -> Result<Self> {
        let mut slot = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let env = match slot.as_ref() {
            Some(env) => env.clone(),
            None => {
                let result = match dll {
                    Some(path) => {
                        anyhow::ensure!(
                            path.is_file(),
                            "找不到 onnxruntime.dll：{}",
                            path.display()
                        );
                        ort::init_from(path)
                            .map_err(|e| anyhow!("加载 onnxruntime.dll 失败：{e}"))?
                            .build()
                    }
                    None => ort::init().build(),
                };
                let env = result.map_err(|e| anyhow!("初始化 ONNX Runtime 失败：{e}"))?;
                *slot = Some(env.clone());
                env
            }
        };
        drop(slot);

        tracing::debug!(provider = provider.as_str(), "ONNX Runtime 环境已就绪");
        Ok(Self { env, provider, tuning })
    }

    /// 加载一个模型文件，创建推理会话。
    pub fn load_model(&self, path: &Path) -> Result<Session> {
        anyhow::ensure!(path.is_file(), "模型文件不存在：{}", path.display());
        let t = self.tuning;
        let eps: Vec<ExecutionProviderDispatch> = match self.provider {
            Provider::Cpu => Vec::new(),
            Provider::DirectMl => vec![DirectML::default().build()],
        };
        let opt = match t.opt_level {
            OptLevel::Disable => GraphOptimizationLevel::Disable,
            OptLevel::Basic => GraphOptimizationLevel::Level1,
            OptLevel::Extended => GraphOptimizationLevel::Level2,
            OptLevel::All => GraphOptimizationLevel::Level3,
        };
        let map_err =
            |e: ort::Error<ort::session::builder::SessionBuilder>| anyhow!("创建会话失败：{e}");
        let mut builder = Session::builder(&self.env).map_err(|e| anyhow!("创建会话失败：{e}"))?;
        builder = builder.with_execution_providers(eps).map_err(map_err)?;
        if t.intra_threads > 0 {
            builder = builder.with_intra_threads(t.intra_threads).map_err(map_err)?;
        }
        builder = builder
            .with_optimization_level(opt)
            .map_err(map_err)?
            .with_memory_pattern(t.memory_pattern)
            .map_err(map_err)?;
        if t.env_allocators {
            builder = builder.with_env_allocators().map_err(map_err)?;
        }
        let session = builder
            .commit_from_file(path)
            .with_context(|| format!("加载模型失败：{}", path.display()))?;
        Ok(session)
    }
}
