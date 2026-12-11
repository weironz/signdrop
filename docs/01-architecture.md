# SignDrop 系统架构设计方案

## 1. 设计背景与架构目标

在日常办公中，财务确认单、考勤核对表、回执截图等单据通常通过即时通讯工具（微信、钉钉、飞书、邮件）以截图形式流转。传统做法存在两大痛点：
1. **隐私风险与工具笨重**：在线签名/抠图网站存在薪资与个人手写笔迹泄露风险；大型办公套件（Photoshop / Acrobat / WPS）启动重、步骤多；纯静态本地 HTML（`file://`）又受限于浏览器安全沙箱（写剪贴板受阻、无法持久化签名库、难以内嵌离线 OCR）。
2. **重复手工对齐**：即便已有透明底签名 PNG，每次遇到不同尺寸表格仍需手动拖拽对齐、反复缩放以避免压线。

**SignDrop** 的核心架构目标：
- **100% 离线零网络依赖**：所有模型权重与字体资源随包内置，运行期零外部请求。
- **计算内核与 UI / OS 彻底解耦**：核心图像处理与智能定位层保持 `100% Pure Rust` 且无平台系统调用，既服务当前 **GPUI 桌面端**，又可零返工编译至 `wasm32-unknown-unknown` 支撑未来 **Web 端**。
- **毫秒级响应与所见即所得**：单张截图从粘贴到智能落位总耗时控制在 `< 150 ms`；画布交互帧率达 `60–120 FPS`；屏幕预览与最终导出 PNG 保持像素级一致。

---

## 2. Workspace 总体分层架构

项目采用 Rust Cargo Workspace 多 Crate 分层架构，严格单向依赖：

```mermaid
flowchart TD
    subgraph Client["客户端表现层 (Clients)"]
        Desktop["signdrop-desktop<br/>(GPUI + gpui-kit 原生桌面端)"]
        WebFuture["signdrop-web (远期规划)<br/>(GPUI-WASM 或 WASM Core + DOM 壳)"]
    end

    subgraph Adapters["跨平台基础设施与适配层 (Adapters)"]
        OCR["signdrop-ocr<br/>(纯 Rust PP-OCR Tiny 离线推理)"]
        Platform["signdrop-platform<br/>(剪贴板 / 文件弹窗 / 本地签名库存储)"]
    end

    subgraph Core["纯 Rust 领域核心层 (100% Pure Rust · WASM Ready)"]
        Extractor["signature_extractor<br/>光照归一化 · 平滑 Alpha 抠图 · 去噪"]
        Locator["smart_locator<br/>语义打分 · 表格线检测 · Auto-Fit · 模板记忆"]
        Compositor["compositor<br/>着墨与旋转缓存 · 中文日期烧录 · 高清 PNG 合成"]
        Model["document_state<br/>归一化坐标模型 · Hit-Test · 撤销栈"]
    end

    Desktop --> Platform
    Desktop --> OCR
    Desktop --> Core

    WebFuture -.-> Platform
    WebFuture -.-> OCR
    WebFuture -.-> Core

    OCR --> Core
    Platform --> Core
```

### 各 Crate 职责边界

| Crate 名称 | 平台依赖 | WASM 兼容 | 核心职责 |
| :--- | :--- | :---: | :--- |
| **`signdrop-core`** | 无（纯内存计算） | ✅ | 签名拍照自动抠图增强、表格/下划线像素几何检测、智能定位决策、多墨水色与旋转合成、中文日期文字栅格化、交互坐标与命中检测模型。 |
| **`signdrop-ocr`** | 无 C++ 依赖（纯 Rust 推理） | ✅ | 实现 `signdrop-core::OcrEngine` Trait；默认封装内置 PP-OCR Tiny 量化模型完成离线中英文检测与识别；预留可选系统原生 OCR Feature。 |
| **`signdrop-platform`** | 按 Target 条件编译 | ✅（分端实现） | 统一抽象系统剪贴板位图读写（`arboard` / Web Clipboard）、原生文件选择与保存对话框（`rfd`）、本地数据目录持久化（`directories`）。 |
| **`signdrop-desktop`** | Win / macOS / Linux | ❌ | 基于 `gpui` 与 `gpui-kit` 构建桌面主窗口、自定义交互画布 `Element`、签名导入向导、全局快捷键与安装包资源配置。 |

