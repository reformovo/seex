# DuckDB 2.0 升级与构建注意事项

Seex 0.1.0b6 起使用 DuckDB 2.0.0 和 duckdb-rs 1.20000.1。升级不改变
本地 SQLite catalog 和 Parquet 的存储边界。以下记录升级时验证过的构建问题；
当前工具链见 [rust-toolchain.toml](../../rust-toolchain.toml)。

## 上游问题与决策

均为上游问题，seex 自身逻辑无缺陷。B1、B3 已由上游修复；B2 无法在上游
短期解决，已按决策用 release 测试规避。

### B1：bundled 构建的扩展 source id（已解决）

**上游**：<https://github.com/duckdb/duckdb-rs/issues/917>（bundled 2.0 报开发版
版本）。**修复**：PR <https://github.com/duckdb/duckdb-rs/pull/918>，随
`duckdb-rs 1.20000.1` 发布；另有 #920/#923 修 `bundled`（cc）在 Linux 的链接
错误，#922 在 CI 里校验 DuckDB 版本。

`1.20000.0` 把 `DUCKDB_SOURCE_ID` 编成 commit `d54cbbe3df`，导致 `INSTALL
ducklake` 去官方仓库找不存在的路径（HTTP 404）。升级到 `1.20000.1` 后，
不加任何构建覆盖，release 全量测试与 wheel 均正常。

### B2：debug 构建下 DuckLake teardown abort（已用 release 规避）

**上游**：<https://github.com/duckdb/ducklake/issues/1050>（已关闭，维护者在
main 上未复现），关联内联元数据泄漏 #1088 / #1065。官方扩展 build
`417a9117f5` + `duckdb-rs 1.20000.1` 仍可复现。

DuckLake attach 之后 drop connection 会触发：

```text
Assertion triggered in allocator.cpp: allocation_count == 0
```

已用最小探针隔离：只开连接、加载 httpfs、加载 ducklake、attach 原生 DuckDB
文件都正常；只有 attach DuckLake（且有内联数据）时退出 abort。

**决策：测试统一跑 release。** 已落地：

- `.github/workflows/ci.yml`：Rust job 改为
  `cargo test --release --workspace --all-features`。
- `pyproject.toml`：`[tool.uv]` 不再强制 `--profile=dev`，`uv sync` / `uv run`
  默认构建 release。已验证 dev-profile 的 Python 测试同样 abort（exit 134）。
- 本地需要调试 Rust 时仍可用 `maturin develop --profile dev`，但涉及原生
  store 的 Python 测试必须用 release。

后续：可用最小复现（Rust + bundled debug + 官方扩展）去 #1050 重新开
issue，推动上游真正修复。

### B3：本机 `strip = true` 产生不可加载的 Mach-O

**上游**：<https://github.com/rust-lang/rust/issues/157750>（stripping debuginfo
on macOS produces misaligned dylibs），由 LLVM 更新 PR
<https://github.com/rust-lang/rust/pull/158410> 修复，Rust 1.99 起可用；
当前 stable 已是 1.99.1。

`[profile.release] strip = true` 在 1.97.1 上产出的 cdylib 被 dyld 拒绝：

```text
(mis-aligned LINKEDIT string pool, fileOffset=0x029C45D4)
```

**已解决**：`rust-toolchain.toml` 升到 1.99.1 后，默认 `strip = true` 构建的
wheel 可正常导入，Python 测试通过。不再需要 `CARGO_PROFILE_RELEASE_STRIP=none`。

## 平台覆盖（DuckDB 2.0 限制）

DuckDB 2.0 官方只为部分平台发布 `ducklake` 扩展（探测
`extensions.duckdb.org/v2.0.0/<platform>/ducklake.duckdb_extension.gz`）：

| 平台 | 扩展 | CI wheel |
| --- | --- | --- |
| linux_amd64 / linux_arm64 / 两者 musl | 200 | 保留 |
| osx_amd64 / osx_arm64 | 200 | 保留，部署目标 10.13 |
| windows_amd64 / windows_arm64 | 200 | 保留 |
| linux_ppc64le / linux_s390x / linux_armv7 / linux_i686 | 404 | 移除 |

ppc64le 另外还存在 DuckDB 源码在 GCC 上的编译错误
（`SerializationData` 默认移动构造的 exception-specification 不一致），即使
扩展可用也需要上游修复。macOS x86_64 需要 `MACOSX_DEPLOYMENT_TARGET=10.13`，
否则 DuckDB 2.0 的 aligned new/delete 无法编译。

Linux aarch64 改为在原生 arm64 runner（`ubuntu-24.04-arm`）上构建：manylinux
交叉工具链是 GCC 7.5，无法编译 DuckDB 2.0 的 C++17 源码。

b5 发布过 ppc64le/s390x/armv7/32 位 x86 wheel，b6 起不再提供。
