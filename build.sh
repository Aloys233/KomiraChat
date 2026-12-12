#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

# 从 Cargo.toml 自动读取统一的项目名与版本号
PKG_NAME="$(awk -F'"' '/^name = /{print $2; exit}' Cargo.toml)"
PKG_VERSION="$(awk -F'"' '/^version = /{print $2; exit}' Cargo.toml)"

ACTION="build"
OFFLINE=0

print_help() {
    cat <<EOF
${PKG_NAME} v${PKG_VERSION} Release 编译脚本（默认 Skia 渲染器）

用法:
  ./build.sh [选项]

选项:
  -r, --run        编译 release 后直接运行程序
  -c, --check      仅执行 release 语法与类型检查
  -t, --test       执行 clippy 静态检查与单元测试
      --offline    使用本地缓存离线编译 (--offline)
      --clean      清理 target/ 构建目录
  -h, --help       显示本帮助信息

示例:
  ./build.sh                 # 编译 release 可执行文件（默认 Skia）
  ./build.sh -r              # 编译 release 并直接运行
  ./build.sh -t              # 运行 clippy 与单元测试
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        -r|--run)
            ACTION="run"
            ;;
        -c|--check)
            ACTION="check"
            ;;
        -t|--test)
            ACTION="test"
            ;;
        --offline)
            OFFLINE=1
            ;;
        --clean)
            ACTION="clean"
            ;;
        -h|--help)
            print_help
            exit 0
            ;;
        *)
            echo "未知参数: $1" >&2
            echo "请运行 ./build.sh --help 查看可用选项。" >&2
            exit 1
            ;;
    esac
    shift
done

if ! command -v cargo >/dev/null 2>&1; then
    echo "错误: 未找到 cargo，请先安装 Rust 工具链。" >&2
    exit 1
fi

CARGO_FLAGS=()
if [[ "$OFFLINE" -eq 1 ]]; then
    CARGO_FLAGS+=(--offline)
fi

echo "==> 项目: ${PKG_NAME} v${PKG_VERSION} (release · Skia) | 动作: ${ACTION}"

case "$ACTION" in
    clean)
        cargo clean
        echo "==> 构建目录已清理完成。"
        ;;
    check)
        cargo check --release "${CARGO_FLAGS[@]}"
        echo "==> Release 编译检查通过！"
        ;;
    test)
        cargo clippy --all-targets "${CARGO_FLAGS[@]}"
        cargo test "${CARGO_FLAGS[@]}"
        echo "==> Clippy 检查与全部单元测试通过！"
        ;;
    build|run)
        cargo build --release "${CARGO_FLAGS[@]}"

        BIN_PATH="${ROOT_DIR}/target/release/${PKG_NAME}"
        if [[ -f "$BIN_PATH" ]]; then
            BIN_SIZE="$(du -h "$BIN_PATH" | awk '{print $1}')"
            echo "==> Release 编译完成: ${BIN_PATH} (${BIN_SIZE})"
        fi

        if [[ "$ACTION" == "run" ]]; then
            echo "==> 正在启动 ${PKG_NAME} v${PKG_VERSION} ..."
            exec "$BIN_PATH"
        fi
        ;;
esac