---

## 3. 核心引擎详细设计（`signdrop-core`）

### 3.1 手写签名提取与增强管线（`signature_extractor`）

将用户随手拍摄的「白纸手写签名照片」转化为边缘平滑、笔锋完整、无阴影杂点的高清透明底 PNG：

```mermaid
flowchart LR
    A["原始照片输入<br/>(JPG / PNG)"] --> B["ROI 裁剪与 2x 超采样<br/>(Catmull-Rom / Bicubic)"]
    B --> C["局部背景光照场估计<br/>(局部最大滤波 + 盒式均值平滑)"]
    C --> D["光照除法归一化<br/>(消除纸面阴影与明暗渐变)"]
    D --> E["分位数黑/白点标定<br/>+ 平滑 Hermite Alpha 映射"]
    E --> F["8-邻域连通域滤波<br/>(剔除孤立纸纹噪点)"]
    F --> G["紧致包围盒裁切<br/>输出标准透明笔迹蒙版"]
```

- **为什么拒绝硬阈值二值化**：二值化会造成汉字连笔与收尾细锋断裂并产生明显锯齿。通过 `norm = lum / bg_lum` 消除光照不均后，采用 `smoothstep(black_point, white_point, norm)` 映射连续 Alpha 通道，可在彻底去除灰底的同时完美保留真实墨迹边缘过渡。
- **标准化存储**：提取后的基准签名保存为纯 Alpha 密度蒙版（搭配默认深墨色 `#121418`），后续在编辑器内切换「签字笔深黑 / 纯碳素黑 / 蓝黑钢笔 / 圆珠笔蓝」时仅需重映射 RGB，无损画质。

---

### 3.2 三层智能定位引擎（`smart_locator`）

针对结构化表格截图（如 Excel / ERP 导出的确认单）与半结构化文档（Word / PDF 通知单），采用 **「L1 语义锚点 + L2 像素几何解析 + L3 模板记忆」** 三级流水线：

```mermaid
flowchart TD
    Img["输入单据图像 (RgbaImage)"] --> FP["L3: 计算轻量版式特征指纹"]
    Img --> RunOCR["L1: OcrEngine::recognize()<br/>提取全图 TextBox 列表"]
    Img --> Grid["L2: 深色表格线提取 & 单元格拓扑重建"]

    FP --> MatchT{"命中历史模板记忆?"}
    RunOCR --> MatchT
    MatchT -- "是 (同公司/同表头结构)" --> ApplyT["结合当前表格实际格子坐标<br/>复现用户历史微调比例与日期偏移"]

    MatchT -- "否 (首次见到的单据)" --> Score["L1: 签名关键词语义评分"]
    Score --> HasAnchor{"找到签字锚点?"}

    HasAnchor -- "是" --> CellMatch["L2-A: 表格单元格匹配"]
    Grid --> CellMatch
    CellMatch --> FoundCell{"正下方或正右侧<br/>存在空白单元格?"}

    FoundCell -- "是" --> AutoFit["目标格居中 + Auto-Fit 等比缩放<br/>(占格子宽高 75%~78% 留白)"]
    FoundCell -- "否 (非表格文档)" --> LineProbe["L2-B: 探测右侧下划线或连续留白区<br/>贴合基线落位"]

    HasAnchor -- "否 (无明确签字词)" --> Fallback["回退至上次默认比例或右下安全留白区"]

    ApplyT --> DateLoc["日期栏定位: 优先匹配'日期/Date'锚点,<br/>否则置于表格底部外侧无文字留白区"]
    AutoFit --> DateLoc
    LineProbe --> DateLoc
    Fallback --> DateLoc
```

