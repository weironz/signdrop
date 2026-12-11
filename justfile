# SignDrop 本地开发与构建任务管理 (justfile)
# 运行 `just` 或 `just --list` 查看所有可用命令

set windows-shell := ["powershell.exe", "-NoLogo", "-Command"]

# 默认列出所有可用命令
default:
    @just --list

# ==================== 开发运行 (dev) ====================

# 启动 GPUI 桌面客户端 (Debug 开发模式)
[group('dev')]
run *args:
    cargo run -p signdrop-desktop -- {{args}}

# 启动 GPUI 桌面客户端 (Release 高性能模式，用于实测帧率与 OCR 耗时)
[group('dev')]
run-release *args:
    cargo run --release -p signdrop-desktop -- {{args}}

# 编译整个 Workspace (Debug)
[group('dev')]
build:
    cargo build --workspace

# ==================== 质量与测试 (quality) ====================

# 快速类型与编译检查
[group('quality')]
check:
    cargo check --workspace --all-targets

# 守护核心层 WebAssembly 跨端兼容性 (需已执行: rustup target add wasm32-unknown-unknown)
[group('quality')]
check-wasm:
    cargo check -p signdrop-core --target wasm32-unknown-unknown

# 运行全量单元测试与集成测试
[group('quality')]
test:
    cargo test --workspace

# 仅运行 signdrop-core 核心算法测试 (抠图 / 几何定位 / 合成)
[group('quality')]
test-core:
    cargo test -p signdrop-core

# 代码格式化
[group('quality')]
fmt:
    cargo fmt --all

# 检查代码格式 (不修改文件)
[group('quality')]
fmt-check:
    cargo fmt --all -- --check

# Clippy 静态检查
[group('quality')]
lint:
    cargo clippy --workspace --all-targets -- -D warnings

# 本地一键执行完整 CI 门禁检查
[group('quality')]
ci: fmt-check lint test check-wasm

# ==================== 构建与打包分发 (release) ====================

# 构建优化后的桌面端 Release 二进制
[group('release')]
release:
    cargo build --release -p signdrop-desktop

# 构建可分发桌面安装包 + 便携版 + SHA256 (Windows 本地发版)
[group('release')]
package version="0.1.2" profile="release":
    .\scripts\build-release-windows.ps1 -Version {{version}} -Profile {{profile}}

# 清理构建产物
[group('release')]
clean:
    cargo clean
