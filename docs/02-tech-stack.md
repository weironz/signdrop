# SignDrop 技术选型与关键决策评估

## 1. 核心技术栈总览

本项目坚持 **100% 纯 Rust 技术栈**（无 Electron / Node.js、无 Python 运行时、尽量规避重型外部 C++ 动态库），兼顾原生桌面极致体验与远期 WebAssembly 跨端复用能力。

| 模块领域 | 选定方案 / Crate | 备选 / 补充方案 | 选型理由 |
| :--- | :--- | :--- | :--- |
| **Rust 工具链** | **Rust Stable (Edition 2024 / 1.98+)** | — | GPUI 紧跟最新 Stable Rust，支持高性能异步与 SIMD 优化。 |
| **桌面 GUI 框架** | **[`gpui`](https://github.com/zed-industries/gpui)** | — | Zed 独立开源的 Apache-2.0 GPU 加速 UI 框架，DirectX / Metal / Vulkan 原生渲染，启动毫秒级、120fps 交互。 |
| **桌面 UI 组件库** | **[`gpui-kit` / `gpui-component`](https://github.com/longbridge/gpui-component)** | 自绘自定义 `Element` | 提供成熟的 Slider、Switch、Input、Button、Modal、Toast、Popover 与主题系统，大幅缩短右侧控制面板开发周期。 |
| **图像处理与几何计算** | **`image` + `imageproc`** | `tiny-skia`（矢量辅助线/绘制） | 100% 纯 Rust，无 OpenCV 依赖，完美覆盖双三次缩放、连通域分析、形态学滤波与仿射旋转，原生支持 `wasm32`。 |
| **跨平台离线 OCR** | **`rusto-rs`（PP-OCRv6 Tiny）** | `pure-onnx-ocr` (`tract`) / `ocr-rs` (MNN) | 纯 Rust 推理引擎 + SIMD 加速，支持中英文检测与识别，模型仅 ~3–6 MB，无需外部 `onnxruntime.dll`，且支持 WASM。 |
| **字体加载与文字烧录** | **`cosmic-text`（或 `ab_glyph`）+ 内置轻量开源中文字体子集** | `fontdb` 读取系统字体 | 导出高清 PNG 时在纯 Rust 内存缓冲区完成抗锯齿中英文日期/备注排版渲染，保证跨平台视觉统一。 |
| **剪贴板交互** | **`arboard`**（搭配 GPUI `ClipboardItem`） | `web-sys` (远期 Web) | Rust 桌面端跨平台位图读写最稳健的方案，完美支持 Windows `CF_DIB`/PNG 与微信/钉钉/飞书双向图像粘贴。 |
| **文件弹窗与系统路径** | **`rfd` + `directories`** | GPUI 内置平台文件接口 | 调用操作系统原生打开/保存文件对话框，规范读写用户本地 `AppData` 配置目录。 |
| **序列化与错误处理** | **`serde` + `serde_json` + `thiserror` + `anyhow`** | — | Rust 生态标准配置与错误链路方案。 |
| **时间与唯一标识** | **`time` (或 `chrono`) + `uuid`** | — | 自动生成当天本地日期字符串（如 `2026-12-11`）及签名库条目 ID。 |
| **本地持久化存储** | **原子写 `serde_json` + 原生 `.png` 文件** | `directories`（标准路径）+ 便携模式目录 | 零数据库依赖、增量体积 `0 KB`、人类可读好备份，Web 端可 1:1 映射 `localStorage` + `IndexedDB`。 |
| **本地构建任务编排** | **[`just`](https://github.com/casey/just) (`justfile`)** | GitHub Actions（云端 CI/Release） | 跨平台统一管理 `run` / `test` / `lint` / `check-wasm` / `package`，语法极简无脚本泥潭。 |
| **桌面安装包打包** | **`cargo-packager`**（或 WiX / NSIS） | `winres` / `embed-resource`（嵌入图标与 Manifest） | 生成标准 Windows `.exe`/`.msi` 安装程序、macOS `.dmg` 与 Linux `.deb`/`.AppImage`。 |

---

## 2. 关键架构决策记录（ADR）

### ADR-01：桌面 UI 框架为什么选择 `GPUI + gpui-kit`？

#### 横向对比
| 维度 | **GPUI + `gpui-kit`（选定）** | `egui` (`eframe`) | `Tauri 2` (Rust + WebView2) | `Iced` |
| :--- | :--- | :--- | :--- | :--- |
| **技术栈纯粹度** | 100% 纯 Rust | 100% 纯 Rust | Rust 后端 + TS/HTML 前端 | 100% 纯 Rust |
| **现代消费级外观** | ★★★★★（现代精致） | ★★★☆☆（偏调试器/引擎风） | ★★★★★（CSS 生态） | ★★★★☆ |
| **渲染性能与内存** | 极高（GPU 直绘，低内存） | 极高 | 依赖系统 WebView2 进程，内存较高 | 高 |
| **Web / WASM 潜力** | 支持 `wasm32`（快速演进中） | 极其成熟 | 前端代码天然同源 | 支持但生态较弱 |

#### 决策结论
SignDrop 的界面复杂度适中（单主窗口：`Header + 交互画布 Stage + 右侧参数面板 + 抠图向导弹窗`），非常适合作为纯 Rust + GPUI 的标杆桌面小工具；引入 `gpui-kit` 可免去重造表单基础控件的成本，把精力集中在核心的**画布交互体验**与**智能定位算法**上。

---

### ADR-02：离线中文 OCR 为什么选择「内置纯 Rust PP-OCR Tiny」而非绑定系统 OCR？

#### 对比分析
1. **方案 A：操作系统内置 OCR（Windows `Windows.Media.Ocr` / macOS `Vision`）**
   - *优点*：0 MB 模型体积，识别耗时极短（实测 ~60–130 ms）。
   - *缺点*：强依赖用户系统已安装简体中文 OCR 语言包（英文版/精简版 Windows 会直接失效）；Linux 与 Web 端无对应 API；中文小字识别率一般。
2. **方案 B：ONNX Runtime 绑定（`paddle-ocr-rs` / `oar-ocr` + `ort`）**
   - *优点*：模型生态丰富。
   - *缺点*：必须携带或动态链接 `onnxruntime.dll/.so/.dylib`（增量 25–40 MB），跨平台静态打包与未来 WASM 移植受阻。
3. **方案 C（选定）：纯 Rust 推理引擎 + 内置 PP-OCR Tiny 模型（首选 `rusto-rs`，备选 `pure-onnx-ocr`）**
   - *优点*：
     - **100% 纯 Rust 编译**：无 C++ 动态库与 OpenCV 依赖，`cargo build --release` 一键出单文件二进制；
     - **跨全平台一致**：Windows / macOS / Linux / Web(WASM) 共享同一份模型与代码，彻底摆脱系统语言包限制；
     - **轻量且高精度**：PP-OCRv6 Tiny 量化权重仅 `~3–6 MB`，对中文表格表头、混合英文数字识别准确率极高；
     - **坚守隐私承诺**：模型随安装包离线内置，运行时无需首次联网下载模型。
   - *架构弹性*：核心层通过 `OcrEngine` Trait 解耦。在 Phase 2 落地时将以真实工资单样本对 `rusto-rs` 与 `pure-onnx-ocr` 进行编译速度、包体和推理耗时基准测试（Benchmark），择优锁定默认后端。

---

### ADR-03：中文字体显示、IME 输入与图片烧录方案

1. **界面 UI 字体与中文 IME**：
   - 桌面端默认回退系统 UI 中文字体（Windows `Microsoft YaHei UI`、macOS `PingFang SC`、Linux `Noto Sans CJK`）。
   - 备注输入框直接复用 `gpui-kit` 的 `Input` 组件以获得完整的 Win32 / macOS IME 候选窗定位与剪贴板快捷键支持，并在 Windows 中文输入法（微软拼音/搜狗/微信输入法）下做专项兼容性回归。
2. **合成导出文字烧录**：
   - 导出 PNG 时在 `signdrop-core` 内使用 `cosmic-text`（或 `ab_glyph`）直接向 `RgbaImage` 渲染文字。
   - 为避免在无本机字体环境（如未来 WASM 端或精简 Linux）出现方块字，内置一份精选轻量化开源商用免费字体子集（涵盖 ASCII 数字、常用标点及高频签字备注汉字，体积控制在 `~1–2 MB` 以内），桌面端亦可按需读取本机系统字体。

---

### ADR-04：安装包体积优化与 Windows 安全误报应对

#### 1. Release 编译优化配置
在根 `Cargo.toml` 中启用针对桌面分发的体积与性能优化配置：

```toml
[profile.release]
opt-level = "s"       # 兼顾 SIMD 图像处理速度与二进制体积
lto = "thin"          # 发布安装包时可切为 fat LTO 进一步缩减体积
codegen-units = 1
panic = "abort"
strip = true          # 自动剥离调试符号
```

配合 `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` 隐藏控制台黑框。预计最终安装体量：
- GPUI + 应用二进制：`~12–16 MB`
- 内置 PP-OCR Tiny 量化模型 + 轻量字体资源：`~5–8 MB`
- **安装包总大小预估**：**`~18–24 MB`**（远小于 Electron 类工具的 150 MB+）。

#### 2. Windows SmartScreen / Defender 启发式误报应对
无商业 Authenticode 签名的独立 Rust `.exe` 在 Windows 上容易触发 SmartScreen 提示或 `Wacatac.B!ml` 机器学习误报，采取以下工程措施降低误报率：
1. **完整 PE 版本资源信息**：通过 `winres` 在编译期写入完整的 `FileDescription`、`ProductName`、`CompanyName`、`FileVersion`、`LegalCopyright`、高分辨率 `.ico` 图标及标准 UAC `asInvoker` Manifest（不申请多余管理员权限）。
2. **绝不触碰敏感系统位置**：不写注册表 `Run` 键、不注入外壳进程、不做后台静默自替换可执行文件更新。
3. **可验证构建与开源代码签名规划**：通过 GitHub Actions 官方 Runner 透明构建 Release 产物并附带 `SHA256SUMS.txt`；项目公开稳定后可申请 [SignPath Foundation](https://signpath.org/) 免费开源代码签名证书。

---

### ADR-05：远期 Web 端技术路线决策策略

虽然 GPUI 已支持 `wasm32-unknown-unknown`（`gpui_web`），但单 `<canvas>` WebGPU/WebGL 渲染在浏览器端仍面临首屏包体较大、无原生 DOM 导致移动端与浏览器中文 IME 体验受限的问题。因此采取 **「内核先行锁定，外壳延后拍板」** 策略：
- **现在必须做到的硬约束**：`signdrop-core` 与 `signdrop-ocr` 严禁引入任何仅限桌面的系统库（如 `std::fs`、`arboard`、`windows`），并在 CI 中加入 `cargo check --target wasm32-unknown-unknown -p signdrop-core` 持续守护 WASM 兼容性。
- **未来启动 Web 端时的二选一**：
  - **路线 A（纯 GPUI-WASM）**：若仅面向桌面现代浏览器且 `gpui_web` 届时成熟，直接复用 `signdrop-desktop` 视图代码并补齐 `signdrop-platform` 的 `web-sys` 适配器；
  - **路线 B（WASM Core + 轻量 DOM 外壳，更稳妥）**：将 `signdrop-core` + `signdrop-ocr` 编译为独立 WASM 包，外层搭配轻量级原生 HTML/TS 或纯 Rust DOM 框架（如 Leptos / Dioxus），兼顾秒开体验、手机浏览器触控与原生中文输入框。

---

### ADR-06：数据持久化为什么选择「原子文件存储（JSON + PNG）」而非 SQLite / RustFS / 嵌入式 KV？

#### 候选方案对比
| 方案 | 二进制体积增量 | 纯 Rust & WASM 友好度 | 架构匹配度评估 |
| :--- | :--- | :---: | :--- |
| **原子写 JSON + 独立 PNG 文件（选定）** | **`0 KB`**（复用已有 `serde_json` + `image`） | ★★★★★ | **完美契合**。总元数据 `< 30 KB` + 几张透明签名 PNG，启动毫秒级全载入内存；`tmp + sync_all + rename` 即可保证原子防损坏；用户可直接打开文件夹备份签名图。 |
| **SQLite（`rusqlite` bundled / `sqlx`）** | `+1.0 ~ 1.8 MB`（需编译近十万行 `sqlite3.c`） | ★★☆☆☆（含 C 依赖，WASM 适配重） | **过重（杀鸡用牛刀）**。应用无多表关联查询与高并发写事务需求，把签名 PNG 塞入 BLOB 反而降低可移植性与透明度。 |
| **纯 Rust 嵌入式 KV（`redb` / `sled`）** | `+300 ~ 800 KB` | ★★★☆☆（依赖文件系统页/mmap，Web 端难直通） | **不必要**。B+Tree 单文件黑盒格式对 `< 50` 条配置记录无性能收益，且增加损坏排障与跨端映射成本。 |
| **RustFS（分布式 S3 对象存储）** | 极重（服务端集群级架构） | ★☆☆☆☆ | **场景不匹配**。RustFS 是对标 MinIO 的服务端分布式对象存储系统，完全不适用于单机轻量桌面客户端。 |

#### 决策结论
保持极致轻量，**不引入任何数据库引擎**。采用「系统 `AppData`（或同级便携目录）+ 原子写 JSON + 独立 `.png` 签名文件」，并通过 `StorageProvider` Trait 隔离读写接口，桌面与未来 Web 端（`localStorage` + `IndexedDB`）均可零包袱落地；同时坚持**单据底图不落盘**的隐私最小化原则。

