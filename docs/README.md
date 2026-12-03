# 文档索引

| 文档 | 内容 | 何时看 |
|---|---|---|
| [dev-setup.md](dev-setup.md) | 工具链下载链接、安装步骤、环境检查 | 第一次搭环境 |
| [testing.md](testing.md) | 测试分层、怎么写单元/模型测试、提交前三道门 | 写任何测试前后 |
| [quality.md](quality.md) | 质量门禁总览、unsafe 白名单、依赖供应链审计、分工 | 配 CI / 动依赖 / 动 unsafe 前 |
| [uninstall.md](uninstall.md) | 开发完成后的卸载步骤（Rust / VS / 模型 / 项目） | 开发结束，清理机器 |
| [progress.md](progress.md) | 各阶段状态、已做的决定、待办 | 每次开工前 |
| [roadmap.md](roadmap.md) | 分阶段目标与验收标准 | 规划、确认范围 |
| [architecture.md](architecture.md) | 模块划分、数据流、设计约束 | 写代码前 |
| [benchmark.md](benchmark.md) | 基准测试方法与结果记录表 | 阶段 0，以及每次性能优化 |
| [decisions/](decisions/) | 决策记录（ADR）：为什么这么选 | 做重要技术决定时 |
| [research/](research/) | 调研笔记：Umi-OCR 源码分析、模型资料 | 需要查依据时 |

约定：
- 文档用中文写，代码注释中英文皆可
- 做完一个阶段就更新 `progress.md`；做了有长期影响的技术决定就补一篇 ADR