#### 关键算法细节
1. **L1 语义评分与消歧**：
   - **正向高权重词**：`领款人签章`、`员工签名`、`确认人签字`、`收款人签字`、`签字`、`签名`、`签章`、`Signature`、`Sign Here`。
   - **负向降权/排除词**：`核准`、`审批`、`复核`、`制表`、`财务`、`经办`（避免当单据底部同时存在 `核准：`、`制表：` 与表内 `签字` 时误落位到审批人栏）。
   - **多行花名册交叉定位**：若配置了当前用户名（如 `张三`），同时检索姓名所在数据行的 Y 轴区间，优先选取「签字列 X 区间 × 姓名行 Y 区间」交叉的目标单元格。
   - **多候选支持**：按最终得分输出 `Vec<CandidateSlot>`，主界面默认吸附最高分候选位，用户按 `Tab` 键可在多个候选格间循环切换。
2. **L2 表格几何检测（耗时 `< 5 ms`）**：
   - **过滤浅灰网格线**：Excel 截图常带有 `#D4D4D4` ~ `#E5E5E5` 浅灰默认网格线，而真实打印表框为深色（亮度 `< 128` 且高对比度）。通过自适应深色掩码 + 水平/垂直形态学长线段提取，精准区分「表内边框」与「表外背景网格」。
   - **空白度校验**：候选目标格内缩 `4px` 后统计非背景深色像素占比，要求 `< 1.0%`，确保不会覆盖已有金额或文字。
   - **Auto-Fit 自适应尺寸**：根据目标格宽高 `(cell_w, cell_h)` 与签名宽高比 `aspect`，自动反推 `sig_scale_pct`：
     $$\text{target\_w} = \min\left(\text{cell\_w} \times 0.78,\; \text{cell\_h} \times 0.78 \times \frac{1}{\text{aspect}}\right)$$
     无论窄格还是宽格都能自动舒展且不压线。

---

### 3.3 合成渲染与 GPUI 旋转预览一致性方案（`compositor`）

#### 解决 GPUI 光栅图旋转限制
GPUI 的标准图像绘制接口 `window.paint_image(...)` 依赖 GPU Sprite Atlas 打包，仅接受轴对齐矩形 `Bounds<Pixels>`，不直接支持对任意 PNG 位图施加旋转矩阵。

**架构解法（双缓存分层混合渲染）**：
1. **签名小图变换缓存（CPU 极速重算）**：
   - 签名贴图本身分辨率很小（通常 `400×250` 左右）。
   - 当且仅当 `signature_id`、`ink_color`、`rotation_deg` 或 `opacity` 发生变化时，`compositor` 在内存中生成一张已完成着墨与双三次插值旋转的透明 `RgbaImage`（仅需 `~1 ms`），上传为 GPUI `Arc<RenderImage>` 缓存。
2. **高频拖拽与缩放（GPU 零开销）**：
   - 用户拖动签名位置、拖拉右下角缩放手柄或滚动滚轮时，缓存的 `RenderImage` 不变，仅在 GPUI `paint` 阶段实时更新目标轴对齐 `Bounds<Pixels>`，稳定跑满 `120 FPS`。
3. **像素级导出一致性**：
   - 点击「复制签名后图片」或「保存 PNG」时，直接复用同一套 `compositor::render_final(...)` 函数在原图分辨率下合成底图、旋转着墨后的签名图层及栅格化后的日期文本（自动剔除蓝色交互虚线框与手柄），确保**导出图与屏幕预览 100% 一致**。

---

## 4. 核心工作流时序

