# Turret — 在仓库根目录先执行 fnm use，再用 just 查看命令。
# Windows 直接使用系统命令行，不依赖额外安装的 sh。

set windows-shell := ["cmd.exe", "/D", "/C"]

# 按文件顺序列出可用命令
default:
    @just --list --unsorted

# === 开发 ===

# 按锁文件安装前端依赖并预取 Rust 依赖
install:
    pnpm install --frozen-lockfile
    cd src-tauri && cargo fetch --locked

# 启动 Tauri 桌面开发模式（自动启动 Vite，使用正常应用数据目录）
dev:
    pnpm run tauri dev

# 仅启动 Vite 前端开发服务器
dev-web:
    pnpm run dev

# 预览已构建的 dist/ 前端
preview:
    pnpm run preview

# === 构建 ===

# 构建桌面发布版二进制，不生成安装包
build:
    pnpm exec tauri build --no-bundle

# 构建桌面调试版二进制，不生成安装包
build-debug:
    pnpm exec tauri build --debug --no-bundle

# 仅构建前端到 dist/
build-web:
    pnpm run build

# 清理前端和 Rust 构建产物
clean:
    node -e "require('node:fs').rmSync('dist', { recursive: true, force: true })"
    cd src-tauri && cargo clean

# === 代码检查 ===

# 提交前检查：格式、编译、静态检查、前后端测试和前端构建
check: fmt-check check-rust lint test build-web

# 运行前后端静态检查和平台分支检查
lint: lint-web lint-rust check-platform

# 仅检查 Svelte 和 TypeScript 类型
check-web:
    pnpm run check

# 检查前端项目规则，已包含 check-web 的类型检查
lint-web:
    pnpm run lint

# 检查 Rust 全部目标能否编译
check-rust:
    cd src-tauri && cargo check --locked --all-targets

# 运行 Clippy，将警告视为错误
lint-rust:
    cd src-tauri && cargo clippy --locked --all-targets -- -D warnings

# 核对 Rust 平台条件分支白名单
check-platform:
    pnpm run check:platform-branches

# 格式化 Rust 代码
fmt:
    cd src-tauri && cargo fmt --all

# 仅检查 Rust 格式，不修改文件
fmt-check:
    cd src-tauri && cargo fmt --all -- --check

# === 测试 ===

# 运行前端和 Rust 测试
test: test-web test-rust

# 运行前端单元、契约和 UI 测试
test-web: test-unit test-contract-web test-ui

# 运行前端单元测试
test-unit:
    pnpm run test:unit

# 运行前端契约测试
test-contract-web:
    pnpm run test:contract

# 运行前端内存 UI 测试
test-ui:
    pnpm run test:ui

# 运行 Rust 单元与集成测试
test-rust:
    cd src-tauri && cargo test --locked

# 用共享金样核对前端和 Rust 两端契约
test-contract: test-contract-web
    cd src-tauri && cargo test --locked --test acceptance contract_

# 核对平台分支、跨平台契约和进程参数
test-platform: check-platform
    cd src-tauri && cargo test --locked --test acceptance contract_platform_
    cd src-tauri && cargo test --locked --lib platform_args

# 输出 10P 性能基线，不执行真实采样
perf:
    pnpm run perf 10P
