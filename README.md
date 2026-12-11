<p align="left">
  <img src="./assets/logo.svg" alt="SignDrop Logo" width="64" height="64" />
</p>

# SignDrop

> **100% 本地离线 · 纯 Rust + GPUI 驱动的跨平台智能签名桌面小工具**

**SignDrop** 是一款专为高频单据签字确认场景（如月度薪资确认单、报销单、通知回执截图等）打造的轻量级桌面工具。无需上传任何敏感图片到第三方云端，通过 **「剪贴板粘贴 → 毫秒级离线 OCR + 表格几何智能落位 → 一键复制成品」**，将原本繁琐的改图签字流程压缩至 3 秒以内。

---

## 核心特性规划

- **100% 本地离线隐私安全**：无账号体系、无遥测、无云端上传，所有图像抠图、OCR 识别与图层合成均在本机内存完成。
- **手写签名拍照一键抠图**：内置光照场归一化与平滑抗锯齿 Alpha 抠图算法，手机拍一张白纸黑字签名即可消除阴影折痕、生成高清透明笔迹并存入本地签名库。
- **三层智能签名定位**：
  1. **离线语义锚点**：内置纯 Rust 轻量级中文 OCR 引擎，毫秒级定位「签字 / 签名 / 领款人签章 / Signature」等表头与日期栏；
  2. **表格与几何结构解析**：自动过滤浅色辅助网格、提取真实单元格边框，向下/向右锁定空白目标格并按留白比例 **Auto-Fit** 自动缩放签名；兼容下划线（`签字：____`）与纯留白文档；
  3. **模板指纹记忆**：自动记忆高频固定版式单据的个人微调偏好。
- **极速剪贴板闭环**：聊天窗口复制图片 → `Ctrl + V` 粘贴自动进格 → `Ctrl + Shift + C` 复制高清合成图 → 切回聊天窗口直接发送。
- **纯 Rust 技术栈 + 跨端架构**：基于 [GPUI](https://github.com/zed-industries/gpui) 实现 120fps 原生 GPU 加速桌面界面，核心图像与定位引擎完全独立，天然兼容 `wasm32-unknown-unknown` 以支持未来 Web 端扩展。

---

## 文档导航

本项目已完成前期技术调研与架构设计，详细设计文档位于 [`docs/`](./docs/) 目录：

1. **[系统架构设计方案 (`docs/01-architecture.md`)](./docs/01-architecture.md)**  
   Cargo Workspace 分层设计、手写签名抠图管线、三层智能定位算法、预览与导出像素一致性方案及本地存储规范。
2. **[技术选型与关键决策 (`docs/02-tech-stack.md`)](./docs/02-tech-stack.md)**  
   GPUI + `gpui-kit` 评估、纯 Rust 跨平台离线中文 OCR 选型对比、图像旋转与中文字体烧录方案、安装包体积与安全签名策略。
3. **[开发计划与里程碑路线图 (`docs/03-development-plan.md`)](./docs/03-development-plan.md)**  
   从 M0 原型验证到 M5 跨平台安装包发布（及 M6 远期 Web/WASM 扩展）的阶段拆分、交付物、验收标准与风险预案。

---

## 计划目录结构

```text
signdrop/
├── Cargo.toml                  # Cargo Workspace 根配置
├── justfile                    # 本地开发、测试、WASM 检查与打包命令编排
├── docs/                       # 架构方案、技术选型与开发计划文档
│   ├── 01-architecture.md
│   ├── 02-tech-stack.md
│   └── 03-development-plan.md
├── assets/                     # 图标、内置轻量开源中文字体子集、OCR 量化模型权重
└── crates/
    ├── signdrop-core/          # 纯 Rust 核心层（抠图、几何解析、定位决策、合成导出，兼容 WASM）
    ├── signdrop-ocr/           # 跨平台离线 OCR 引擎实现（实现 core::OcrEngine Trait）
    ├── signdrop-platform/      # 平台能力抽象（剪贴板位图读写、文件对话框、原子文件持久化）
    └── signdrop-desktop/       # GPUI + gpui-kit 桌面客户端与安装包构建配置
```

---

## 本地构建与开发命令（`just`）

项目使用 [`just`](https://github.com/casey/just) 统一管理本地构建流水线（详见 [`justfile`](./justfile)）：

```powershell
just                # 查看所有可用命令清单
just run            # 启动 GPUI 桌面端 (Debug)
just run-release    # 启动 GPUI 桌面端 (Release 高性能模式)
just test           # 运行全量单元测试
just check-wasm     # 验证 signdrop-core 的 WebAssembly 跨端兼容性
just ci             # 一键执行本地格式、Clippy、单测与 WASM 门禁
just package        # 构建可安装桌面分发包
```

---

## License

Apache-2.0
