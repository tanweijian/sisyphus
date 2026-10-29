# Windows 服务化指引（sc.exe / NSSM）

票 B5-T10 / #82，ADR-0010 服务化示例。v1 仅文档示例，不做内置服务安装子命令
（服务参数集稳定后再评估）。Agent 在 Windows 上同样可参照本指引常驻。

## 前置

- 解压 `sisyphus-server-<ver>-windows-x86_64.zip`，把 `sisyphus-server.exe`
  放到固定目录（例 `C:\Program Files\sisyphus\`）。
- 普通账号默认分别使用 `%LOCALAPPDATA%\sisyphus\config` 与 `%LOCALAPPDATA%\sisyphus\data`，不依赖工作目录；系统服务应显式使用独立配置目录和数据目录。配置目录保存 `config.toml` 和数据库连接参数，数据目录保存 SQLite、主密钥、身份、对象正文、备份和锁。
- 两个目录分别支持 `--config-dir` / `SISYPHUS_CONFIG_DIR` 与 `--data-dir` / `SISYPHUS_DATA_DIR`，显式 CLI 优先；空 CLI 值报错，空白环境变量忽略。相对覆盖项以启动工作目录为基准，`LOCALAPPDATA` 须为绝对路径。路径定位或权限失败即退出，不使用工作目录兜底，不探测或迁移旧默认目录。
- 配置目录也须可写，以支持首次 Setup 原子保存数据库连接参数。新配置文件和主密钥采用受限 ACL，仅文件属主、SYSTEM 与 Administrators 可以访问。更改目录后重启服务，Setup 显示真实配置目录、数据目录和来源，不移动已有数据。
- Agent 离线宽限、SCM 默认轮询周期、本地产物和日志归档保留期统一在管理页面保存到数据库，运行期间修改需重启服务。Setup 高级设置可跳过或保存两类保留期，完成引导时直接用于首次业务启用，无需重启；这些字段不再接受 CLI、环境变量或 config.toml 覆盖。
- 注册开关、metrics 鉴权、SMTP、S3/构建后端和上传分段限额同样只来自数据库实例设置。NSSM 的 `AppEnvironmentExtra` 只放启动配置（例如 gRPC 监听地址）；不要把实例设置写入服务环境或 `config.toml`。
- gRPC 默认 bind `127.0.0.1:50051`（loopback）——远端 Agent 需经环境变量
  `SISYPHUS_GRPC_ADDR=0.0.0.0:50051` 覆盖（见下）。

## 服务账号与目录权限

使用已准备好的专用普通服务账号，先由管理员为两个目录及服务日志目录设置 ACL（按实际账号、磁盘和目录修改）：

```powershell
$serviceAccount = 'MYHOST\sisyphus'
$configRoot = 'C:\ProgramData\sisyphus\config'
$dataRoot = 'D:\sisyphus\data'
New-Item -ItemType Directory -Force -Path $configRoot, $dataRoot
foreach ($directory in @($configRoot, $dataRoot)) {
    icacls $directory /inheritance:r /grant:r "${serviceAccount}:(OI)(CI)F" '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F'
    if ($LASTEXITCODE -ne 0) { throw "目录授权失败：$directory" }
}
New-Item -ItemType Directory -Force -Path "$dataRoot\logs"
```

下面示例采用这两个目录。在 NSSM 的 Log on 设置中选择该普通服务账号；用服务管理器提供凭据。配置目录需允许创建、删除及替换文件，确保普通服务账号可完成首次引导。

## 方案一：sc.exe（系统内置，原生服务）

`sc.exe` 创建的是原生 Windows 服务，要求进程自身实现 Service Control 接口。
**sisyphus-server v1 是普通控制台程序，未实现 SCM 接口**——直接 `sc create`
 起来后服务控制管理器无法正确启动它。故 Windows 上推荐方案二（NSSM）；
`sc.exe` 仅作「已实现 SCM 接口的服务」的参考形态保留，本期不适用。

## 方案二：NSSM（推荐——把任意 exe 包成服务）

下载 [NSSM](https://nssm.cc/)，管理员 PowerShell：

```powershell
nssm install sisyphus-server "C:\Program Files\sisyphus\sisyphus-server.exe"
nssm set    sisyphus-server AppParameters "--config-dir C:\ProgramData\sisyphus\config --data-dir D:\sisyphus\data"
nssm set    sisyphus-server AppDirectory "C:\Program Files\sisyphus"
# 远端 Agent 经 gRPC 连接时放开 loopback（覆盖默认 127.0.0.1:50051）：
nssm set    sisyphus-server AppEnvironmentExtra "SISYPHUS_GRPC_ADDR=0.0.0.0:50051"
nssm set    sisyphus-server AppStdout  "D:\sisyphus\data\logs\stdout.log"
nssm set    sisyphus-server AppStderr  "D:\sisyphus\data\logs\stderr.log"
nssm set    sisyphus-server AppRotateFiles 1
nssm set    sisyphus-server AppRotateBytes 10485760
nssm set    sisyphus-server Start SERVICE_AUTO_START
nssm start  sisyphus-server
```

## 备份与恢复（#133）

配置目录中的 `config.toml`、数据目录中的 SQLite、主密钥、安装身份、`artifacts/`、日志归档和对象存储 bucket 必须作为一个恢复单元备份，
不能只备份 `sisyphus.db`。恢复后先停止调度、启动 Server，再由全局管理员调用
`GET /api/v1/storage/consistency`；需要逐对象校验时加 `?deep_hash=true`。确认
ready 对象、未登记对象和积压状态后再恢复 Agent。完整的 SQLite/WAL、bucket
生命周期及自托管 S3 endpoint 约束见 [存储备份、恢复与一致性检查](storage-operations.md)。

管理：

```powershell
nssm stop    sisyphus-server     # 停
nssm restart sisyphus-server     # 重启
nssm remove  sisyphus-server confirm   # 卸载
```

## 升级顺序（ADR-0010）

Server 先升、Agent 后升。升级 = 替换 `sisyphus-server.exe` 后重启服务
（`nssm restart sisyphus-server`）；启动自动跑前向迁移并迁移前自动备份
db（`<data-dir>\backups\`）。不支持降级。N-1 兼容窗口：1.x Server 支持上一
个 minor 的 Agent。