```mermaid
sequenceDiagram
    actor User as 用户
    participant UI as signdrop-desktop (GPUI)
    participant Plat as signdrop-platform
    participant OCR as signdrop-ocr
    participant Core as signdrop-core

    User->>UI: 按下 Ctrl + V (粘贴单据截图)
    UI->>Plat: read_clipboard_image()
    Plat-->>UI: RgbaImage (原始单据位图)
    UI->>UI: 立即渲染底图并显示加载态 (<10ms)

    UI->>OCR: 后台线程池调用 recognize(&image)
    OCR-->>UI: Vec<TextBox> (~60-120ms)
    UI->>Core: smart_locator::locate(&image, &text_boxes, &templates)
    Core-->>UI: LocateResult (最佳候选框 + Auto-Fit 比例 + 日期推荐位)

    UI->>UI: 自动吸附落位 + 绿色高亮提示框动画
    opt 用户可选微调
        User->>UI: 拖拽 / 滚轮缩放 / Tab 切换候选格 / 改墨水色
        UI->>Core: 更新 DocumentState & 刷新预览缓存
    end

    User->>UI: 按下 Ctrl + Shift + C (复制成品)
    UI->>Core: compositor::export_png(&doc_state, with_guides=false)
    Core-->>UI: 高清合成 RgbaImage / PNG Bytes
    UI->>Plat: write_clipboard_image(&final_image)
    Plat-->>UI: Ok
    UI-->>User: Toast 提示「已复制到剪贴板，可直接粘贴发送」
```

---

## 5. 轻量级本地数据目录与持久化设计

SignDrop 坚持**极简零数据库（Zero-DB）架构**，不引入 SQLite、嵌入式 KV 引擎或重型对象存储，直接基于标准文件系统采用 **「原子写 JSON + 原生透明 PNG 文件」** 完成持久化。

### 5.1 数据规模与隐私克制原则
- **极小数据体量**：全局配置 `< 2 KB`、单据模板记忆（几十条指纹记录）`< 20 KB`、个人签名库（1~10 张透明底签名）`< 500 KB`，启动时毫秒级全量读入内存即可，无需索引查询引擎。
- **单据底图绝不落盘（阅后即焚）**：用户粘贴或拖入的工资单/合同底图以及合成后的成品图**仅驻留内存**，不在本地磁盘保留任何历史缓存副本，关闭或替换即释放，从根源上杜绝敏感单据残留。

### 5.2 目录结构与便携模式（Portable Mode）支持
- **标准安装模式**：遵循各操作系统规范目录（通过 `directories::ProjectDirs::from("com", "signdrop", "SignDrop")` 获取），不写系统注册表。
- **绿色便携模式**：若检测到可执行文件同级目录下存在 `portable.marker` 文件（或 `data/` 目录），自动切换为程序同级目录存储，方便放入加密 U 盘随身使用。

```text
<AppData>/SignDrop/             # (或便携模式下的 ./data/)
├── config.json                 # 全局偏好 (<2KB: 默认签名ID、默认墨水色、姓名、日期格式等)
├── signatures/                 # 本地签名库（原生透明 PNG，用户可直接备份或导出复用）
│   ├── index.json              # 签名元数据列表（id, name, width, height, created_at）
│   └── <sig-uuid>.png          # 抠图优化后的高清透明 Alpha 签名原图
└── templates/
    └── learned_templates.json  # 模板指纹记忆库 (<20KB: 表头关键词Hash、宽高比区间、微调相对偏移)
```

### 5.3 原子落盘防损坏机制（Write-Temp-Then-Rename）
为避免直接覆盖写文件时遭遇断电或进程异常导致 JSON 损坏，所有元数据写入统一经过 `signdrop-platform` 的原子写封装（约 15 行纯 Rust 代码，零额外第三方库）：
1. 序列化并写入同目录下的临时文件（如 `config.json.tmp`）；
2. 调用 `File::sync_all()` 确保操作系统页缓存刷入磁盘；
3. 调用 `std::fs::rename("config.json.tmp", "config.json")` 原子替换目标文件。

### 5.4 跨端 `StorageProvider` 抽象（平滑衔接未来 Web 端）
核心层只依赖抽象的领域存取接口，不绑定文件系统路径：
- **桌面端（Win / macOS / Linux）**：映射到上述本地目录 `JSON + PNG`；
- **远期 Web / WASM 端**：1:1 映射到浏览器 `localStorage`（存 `config.json` / `learned_templates.json`）与 `IndexedDB`（存透明签名 `Blob`），无需任何 SQL / ORM 迁移层。

> **隐私保护增强（可选规划项）**：手写签名属于个人敏感图像，后续版本可在 `StorageProvider` 层支持基于系统原生凭据接口（Windows DPAPI / macOS Keychain）的可选本地透明加密。
