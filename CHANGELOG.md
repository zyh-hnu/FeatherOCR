# 更新日志

格式遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本。

## [Unreleased]

### Added
- 阶段 2 原生界面 MVP：托盘常驻、全局快捷键、单实例、全屏选区覆盖层（混合 DPI / 多显示器 / 放大镜）、后台识别、可选中复制的结果弹窗、中文字体、空闲自动卸载模型、配置持久化
- `--bench` 基准模式：冷启动到托盘就绪、常驻内存、截图到出字耗时，数据见 [docs/benchmark.md](docs/benchmark.md)
- `featherocr-capture --example select`：手动验证选区覆盖层

### Changed
- 默认全局快捷键改为 `Ctrl+Shift+F9`；被占用时自动回退 `Ctrl+Alt+F9` / `F9`
- 全局快捷键改在独立线程注册并跑消息循环，避免 `WM_HOTKEY` 投递不到
