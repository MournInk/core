# MCL Core

MCL Core 是面向 Minecraft Java 版的 Rust 启动器核心。工作区包含核心库 `mcl-core`、命令行程序 `mcl-cli` 和性能工具 `mcl-bench`。项目使用 Rust 2024 edition，最低 Rust 版本为 1.85。

[源码仓库](https://github.com/MournInk/core) · [模块说明](docs/architecture.md) · [协议与兼容性](docs/protocols.md)

## 快速开始

在仓库根目录运行以下命令。示例使用仓库内的独立游戏目录，首次安装需要访问 Minecraft 下载服务。

```sh
cargo build --locked --release -p mcl-cli
export MCL_GAME_DIR="$PWD/.mcl-refactor/test-instances/example"
export MCL_SHARED_DIR="$MCL_GAME_DIR"
./target/release/mcl paths --json
./target/release/mcl versions
./target/release/mcl java list --json
./target/release/mcl install 1.21.11
./target/release/mcl launch 1.21.11 --username Steve --memory 4096
```

安装 Fabric 时，使用安装结果中 `as version` 后的完整版本 ID 启动。也可以用 `--loader-version` 指定加载器版本。

```sh
./target/release/mcl loader install fabric --mc 1.21.11 --loader-version 0.19.5
./target/release/mcl launch fabric-loader-0.19.5-1.21.11 --username Steve
```

要查看已安装版本的启动参数，可运行 `mcl launch 1.21.11 --dry-run --no-install`。Microsoft 账号使用 `mcl auth login` 登录。账号文件包含明文凭据，Unix 使用文件权限保护，Windows 依赖所在目录的访问控制。请使用个人可访问的游戏目录。

## 作为库使用

```rust
use mcl_core::{InstallOptions, Launcher, LauncherConfig};

async fn prepare() -> mcl_core::Result<()> {
    let launcher = Launcher::new(LauncherConfig::new("./game"))?;
    launcher.install("1.21.11", &InstallOptions::default()).await?;
    Ok(())
}
```

[无界面宿主示例](crates/mcl-core/examples/headless_launch.rs) 展示了启动流程。

## 验证

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --locked --release -p mcl-bench --bin mcl-bench
```

元数据测试读取仓库夹具。安装测试使用回环 HTTP 服务。性能结果受文件缓存、并发度和硬件影响，请在相同环境下对比。图形界面启动、加载器处理器和在线登录需要各自的运行记录。

## 许可

[MIT](LICENSE) OR [Apache-2.0](LICENSE-APACHE)。
