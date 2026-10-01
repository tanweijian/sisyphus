# Tokio full features 精简

Issue：[#204](https://github.com/Godreach/sisyphus/issues/204)。

## 动机与范围

当前 workspace 使用 Tokio `full`。仓库实际使用文件、网络、进程、异步 IO、任务、多线程运行时、同步原语和定时器，未发现异步标准输入输出或信号 API 调用。将所需 features 显式列出，缩小独立 Agent 的依赖图；保留锁定版本、Tokio 运行时和既有业务行为。

## 实施

- workspace Tokio 以 `fs`、`io-util`、`macros`、`net`、`process`、`rt-multi-thread`、`sync`、`time` 替代 `full`，移除 `io-std`、`signal`、`parking_lot` 的直接启用。消费者继续继承 workspace；测试按原约定额外开启 `test-util`。
- `parking_lot` 是 Tokio 内部锁的可选后端。关闭后使用标准锁后端，接受这一实现取舍；不承诺性能不变、二进制体积或编译速度收益。既有并发、取消、调度和进程管控契约必须通过回归。
- 保留 SQLx/指标等依赖直接需要的 parking_lot，不改变数据库、监控、gRPC/HTTP 协议、进程终止纪律或 CLI 体验。
- 这是可逆的运行时 feature 配置整理，取舍在本 spec 记录，不新增 ADR。范围不包含 SQLx、Clap 或仓储 schema 重构。

## 验收

1. 分别记录 Server、Agent 六个发布目标的 normal/build 图。独立 Agent 不含 parking_lot、parking_lot_core、lock_api、scopeguard；Server 保留其直接上游所需包。记录实际集合增删，不把 workspace 合并结果替代独立 Agent。
2. 独立 Agent 编译与测试通过，覆盖多任务执行、取消、超时、进程管控、心跳/重连和归档。Server 两处静态 `Mutex::const_new` 使用、调度与 SSE 等既有测试编译并通过回归。
3. workspace tests、必需 clippy、codegen check、fmt 和 dev-docs 测试/clippy 通过；独立 Windows Server/Agent release 构建通过。外部条件 ignored 用例及远端原生 CI 未执行时明确标注。
4. 不升级依赖版本。Cargo.lock 如有变化，只能来自 features 的依赖边调整；包数、性能收益分别报告。生产源码及测试行为无需改写或镜像配置新增测试。

## 依据

[Tokio 1.53.1 features](https://docs.rs/tokio/1.53.1/tokio/#feature-flags)明确区分 full、io-std、signal 和可选 parking_lot 后端。锁定源码中 Mutex::const_new 无 parking_lot feature 限定，仍需实际编译测试。
