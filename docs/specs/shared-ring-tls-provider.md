# HTTP 与 SMTP 共用 ring TLS provider

Issue：[#202](https://github.com/Godreach/sisyphus/issues/202)。

## 动机与范围

Server 当前经 reqwest 引入 AWS-LC，同时经 lettre 引入 ring。统一传输层 provider，减少重复实现和原生构建依赖；Agent 独立构建也切换到 ring。保留锁定依赖版本，不调整业务协议、gRPC、机密值加密或运维配置。

## 决策

- workspace 统一 reqwest 版本及 `rustls-no-provider`、`stream` 特性；Agent 额外开启 `json`、`query`。Server 测试依赖同样不得开启 reqwest 的 `rustls`/AWS-LC 特性。
- workspace rustls 禁用默认特性，显式开启 `std`、`tls12`、`ring`。
- Agent 提供 HTTP builder 构造入口，注册、升级、产物、日志归档均使用该入口；S3Client 在构造 HTTP 客户端前初始化 provider。初始化线程安全且可重复调用，不依赖二进制 main 或测试执行顺序。
- 初始化仅在进程没有默认 provider 时安装 ring；宿主已安装的 provider 按 rustls 约定保留。仓库自身的独立 Server/Agent 发布构建只启用 ring。
- 保持 reqwest 原有系统证书信任、代理及 TLS 验证默认值；S3 自定义 CA 仍是额外信任根。禁止为了迁移跳过证书或主机名验证。产物客户端继续禁止自动重定向。
- lettre 继续使用 rustls + ring，SMTP 的 implicit TLS、STARTTLS、无 TLS 三种配置行为不变；DB 机密值仍使用 chacha20poly1305。

## 验收

1. 分别记录 Server、Agent 的 normal/build 依赖图（Windows native 及六个发布目标）；迁移后无 AWS-LC、cmake、dunce、fs_extra。记录实际包版本差值，不把 lockfile 数量当作单个二进制的依赖数量。新增测试依赖只复用已有锁定包版本。
2. 本地受信任测试 CA 驱动真实 HTTPS：Agent 注册、升级包下载、产物上传/下载成功；未受信任 CA 和错误主机名被拒绝。生产默认构造器能独立构造，不要求调用方先初始化 provider。
3. S3Client 独立使用自定义 CA 能访问 HTTPS；无 CA、错误 CA、错误主机名均失败。
4. lettre 的 ring 后端在本地 TLS 服务上验证 implicit TLS 与 STARTTLS；证书/主机名失败保持拒绝。用生产 SmtpSender 验证不可信 TLS 发送失败；已有通知决策与无 TLS 契约回归保持通过。
5. workspace tests、clippy、codegen check、fmt、开发文档特性检查、本地 Server/Agent release 构建通过。现有六平台原生 CI 验证发布兼容性；未运行的远端 CI 必须明确标注，不声称已通过。

## 技术依据

- [reqwest 0.13.4 特性文档](https://docs.rs/reqwest/0.13.4/reqwest/#optional-features) 与锁定源码 `src/async_impl/client.rs`：`rustls-no-provider` 保留平台 verifier，要求调用方预先安装 provider。
- [rustls 0.23.43 CryptoProvider](https://docs.rs/rustls/0.23.43/rustls/crypto/struct.CryptoProvider.html)：进程默认 provider 只能成功安装一次。
- provider 边界与取舍见 ADR-0022 的本次修订。
